# DenyList、模块挂载与运行时隐藏

## 背景

Magisk 的模块过去通过真实绑定挂载（bind mount / 覆盖在 tmpfs 骨架之上）生效，挂载记录里
`/proc/<pid>/mountinfo` 的 `root` 字段会直接显示 `/adb/modules/<模块名>/...`。Duck Detector
等检测工具会把这种 root 字段当作 root-managed mount 的直接证据（`ROOT_MOUNT_EXPOSURE`），
而且 Android 17 的 `zygote_next` 原生 isolated 进程可能沿用 init 的挂载命名空间，针对单个
应用的 DenyList 卸载无法覆盖它。

同时，如果简单地为了隐藏而卸载所有 Magisk 挂载，被排除的应用里字体、主题等模块内容又会
消失。

## 现在的行为

### 1. 模块内容改用 OverlayFS 视图

`native/src/core/module.rs` 在原有 Magic Mount 之前，对模块实际修改的目录尝试挂载只读
OverlayFS 视图：

- 每个目标目录一个 overlay 挂载，例如 `/system/fonts`：
  `mount -t overlay overlay /system/fonts -o ro,nosuid,nodev,lowerdir=<staging>/m/<模块>/system/fonts:/system/fonts`
- 模块目录直接作为 lowerdir，不复制大文件（字体、主题 APK 等）。
- 运行期由 Magisk 注入的文件（`su`、`magisk`、Zygisk 库、`MagiskLink` 符号链接、
  whiteout、`.replace`）才写入小型 upperdir。
- `lowerdir` 通过中性路径 `<staging>/m` 指向 `/data/adb/modules`，mountinfo 中不再出现
  `/adb/modules`；overlay 挂载的 `root` 为 `/`，不会触发基于 root 字段的挂载检测。
- OverlayFS 挂载在 DenyList / isolated 进程中也保留，因此字体、主题在所有应用里继续生效。
- 启动时会实际探测当前 staging 是否支持作为 overlay upper/work：
  - 先尝试 tmpfs 候选目录（`/mnt/vendor`、Magisk tmpfs），真实挂载一个最小 OverlayFS
    再卸载，验证内核允许 tmpfs 作为 upperdir；
  - 如果 tmpfs 不支持（例如缺少 `d_type`/xattr 支持）或探测失败，自动改用 `/data`
    的 ext4/f2fs 分区（`/data/adb/.magisk_overlay`）作为 staging，并在下次启动时清理旧目录；
  - 如果 ext4 也不可用才回退到 Magic Mount。
- 任何自动条件不满足时（内核不支持 OverlayFS、tmpfs/ext4 staging 探测失败、目录下有
  现成子挂载、路径包含深层 `.replace` 等）会自动逐目录回退到原有 Magic Mount，不会影响启动。

### 2. 未授权 root 的应用自动隐藏运行时挂载

Magisk v31 起 root 权限只能在 Superuser 页提前授予，不再有运行时的弹窗请求。因此
`native/src/core/deny/logcat.cpp` 和 `native/src/core/zygisk/module.cpp` 会对所有**未授予
root 的普通应用/isolated 进程**自动执行运行时卸载：

- 卸载 `su`、`magisk`、`resetprop`、Zygisk 库等 Magisk 本体挂载（`/product/bin`、
  `/system/bin`、`/system/lib*` 等），`/product/bin/su` 不再对普通应用可见；
- 模块内容挂载（overlay 视图和回退的 Magic Mount 内容）保持不变，字体/主题不会失效；
- Magisk 管理器自身和已授予 root 的 UID 不会被自动隐藏；
- Zygisk 启用时仍会正常注入模块，只额外标记 `DO_REVERT_UNMOUNT` 做运行时卸载；Zygisk
  未启用时由常驻的 `logcat` 进程监控（`am_proc_start` / `AppZygoteInit`）完成同样的
  卸载，且不再要求先打开 DenyList。

### 3. DenyList 应用

`native/src/core/mount.rs` 的 `revert_unmount()` 仍保留模块内容挂载、卸载 Magisk 运行时
挂载。OverlayFS 视图的 mountinfo 本身没有 `/adb/modules` root 字段，且不受
`revert_unmount()` 影响，因此在 DenyList 应用里也保持可见，保证主题和字体正常。

> 仍然存在的能力边界：如果某个目录因为设备已有子挂载或内核限制不能挂载 OverlayFS，
> 该目录会回退到 Magic Mount，其 `/adb/modules` 挂载记录仍可能被内核级检测看到；彻底的
> 无挂载路径重定向需要内核模块或 LSM 改造。
