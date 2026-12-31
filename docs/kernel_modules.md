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
