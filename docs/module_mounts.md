# DenyList 与模块挂载

## 背景

Magisk 的模块通过真实挂载（bind mount / 覆盖在 tmpfs 骨架之上）生效，因此挂载记录会出现在
每个进程的 `/proc/<pid>/mountinfo`、`/proc/<pid>/mounts` 里。DenyList 为了向选定应用隐藏
Magisk，过去会在这些应用启动时把它们命名空间里的所有 Magisk 挂载（包括模块内容）全部
卸载，结果：

- 被排除的应用里主题、字体等模块内容随之消失；
- 不排除应用时，模块挂载又会暴露 Magisk 环境。

## 现在的行为（纯用户态）

`native/src/core/mount.rs` 的 `revert_unmount()` 做了区分：

| 挂载类型 | 判据 | 对 DenyList 应用 |
|---|---|---|
| 模块内容挂载 | `root` 以 `/adb/modules` 开头（模块目录绑定挂载），且目标不在运行时目录下 | **保留** |
| 模块目录 tmpfs 骨架 | 源名为随机名的 tmpfs 视图（如 `root == target == /system/fonts`、`/system/etc`、`/product/overlay`），目标不是运行时目录 | **保留** |
| Magisk 运行时挂载 | 目标位于 `/system/bin`、`/vendor/bin`、`/system/lib*`、`/vendor/lib*` 等运行时目录（含其子路径，例如 `su`/`magisk`/zygisk 库），以及 Magisk 自身 tmpfs 根目录 | **卸载** |

> 对 ColorOS 字体模块等同时使用 `system/system_ext -> ../system_ext`（以及主题模块的
> `system/product -> ../product`）符号链接的模块，`module.rs` 会解析这些分区链接并把
> `system_ext`/`product` 子树正确收集到对应真实分区，挂载点同样属于「模块内容挂载」，
> 因此在被排除的应用里仍会保留。

也就是说，被排除的应用仍能看到主题、字体、overlay 等模块内容，同时 `su`、`magisk`、
Zygisk 库这些属于 Magisk 本体的挂载会被卸载。

## 为什么还不是 VFS 重定向

真正的「VFS 级重定向」（内核在路径解析时直接把 `/system/fonts/x` 指向模块目录，完全不产生
mount，因此 mount 表天然干净、排除与否都一致）发生在内核里，需要 kprobe/内核模块或 LSM
改造。Magisk 是纯用户态方案：`magiskd` 既不能改写内核生成的挂载表，也不能拦截其他进程的
文件访问。用户态唯一能拦截文件访问的途径是 Zygisk 注入，而被排除的应用恰恰不注入，所以
用户态做不到「无挂载 + 排除应用也有模块内容」两者兼得。

因此当前实现是纯用户态能得到的最接近结果：**保留模块内容挂载，只卸载 Magisk 本体挂载**。
代价是被排除应用的 mountinfo 里仍会有模块内容的挂载记录。若需要连这些
记录也彻底消失，只能改用内核模块方案（例如 `magisk_vfs.ko` 做路径重定向，或内核过滤
mount 表），这超出了 Magisk 自身的能力范围。

## magic mount 的两项改进

### 1. 模块覆盖顺序确定性

`native/src/core/module.rs` 的 `collect_modules()` 现在会按模块目录名（模块 ID）排序后再
进入后续流程：模块脚本执行顺序、以及多个模块提供同一文件时由哪个模块生效（**模块名排在
前面的模块优先**）不再依赖文件系统的 readdir 顺序，重启后结果一致。

### 2. 挂载特征随机化

挂载表里不再出现固定的 `magisk` 或 `.tmp` 名称，而是**每次开机随机生成**：

- 内部目录名：`magiskinit` 的 `setup_tmp()` 从 `/dev/urandom` 生成 10 位小写字母数字串
  （如 `/sbin/k3x9a2f7q1`），并以此作为 Magisk tmpfs 内的内部目录，`config`、`device`、
  `worker`、`modules`、`rootdir`、`busybox`、`pts`、`selinux` 等全部位于其下。
  因此 mountinfo 中所有 Magisk 挂载点路径（模块挂载、worker 骨架、root overlay 等）
  每次都携带不同的随机前缀。
- 挂载源名：`/data` 临时 tmpfs、`/magisk` 临时 tmpfs、worker tmpfs 的 `source` 字段
  也使用随机 token，不再是固定的 `magisk` / `tmpfs`。
- 发现方式：其他进程不再硬编码路径。`magiskinit` 进程内通过 `get_intlroot()` 拿到本次
  开机生成的名称；`magiskd`、`su`、`magisk` CLI 等新进程通过 `get_magisk_tmp()` /
  `get_intlroot()`（`native/src/core/utils.cpp`）扫描 `/debug_ramdisk`、`/sbin` 下
  「包含 `config` 文件与 `device` 目录」的子目录来定位随机内部目录。
- 名称发布文件：Magisk tmpfs 根（`/debug_ramdisk` 或 `/sbin`）下有一个内容仅为随机目录名
  的只读文件 `.n`。非 root 进程（例如 App 以应用 uid 启动的 `su` 客户端）无法列举权限为
  0711 的 tmpfs 根目录，因此优先读取 `/debug_ramdisk/.n` 获取名称；root 进程同时保留
  扫描目录的回退方式。
- 脚本与 App（`scripts/util_functions.sh`、`scripts/app_functions.sh`、
  `ShellInit.kt`）通过 `get_intl_dir()` / shell 遍历做同样的动态查找（同样优先读取 `.n`）；
  `avd_setup.sh` 也会自行生成随机目录名并写入 `.n`。
- DenyList 的 `revert_unmount()` 不再依赖 `source == "magisk"` 或固定目录名来识别 Magisk
  挂载，而是按挂载结构判断（`root` 位于 `/adb/modules`、挂载点位于 Magisk tmpfs 目录下、
  或 Magisk 在真实分区路径上创建的 tmpfs 骨架）。这属于纯用户态降低特征，不能让挂载痕迹
  完全消失。

> 兼容性提示：依赖写死 `$MAGISKTMP/.magisk/...` 或 `$MAGISKTMP/.tmp/...` 的第三方模块
> 脚本将无法再找到内部目录，需要改为读取 `magisk --path` 后按上述标记动态查找。
