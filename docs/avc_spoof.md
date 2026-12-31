# AVC 日志伪装（avc_spoof）

将 SELinux 拒绝日志（AVC denial）中来自或指向 Magisk 域（`u:r:magisk:s0`）的记录，在内核写出审计日志之前改写为普通应用域（`u:r:priv_app:s0:c512,c768`），使 `dmesg` / `logcat -b events` 里不再出现 Magisk 域的拒绝记录。

思路来自 KernelSU 的 `avc_spoof` 功能：在内核 `slow_avc_audit()` 的入口改写 `ssid` / `tsid`。区别在于 KernelSU 的 inline hook 编译在内核里，而 Magisk 是纯用户态方案，所以这里把同样的逻辑做成一个**独立内核模块** `avc_spoof.ko`，并接入 Magisk 的 KO 加载机制和 App 开关。

## 原理

| 项目 | 说明 |
| --- | --- |
| hook 点 | `slow_avc_audit()`（SELinux 审计慢路径），通过 kprobe 注册，不修改内核对原函数的调用 |
| 改写方式 | 在 kprobe `pre_handler` 中直接改写被 hook 函数参数寄存器里的 `ssid` / `tsid` |
| 触发条件 | 模块已启用；`ssid == src_ctx` 或 `tsid == src_ctx` 的 SID；可按需跳过 uid 0 |
| 默认上下文 | 源：`u:r:magisk:s0`，目标：`u:r:priv_app:s0:c512,c768` |
| 作用范围 | 只改审计输出，不改访问控制、不改策略，也不影响任何权限判定 |
| 依赖 | 内核开启 `CONFIG_KPROBES`、`CONFIG_MODULES`，且允许加载未签名模块 |

> 需要说明的是：Magisk 里 root 进程通常运行在 `u:r:magisk:s0` 域（而不是 KernelSU 的 `u:r:su:s0`），所以默认 `src_ctx` 填的是 `u:r:magisk:s0`。如果你的设备日志里出现的是别的域，用模块参数 `src_ctx=...` 调整即可。

## 编译内核模块

内核模块必须和**设备实际运行的内核**匹配（vermagic、KMI 符号、编译器尽量一致），因此需要用目标设备的内核源码树来编译：

1. 获取目标内核源码（厂商内核源码或同 KMI 的 GKI 源码），并已完成一次完整编译，得到 `.config` 与 `Module.symvers`；
2. 用与内核相同的编译器（AOSP 预编译 clang 或内核自带工具链）编译：

```bash
cd tools/avc_spoof
KDIR=/path/to/kernel-source ./build.sh
# 等价于：
# make -C /path/to/kernel-source M=$PWD ARCH=arm64 CROSS_COMPILE=aarch64-linux-android- LLVM=1 modules
```

成功后得到 `tools/avc_spoof/avc_spoof.ko`。也可以用 Makefile 里的变量覆盖 `ARCH`、`CROSS_COMPILE`、`LLVM`（例如 `LLVM=` 改用 GCC）。

常见失败：

| 现象 | 原因 |
| --- | --- |
| `ERROR: modpost: ... undefined!` | `Module.symvers` 不完整或不是同一内核构建产物 |
| 加载时 `Invalid module format` / `no symbol version for module_layout` | 内核版本 / vermagic 不匹配，或内核与模块的编译器配置差异过大 |
| 加载时 `Key was rejected by service`（`EKEYREJECTED`） | 内核开启了模块签名强制校验（`CONFIG_MODULE_SIG_FORCE`），需要换允许未签名模块的内核 |

## 部署与开关

**1. 放入 Magisk 模块的 `kernel/` 目录（推荐，开机自动加载）**

```text
/data/adb/modules/my_avc_spoof/
├── module.prop
└── kernel/
    └── avc_spoof.ko
```

Magisk 在 `post-fs-data` 阶段会自动加载这个 ko（只扫描各模块自己的 `kernel/` 目录，不会使用 `/data/adb/ko`）。

**2. 临时手动加载**

```bash
su
magisk --load-ko /data/local/tmp/avc_spoof.ko enabled=1
```

**3. 开关（持久化到 magisk.db，开机自动恢复）**

