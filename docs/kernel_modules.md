# 内核模块（.ko）加载

本仓库在原版 Magisk 的基础上增加了**内置内核模块加载能力**：开机进入 `post-fs-data` 阶段时，`magiskd` 会扫描已启用 Magisk 模块的 `kernel/` 目录，把 `.ko` 文件通过 `finit_module` 系统调用加载进内核；同时提供 `magisk --load-ko` 命令用于手动加载。不会在 `/data/adb` 下创建任何额外的全局目录。

## 1. 存放位置

内核模块随 Magisk 模块分发，放在模块根目录的 `kernel/` 子目录：

```text
/data/adb/modules/<模块ID>/
├── module.prop
├── kernel/
│   ├── foo.ko
│   ├── bar.ko
│   └── modules.load      # 可选
└── ...
```

- 只加载**已启用**模块的 `kernel/`：模块带 `disable` 或 `remove` 标记时不会加载；禁用或卸载模块后其 ko 自动停止加载。
- 加载发生在安全模式检查之后、任何模块脚本（`post-fs-data.sh`）执行之前，因此模块脚本和后续系统服务都可以直接使用这些内核模块。安全模式下不加载任何 ko。
- 多个模块间按模块 ID 字母序加载。

## 2. 加载顺序与参数：`modules.load`

`kernel/` 内可选放置 `modules.load` 文件，格式与 Android `vendor_boot` / `vendor_dlkm` 镜像中的同名文件一致：

- 一行一个模块，`#` 开头为注释，空行忽略；
- 每行第一个字段是 `.ko` 文件名（只允许 `kernel/` 目录内的文件名，不支持子目录）；
- 文件名之后的全部内容会作为模块参数传给内核。

```text
# 先加载依赖
foo.ko
bar.ko debug=1 max_count=16
```

没有 `modules.load` 时，按文件名字典序加载 `kernel/` 下所有 `*.ko`，不带参数。存在依赖关系的 ko 请用 `modules.load` 显式排好顺序。

## 3. 停用某个模块的 ko

在模块的 `kernel/` 目录中放入名为 `disable` 的文件（内容任意），该模块的 ko 全部跳过，日志会记录 `disabled, skip loading kernel modules`。排查问题时不必删除文件；直接禁用整个 Magisk 模块也可以。

## 4. 手动加载

```bash
su
magisk --load-ko /data/local/tmp/foo.ko
magisk --load-ko /data/local/tmp/bar.ko debug=1

也可以使用等价的短命令（`load` 是 `magisk` 的内置 applet）：

```console
magisk load /data/local/tmp/foo.ko
magisk load /data/local/tmp/bar.ko debug=1
```
```

成功或模块已加载返回 0，失败返回 1 并把错误原因打到 stderr。

## 5. 日志与排错

开机加载日志写入 Magisk 日志（`/cache/magisk.log`，Magisk App 的「日志」页面可见），关键字：

```text
my_module/kernel: loading kernel modules
my_module/kernel: loaded kernel module foo.ko
my_module/kernel: failed to load bar.ko: Invalid argument (os error 22) ...
```

常见失败原因（`finit_module` 返回的 errno）：

| errno | 含义 |
| --- | --- |
| `EPERM` / `EACCES` | 缺少 `CAP_SYS_MODULE`，或 SELinux 拒绝（已为 `magisk` 域补上 `kernel:system module_load` 规则，正常不会触发） |
| `EKEYREJECTED` | 内核开启了模块签名强制校验（`CONFIG_MODULE_SIG_FORCE`），未签名或签名不匹配的 ko 会被拒绝 |
| `ENOEXEC` | ko 与内核版本不匹配（vermagic / modversions 不一致），或文件不是合法的内核模块 |
| `ENOSYS` | 内核未启用 `CONFIG_MODULES`，不支持任何模块加载 |
| `EEXIST` | 模块已加载，按成功处理（日志记为 already loaded） |
| `ENOENT` | `modules.load` 里列出的文件名在 `kernel/` 中不存在 |

## 6. 内核前提

Magisk 只能负责「把 ko 交给内核」，能否加载由内核决定：

- 内核必须开启 `CONFIG_MODULES`；
- ko 必须针对当前内核编译：`vermagic`、`modversions`（若开启）、编译器/内核签名校验都要匹配；
- 部分 GKI 设备开启了模块签名强制校验，未签名 ko 无法加载；
- 加载顺序需自行保证依赖（`modules.load`），未知符号会导致加载失败。

