# OverlayFS 挂载后端(VFS 挂载)说明

本分支将 Magisk 的模块挂载后端从 Magic Mount(大量 bind mount + tmpfs 镜像)替换为
**OverlayFS(VFS)挂载**,并附带一个配套内核模块,负责掩盖 OverlayFS 的两个经典检测面:
`statfs` 的 `f_type` 泄露和 `/proc/*/mountinfo` 中的 `lowerdir=/upperdir=` 选项字符串。

## 工作原理

`magiskd` 仍然按原有流程构建虚拟文件系统树(`module.rs` Step 1~3 不变),Step 4 改为:

1. **加载内核模块**:从 `/data/adb/lkm/` 加载 `overlay_hide.ko`(`finit_module`);
   若 `/proc/ovl_hide` 已存在(例如 ko 已打进 boot 镜像)则直接视为已加载。
   加载失败 → 直接回退 Magic Mount。
2. **校验分区**:`/system`、`/vendor`、`/product`、`/system_ext` 下不能存在子挂载
   (overlayfs 会遮挡子挂载,部分 GSI/OEM 设备会命中此限制)。任何不满足 → 回退
   Magic Mount;分区本身不是独立挂载点也没关系,可以直接对目录挂 overlay。
3. **随机 staging 目录**:在 `/mnt/vendor/my_xxxxxx` 创建 tmpfs(`my_` + 每次开机随机
   的 6 位十六进制,模仿 OEM 挂载命名,如 `my_bigball`)。目录不可写时回退到
   `$MAGISKTMP/.magisk/` 下。
4. **记录真实 f_type**:挂载 overlay 之前,通过 `/proc/ovl_hide` 让内核模块用
   `vfs_statfs` 记下每个分区真实的文件系统 magic(ext4 / f2fs / erofs)。
5. **物化 staging**:把整棵虚拟树(所有模块文件 + magisk 自身注入的 `magisk`、
   `magiskpolicy` 二进制、`su`/`resetprop`/`supolicy` applet 真实符号链接、
   zygisk 库)拷贝进 staging。文件逐一 `clone_attr`(含 SELinux 标签镜像);
   模块的 `Whiteout` 变成 staging 里的 `c 0:0` 字符设备;模块的 `.replace` 目录
   会对真实目录中每个未被模块覆盖的条目生成 whiteout,实现整目录替换。
   **不再需要 Magic Mount 的 worker/mirror 机制。**
6. **挂载 overlay**:每个分区只挂一条只读 overlay:
   ```
   mount -t overlay overlay /system \
       -o ro,nosuid,nodev,lowerdir=/system,upperdir=/mnt/vendor/my_xxxxxx/system,workdir=...
   ```
7. **伪装与隐藏**:挂载完成后让内核模块把 overlay 超级块的 `s_magic` 改写为第 4 步
   记录的真实 magic(→ `stat -f /system` 不再显示 overlayfs);并过滤掉
   `/proc/*/mounts`、`/proc/*/mountinfo`、`/proc/*/mountstats` 中所有包含随机
   staging 名称的行(→ staging tmpfs 和 overlay 挂载条目整体不可见)。

## DenyList 行为

overlay 挂载虽然是全局的,但 `revert_unmount` 已适配:对 denylist 进程,会在其
挂载命名空间内卸载所有选项中引用 staging 路径的 overlay 挂载以及 staging tmpfs
本身,进程将看到干净的系统分区(模块文件、magisk/su 注入全部消失)。

## 内核模块

源码在 `native/lkm/overlay_hide.c`。符号解析使用内核原生
`kallsyms_on_each_symbol()` 遍历符号表(无需解析 `kallsyms_lookup_name`),
钩子改用内核自带的 **动态 ftrace** 基础设施拦截 `mounts_op` 等
`seq_operations` 的 `show` 函数做行级过滤,并直接改写 overlay 超级块的
`s_magic`。

