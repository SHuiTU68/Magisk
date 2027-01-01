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

### 1. Magic Mount 主路径改为 OverlayFS 视图

`native/src/core/module.rs` 在原有 Magic Mount 之前，对模块实际修改的目录尝试挂载只读
OverlayFS 视图（含 Magisk 运行时注入的目录也纳入）：

- 每个目标目录一个 overlay 挂载，例如 `/system/fonts`：
  `mount -t overlay overlay /system/fonts -o ro,nosuid,nodev,lowerdir=<staging>/m/<模块>/system/fonts:/system/fonts`
- 模块目录直接作为 lowerdir，不复制大文件（字体、主题 APK 等）。
- 后端按 **tmpfs 优先、Ext4 其次** 的顺序探测：
  1. 首选 Magisk tmpfs 内的 `<intlroot>/overlay`，用包含 `upperdir`/`workdir` 的完整
     overlay 探针验证内核支持；RAM 承载，零闪存写入、零 ext4 journal 磨损。
  2. 若系统 tmpfs 空间不足或拒绝其作为 upper，再挂载限定 48 MiB 的独立 tmpfs
     `<intlroot>/overlay_tmpfs`（`noatime,nodiratime`）重试。
  3. 仅当 tmpfs 均不可用时，回退到 `/mnt/vendor/magisk_ov`、`/mnt/magisk_ov`、
     `/data/local/tmp/magisk_ov` 等磁盘后端，固定目录名幂等复用，不重复创建/删除目录。
- Ext4 减损策略：磁盘后端**只做只读 lowerdir-only 挂载，不创建 upperdir/workdir**，
  避免 copy-up 写入与 journal 提交；所有 overlay 强制 `MS_NOATIME | MS_NODIRATIME`，
  消除读取触发的元数据写；Magisk 运行时注入层（`su`/`magisk`/Zygisk 库）始终优先
  物化在 tmpfs 上，ext4 不承担每启动的元数据变更。
- **精简 Overlay 层数**：`compact_lower_layers()` 规范化并去重 lowerdir、删除空层与
  与底层相同的层；当 tmpfs 后端模块层超过 3 层时，按优先级把相邻模块层合并为单一
  tmpfs 合并层（文件以符号链接指向中性 staging 树），减少每次文件查找的 dentry 遍历。
- **内核高级选项协商**：tmpfs 后端带 `upperdir`/`workdir`，按
  `metacopy=on,index=on,xino=on,sparse=on` → 逐级降级顺序做真实挂载探针，只启用
  当前内核接受的选项；`metacopy` 让写时复制先只复制元数据，`index`/`xino` 稳定 inode
  编号，`sparse` 避免零块写入。磁盘后端不传这些选项（无 upperdir）。
- **TRIM**：由底层块文件系统负责，仅当 `/data` 已启用 `discard` 时继承；不主动触发
  全盘 `fstrim`，避免额外闪存磨损。`magisk --overlay-status` 可查看后端与 TRIM 策略。
- `lowerdir` 通过中性路径 `<staging>/m` 指向 `/data/adb/modules`，mountinfo 中不再出现
  `/adb/modules`；overlay 挂载的 `root` 为 `/`，不会触发基于 root 字段的挂载检测。
- staging 目录只用于临时存放中性符号链接与注入层，挂载完成后立即清理（独立 tmpfs
  会先 umount）；内核已经解析 lowerdir，清理不影响已挂载视图。旧版本遗留的
  `/data/adb/.magisk_overlay` 会在启动时清理。
- 启动时会做真实 overlay 探针验证内核支持；失败时输出 `overlay: ...` 警告日志并回退。
  可用 `magisk --overlay-status` 查看本次启动选中的后端。
- OverlayFS 挂载在 DenyList / isolated 进程中也保留，因此字体、主题在所有应用里继续生效。
- Magisk 运行时注入（`su`、`magisk`、`resetprop`、Zygisk 库、`MagiskLink` 符号链接）
  会物化到 Magisk tmpfs 内随机命名的持久注入层 `<intlroot>/overlay_inject`，作为最高优先级
  lowerdir 参与 overlay；`/system/bin`、`/system/lib64` 等目录因此不再需要 tmpfs
  Magic Mount worker，同时 `su` 仍保持标准 `./magisk` 相对链接（兼容 Termux 等自定义 PATH）。
- `native/src/core/mount.rs` 的 `is_magisk_mount()` 识别运行时目录上的 overlay 挂载，
  `revert_unmount()` 对未授权应用照常卸载，已授权应用保留。
- 仅 whiteout、`.replace`、或目录下有现成子挂载/非目录目标时，逐目录回退到原有
  Magic Mount，不影响启动。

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

`native/src/core/mount.rs` 的 `revert_unmount()` 采用白名单语义：只卸载 Magisk tmpfs
目录下的挂载以及 `/system/bin`、`/system/lib*`、`/vendor/bin`、`/vendor/lib*`、
`/product/bin`、`/product/lib*`、`/system_ext/bin` 等运行时目录里的 Magisk 挂载，
其余挂载（OverlayFS 视图、字体/主题等模块内容、镜像挂载）全部保留。OverlayFS 视图的
mountinfo 本身没有 `/adb/modules` root 字段，且不受 `revert_unmount()` 影响，因此在
DenyList 应用里也保持可见，保证主题和字体正常。