## 7. 实现位置

- `native/src/core/kmod.rs`：加载器实现（目录扫描、`modules.load` 解析、`finit_module` 调用、日志）
- `native/src/core/bootstages.rs`：`post-fs-data` 阶段调用 `load_kernel_modules()`
- `native/src/core/magisk.rs`：`--load-ko` 命令行入口
- `native/src/sepolicy/rules.rs`：为 `magisk` 域添加 `allow kernel:system module_load`

## 8. 配套模块：AVC 日志伪装

仓库在 `tools/avc_spoof/` 提供一个示例内核模块 `avc_spoof.ko`（源码 + Kbuild Makefile + 编译脚本），用于把 Magisk 域的 SELinux AVC 拒绝日志改写为 `priv_app`。把它放入某个 Magisk 模块的 `kernel/` 目录即可被本加载器自动加载，并通过 `magisk --avc-spoof on|off|status` 或 Magisk App 设置页开关控制，详见 [avc_spoof.md](avc_spoof.md)。


## 9. KernelPatch（KPatch-Next）LKM 模式

本加载器额外支持 [KPatch-Next-EXP](https://github.com/741afb7/KPatch-Next-EXP) 的实验性 LKM 后端
`kernelpatch.ko`：它通过 syscall 45 提供 root-only supercall 和 KPM 运行时，加载后 KPatch-Next 模块
的 `kpatch` 工具、KPM 加载以及 `service.sh` / `status.sh` 都可以直接工作。

### 自动加载

`post-fs-data` 阶段会在加载其他 `.ko` 和运行任何模块脚本之前，优先查找并加载 KernelPatch LKM：

1. 查找目录：`/data/adb/magisk/kp-next/`、`/data/adb/magisk/`、`/data/adb/magisk/kernel/`、`/data/` 根目录（兼容旧目录 `/data/adb/kp-next/`），以及每个已启用模块的 `kernel/`
   （模块带 `disable`/`remove` 或 `kernel/disable` 时跳过）；
2. 按当前内核选择匹配的构建：从 `uname -r` 解析内核版本，并结合内核 release 字符串中的
   `androidN`（或 `ro.build.version.release`）得到 KMI，例如 `android15-6.6`；
3. 优先级：`<kmi>_kernelpatch.ko`（KPatch-Next-EXP Release 的 `kernelpatch.ko` 资产，如
   `android15-6.6_kernelpatch.ko`，需自行重命名去掉 KMI 前缀或保留均可）最高，其次
   `kernelpatch.ko`、仅匹配大版本号或 Android 版本的 `*kernelpatch*.ko`；将 KMI 构建改成
   `kernelpatch.ko` 直接放入任一启用模块的 `kernel/` 目录也可以；
4. 通用加载器会跳过文件名含 `kernelpatch` 的 `.ko`，统一由上述逻辑处理。

`kernelpatch.ko` 必须由用户自行按设备内核 / KMI 编译（或取用 KPatch-Next-EXP 对应 KMI 的 Release
产物），并满足内核模块签名与 `CONFIG_MODULES` 要求；LKM 目前仅支持 arm64。

### 强制加载（KernelSU / APatch 风格）

类似 KernelSU / APatch 的 `insmod`，Magisk 的 ko 加载器（`magisk load`、开机自动加载、KernelPatch
候选加载都共用）在普通 `finit_module` 失败后按如下规则强制加载：

1. 解析模块 ELF `.modinfo` 里的 `vermagic`，取出模块构建时的内核 `major.minor`；
2. **仅当它与当前运行内核的 `major.minor` 相同**（例如同为 `6.6`）才允许强制加载，否则直接报错
   `module built for X.Y, running kernel A.B`；
3. 用 `/proc/kallsyms` 解析模块的未定义符号（包括未导出的内核符号），把 ELF 符号表中对应条目的
   地址写入并改成 `SHN_ABS`；
4. 通过 `memfd_create` 把（改写后的）模块映像放进匿名内存文件，再以
   `MODULE_INIT_IGNORE_VERMAGIC | MODULE_INIT_IGNORE_MODVERSIONS` 交给 `finit_module`，
   跳过 vermagic 与符号 CRC 校验。整个加载过程完全在内存中完成（与 KernelSU / APatch 一致），
   不需要在 `/data` 上预先存在任何文件，也不会产生临时文件。

因此像 `android15-6.6_kernelpatch.ko`（vermagic `6.6.127-...`）可以在 `6.6.118-WanAnH-...`
内核上加载，也能解析 `kallsyms_lookup_name` 等未导出符号。若内核开启了强制模块签名
（`CONFIG_MODULE_SIG_FORCE`），仍然无法加载未签名模块。

加载失败原因会记录到 `/data/adb/magisk/kp-next/.lkm_error`，并在 `magisk --kp-lkm status`
的 `error:` 行与 App 实验性功能页面中显示。

`magisk load` 还支持直接加载 Magisk 内置的 KernelPatch LKM：只要传入路径的文件名与某个内置
变体一致（例如 `magisk load /data/android15-6.6_kernelpatch.ko`，即使该路径下文件不存在），
就会按当前内核 `major.minor` 自动选择内置 ko 并从内存加载，无需文件真实存在。

### 开关与命令行

设置保存在 Magisk 数据库的 `kpatch_lkm` 键中，默认开启（`-1` / `1`），设为 `0` 后开机不再自动加载：

```bash
magisk --kp-lkm status            # 查看是否已加载、版本、KPM 数量、检测到的 KMI 与候选 ko
magisk --kp-lkm load              # 手动加载自动检测到的 kernelpatch.ko
magisk --kp-lkm load /path/to/kernelpatch.ko
magisk --kp-lkm on                # 持久化开启并立即尝试加载
magisk --kp-lkm off               # 持久化关闭（下次开机生效，已加载的模块本次开机保持）
```

无参调用 `magisk --kp-lkm status` 时输出示例：

```text
module: loaded (version 0.13.16)
kpm: 0
kernel: 6.6.30-android15-8-g... (kmi: android15-6.6)
candidate: /data/adb/modules/KPatch-Next/kernel/android15-6.6_kernelpatch.ko
boot setting: enabled (default)
```

未加载时会额外输出 `error: ...` 说明最近一次失败原因。`magisk load FILE`（与 `magisk --kp-lkm load`）
在 `FILE` 不存在时会按文件名在 `/data/adb/magisk/kp-next/kernel`、`/data/adb/magisk`、`/data` 等搜索目录
和内嵌 LKM 中查找，`/data/android15-6.6_kernelpatch.ko` 这类旧路径也能直接命中内置版本。

### 模块脚本衔接

KPatch-Next-Module-EXP 模块的 `post-fs-data.sh`、`service.sh` 会在模块加载后调用 `kpatch hello` /
`kpatch event` / `kpatch kpm load`。因为 KernelPatch LKM 在模块脚本执行前就已加载，这些命令无需修改
即可使用；把对应 KMI 的 `kernelpatch.ko` 放进 `/data/adb/magisk/`（或 `/data/adb/magisk/kp-next/`、模块 `kernel/` 目录）后
重启即可。也可以在设置 → 实验性功能中直接切换 **KPatch-Next LKM** 开关（等价于 `magisk --kp-lkm on|off`），页面会显示是否已加载、版本、KPM 数量与候选 ko。

## 超级调用探测安全门控

`magisk --kp-lkm` 与 AVC 伪装的 KPM 后端都依赖 KernelPatch 超级调用（syscall 45）。
为避免在内核本身已内置其他 KernelPatch 实现（例如 tosya / WanAnH 内核）时把未编码的
supercall 误发给它们，magisk 只在本内核模块已于本次开机内成功加载后才探测超级调用通道：

- 开机 `post-fs-data` 加载（或 `magisk load` 手动加载）`kernelpatch.ko` 成功后，会在
  `/data/adb/magisk/kp-next/.lkm_active` 写入标记；
- `kpatch_lkm_ready()` 先检查该标记，存在时才发送 hello supercall；
- 每次开机加载器启动前都会清除旧标记，因此标记始终对应当前开机的真实加载状态。

## 集成 kpatch 用户态工具

`kpatch` 命令行二进制（aarch64）已内嵌进 magisk 本体，开机 post-fs-data 阶段会自动释放到
`/data/adb/magisk/kp-next/runtime/bin/kpatch`（并建立指向 Magisk busybox 的符号链接），
因此 KPM 自动加载、rehook、应用排除等开机钩子不依赖 Magisk App 预先解压运行时。