> 相比早期实现,本版本**完全移除了 kprobe**:不再在任意内核地址上安装 int3/brk
> 断点,也不再 `set_memory_rw/ro` 手工改写 `.rodata` 里的函数指针。kprobe 的
> 断点本身正是 rootkit / 钩子检测工具重点扫描的特征(侧信道),而 ftrace 是
> 内核广泛使用的第一公民机制,其唯一改动是 `.text` 中标准的 fentry
> nop → jump 站点,检测面大幅降低。

构建(需与设备 KMI 匹配的 GKI 内核树,如 `android13-5.15`):

```sh
cd native/lkm
KERNEL_DIR=/path/to/android-kernel-5.15 \
CROSS_COMPILE=aarch64-linux-gnu- ARCH=arm64 make
```

安装到设备:

```sh
adb push overlay_hide.ko /data/adb/lkm/overlay_hide.ko
adb shell su -c 'chown 0:0 /data/adb/lkm/overlay_hide.ko; chmod 600 /data/adb/lkm/overlay_hide.ko; chcon u:object_r:magisk_file:s0 /data/adb/lkm/overlay_hide.ko'
```

## 回退与开关

- 内核模块加载失败、分区校验失败、任何挂载失败 → 自动卸载已挂载的 overlay、
  清理 staging,**完整回退到 Magic Mount**。
- 想强制禁用 overlay 后端:`touch /data/adb/disable_overlay_mount` 后重启。

## 已知限制

- 需要 `CONFIG_OVERLAY_FS=y`(GKI 内核均开启)、`CONFIG_FTRACE=y`、
  `CONFIG_DYNAMIC_FTRACE=y` 以及 `CONFIG_KALLSYMS=y`(用于
  `kallsyms_on_each_symbol` 解析未导出符号);开启模块签名强制的内核无法加载
  ko,会走 Magic Mount 回退。不再依赖 `CONFIG_KPROBES`。
- DenyList 卸载依赖命名空间快照时机,极端场景(应用在卸载前已缓存 mountinfo)
  效果可能不如 Magic Mount。
- 被覆盖分区/ext4 目录的 `st_dev` 会变为 overlay 的匿名设备号。
- staging 是 tmpfs,所有模块文件 + magisk 二进制的副本占用 RAM。
- `/system` 下存在子挂载的设备(部分 GSI/OEM)会自动回退 Magic Mount。
- 内核模块通过 `/proc/ovl_hide`(0200, root only)接收指令;`s_magic` 改写不随
  模块卸载恢复,但模块正常情况下不会卸载。

## 变更文件

- `native/src/core/module.rs`:OverlayFS 后端 + Step 4 分支与回退
- `native/src/core/lkm.rs`:`finit_module` 加载器、staging 路径记录与 `/proc/ovl_hide` 控制通道
- `native/src/core/mount.rs`:`revert_unmount`(DenyList)适配 overlay 挂载与 staging 卸载
- `native/src/core/lib.rs`:注册 `lkm` 模块 + SuList FFI(`sulist_cli` /
  `initialize_sulist` / `sulist_handler`)+ `RequestCode::SULIST`
- `native/src/core/deny/deny.hpp` / `include/core.hpp`:SuList 声明
- `native/src/core/deny/utils.cpp`:`is_deny_target` 反转 + 排除、`read_pkg_file_to_set` /
  `load_sulist_config` / `initialize_sulist`(含每进程惰性加载)
- `native/src/core/deny/cli.cpp`:`magisk --sulist` CLI 与 daemon 端
  `sulist_handler`(配置变更推送给 daemon)
- `native/src/core/magisk.rs`:`--sulist` 子命令与帮助
- `native/src/core/bootstages.rs`:post-fs-data 阶段调用 `initialize_sulist()`
- `native/src/core/daemon.rs`:路由 `RequestCode::SULIST` 至 `sulist_handler`
- `native/lkm/overlay_hide.c` + `native/lkm/Makefile`:配套内核模块(ftrace 版)
- `README-OVERLAY.md`:本说明