```bash
magisk --avc-spoof on      # 启用（模块未加载时会自动尝试从模块 kernel/ 目录加载）
magisk --avc-spoof off     # 关闭
magisk --avc-spoof status  # 查看模块加载状态、当前开关、开机设置
```

- 也可以在 App 的 **设置 → Magisk** 里看到「AVC 日志伪装」开关（只有检测到 `avc_spoof` 模块已加载时才显示）；
- 设置写入 `magisk.db` 的 `settings` 表（key 为 `avc_spoof`），在下次 `post-fs-data` 时由 magiskd 恢复到 `/sys/module/avc_spoof/parameters/enabled`；
- 未设置过（或模块未加载）时不干预模块自身的默认值（由 `modules.load` 参数决定）。

## 模块参数

路径：`/sys/module/avc_spoof/parameters/`，也可以在加载时通过 `modules.load` 传入：

```text
avc_spoof.ko enabled=1 src_ctx=u:r:magisk:s0 dst_ctx=u:r:priv_app:s0:c512,c768 spoof_source=1 spoof_target=1 ignore_uid0=0
```

| 参数 | 默认值 | 说明 |
| --- | --- | --- |
| `enabled` | `0` | 是否启用改写；运行时可读写 |
| `spoof_source` | `1` | 改写源上下文为 `src_ctx` 的记录 |
| `spoof_target` | `1` | 改写目标上下文为 `src_ctx` 的记录 |
| `ignore_uid0` | `0` | 为 1 时跳过由 uid 0 进程触发的记录（与 KernelSU 行为一致） |
| `src_ctx` | `u:r:magisk:s0` | 需要伪装的域上下文（部分设备可用 `u:r:su:s0`） |
| `dst_ctx` | `u:r:priv_app:s0:c512,c768` | 日志中替换显示的上下文 |

## 验证与排错

```bash
# 查看是否加载成功、是否启用
cat /sys/module/avc_spoof/parameters/enabled

# 查看模块加载日志（需要 root）
dmesg | grep avc_spoof
cat /cache/magisk.log | grep -i avc_spoof

# 触发一条 SELinux 拒绝后看日志（例如）
logcat -b events | grep avc
dmesg | grep avc
```

- 如果 `dmesg` 里出现 `avc_spoof: failed to probe slow_avc_audit`，说明内核里没有这个符号或 kprobe 被禁用；
- 如果 `avc_spoof: cannot resolve source context` / `destination context`，说明 `src_ctx` / `dst_ctx` 在当前策略中不存在，用上面参数表改成设备实际的上下文；
- 如果加载报 `ENOENT` / `ENOSYS` / `EKEYREJECTED`，分别参考上面编译表格里的说明。

## KernelPatch-Next KPM 后端

如果设备没有可用的 `avc_spoof.ko`，但已经加载了 KernelPatch-Next（`kernelpatch.ko`，
可在设置 → 实验性功能中开启 KPatch-Next LKM），管理器会在开启 AVC 伪装时自动把内置的
`avc_spoof.kpm` 释放到 `/data/adb/magisk/avc_spoof.kpm` 并通过 supercall 加载。

- 源码位于 `tools/avc_spoof/kpm/avc_spoof.c`，重新编译：
  `KP_DIR=/path/to/KPatch-Next-EXP ./tools/avc_spoof/build_kpm.sh`
- 编译产物 `tools/avc_spoof/avc_spoof.kpm` 会被编译进 Magisk 可执行文件，无需手动复制。
- KPM hook 的是 `slow_avc_audit`，只改写审计输出中的 `ssid`/`tsid`，不改变 SELinux
  策略与访问检查结果；开启/关闭状态仍由 `magisk --avc-spoof on|off` 控制。


## 开关持久化

`magisk --avc-spoof on|off` 会先写入 `magisk.db` 的 `avc_spoof` 设置，再尝试立即应用：

- 若 `avc_spoof.ko` 或 KernelPatch-Next KPM 后端已就绪，会立即启用/关闭；
- 若后端暂未加载，开关仍会成功保存为「已启用」，并在下次启动加载后端（或手动加载）后自动生效。

因此设置页的开关不会因为缺少内核模块而无法打开；页面会显示「未检测到后端」提示，但
勾选状态与持久化设置保持一致。
