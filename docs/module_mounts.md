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
| 模块内容挂载 | `root` 以 `/.magisk/modules`（或旧的 `/adb/modules`）开头 | **保留** |
| 模块目录 tmpfs 骨架 | `source == "magisk"` 且 `root` 以 `/.magisk/worker` 开头，目标目录不是运行时目录 | **保留** |
| Magisk 运行时挂载 | 目标位于 `bin`、`xbin`、`sbin`、`lib`、`lib64` 等目录 | **卸载** |

也就是说，被排除的应用仍能看到主题、字体、overlay 等模块内容，同时 `su`、`magisk`、
Zygisk 库这些属于 Magisk 本体的挂载会被卸载。

## 为什么还不是 VFS 重定向

真正的「VFS 级重定向」（内核在路径解析时直接把 `/system/fonts/x` 指向模块目录，完全不产生
mount，因此 mount 表天然干净、排除与否都一致）发生在内核里，需要 kprobe/内核模块或 LSM
改造。Magisk 是纯用户态方案：`magiskd` 既不能改写内核生成的挂载表，也不能拦截其他进程的
文件访问。用户态唯一能拦截文件访问的途径是 Zygisk 注入，而被排除的应用恰恰不注入，所以
用户态做不到「无挂载 + 排除应用也有模块内容」两者兼得。

因此当前实现是纯用户态能得到的最接近结果：**保留模块内容挂载，只卸载 Magisk 本体挂载**。
代价是被排除应用的 mountinfo 里仍会有模块内容的挂载记录（`source=magisk`）。若需要连这些
记录也彻底消失，只能改用内核模块方案（例如 `magisk_vfs.ko` 做路径重定向，或内核过滤
mount 表），这超出了 Magisk 自身的能力范围。