### 4. `/apex` 模块 bind 的自动清理

Duck Detector 报告的 `ROOT_MOUNT_EXPOSURE` 来自模块（如 `zygisk_lsposed`）在
`/apex/com.android.art/bin/dex2oat64` 上建立的 bind mount：其 `root` 为
`/adb/modules/zygisk_lsposed/bin/dex2oat64`。Android 17 的 `zygote_next` 原生
isolated 服务沿用 init 的挂载命名空间，不经过 Zygisk 的 `unshare` hook，因此：

- `native/src/core/module.rs` 的 `unexpose_hidden_mounts()` 在 post-fs-data、late_start、
  boot-complete（并在 boot-complete 后 8 秒与 28 秒各复清一次，覆盖 zygote 启动后
  重新出现的 bind）运行：先清理自身命名空间，再 fork 短生命周期子进程
  `setns(/proc/1/ns/mnt)` 进入 init 的挂载命名空间，直接卸载 `root` 以 `/adb/modules`
  开头且 `target` 位于 `/apex/` 下的 bind mount，以及命中用户隐藏路径的挂载；
  始终保护 `/`、`/system`、`/data`、`/apex` 等基础分区不被误卸。
- `native/src/core/mount.rs` 的 `revert_unmount()` 对非特权应用命名空间同样无条件卸载
  这类 `/apex` 模块 bind，不影响 `/system`、`/vendor` 等目录下的字体/主题模块挂载。
- 可执行 `magisk --hide-path diag` 立即执行上述清理并打印守护进程/init 命名空间卸载数量
  与残留条目，用于核对检测点是否已清零。

### 5. 自定义隐藏路径（hide_paths）

数据库版本升至 14，新增 `hide_paths(path TEXT PRIMARY KEY)` 表。现在匹配范围扩大到挂载
记录的 **`root`、`target`、`source` 以及 `lowerdir`/`upperdir`/`workdir` 选项**，采用严格
路径前缀匹配（避免 `/bin`、`/adb` 这类宽泛词误伤 su 注入层），并自动兼容 `/data/adb` ↔
`/adb` 路径别名；命中后同时从应用命名空间与 init 命名空间清理：

```sh
magisk --hide-path ls
magisk --hide-path add /adb/modules
magisk --hide-path rm /adb/modules
magisk --hide-path clear
magisk --hide-path diag    # 立即清理并列出残留的 root 暴露挂载
```

路径由 `magiskd` 通过 Zygisk `GetInfo` 通道下发到 `hook.cpp` 的 `unshare` hook，
DenyList / logcat 路径则直接读取；init 命名空间清理在 post-fs-data、late_start、
boot-complete 及 diag 时执行；App「实验性设置」页提供图形化管理。修改后对新启动的
应用进程生效。

> 注意：此功能只隐藏 `/proc/self/mountinfo` 中的挂载记录，应填写 `/adb/modules` 等
> 挂载路径前缀；填写 `/data/media/0/Android/data/<包名>` 这类应用数据目录不会隐藏
> 应用包本身，也不会影响 PackageManager 的包可见性。

### 6. 安全 su 模式（su_hidden，默认开启）

```sh
magisk --su-hidden on|off|status
```

安全与可用兼得：Magisk 的 root 授权由 `magiskd` 按调用 UID 查 superuser 表决定，与 `su`
文件所在路径无关，因此可以按 UID 区分可见性而不是一刀切删掉 `su`。

已提升到主设置页「超级用户」分区（不再是实验性选项），默认开启，重启生效：

- `apply_su_hidden()` **保留** Magisk tmpfs 根目录的固定 `su -> ./magisk` 兼容软链，
  同时在每次启动随机命名的内部目录中保留 `su -> ../magisk` 内部入口。删除固定软链会
  直接破坏 libsu 初始化与既有授权应用，且对已有 root 权限的检测者并无隐藏效果；
- `inject_magisk_bins()` 仍把 `su` 注入 `/system/bin`、`/vendor/bin` 等 PATH 目录，
  保持标准 `./magisk` 相对链接目标，确保 Termux 等自定义 PATH 环境完全兼容；
- **已预授权 root 的应用与 Magisk 管理器**不会执行 `revert_unmount()`，PATH 中的 `su`
  照常可用，执行 `su` 正常获取 root；Termux 首次使用需先在「超级用户」页授权；
- **未授权应用与 isolated 进程**由 `revert_unmount()` 卸载 `/system/bin` 等运行时目录的
  Magisk 挂载（Magic Mount tmpfs 或 OverlayFS 视图），根本看不到 `su`；
- `hide_paths` 的子串匹配与 init 命名空间清理现在会主动跳过 su/运行时挂载
  （`is_root_runtime_mount()`），且 Magisk tmpfs 根目录本身永不卸载，避免隐藏路径误杀 root；
- 关闭（`magisk --su-hidden off`）后移除内部目录中的 `su` 入口，仅保留固定兼容软链。

> 仍然存在的能力边界：如果某个目录因为设备已有子挂载或内核限制不能挂载 OverlayFS，
> 该目录会回退到 Magic Mount，其 `/adb/modules` 挂载记录仍可能被内核级检测看到；彻底的
> 无挂载路径重定向需要内核模块或 LSM 改造。
