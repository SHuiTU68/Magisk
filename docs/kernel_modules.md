# 内核模块（.ko）加载

本仓库在原版 Magisk 的基础上增加了**内置内核模块加载能力**：开机进入 `post-fs-data` 阶段时，`magiskd` 会扫描已启用 Magisk 模块的 `kernel/` 目录与 `/data/adb/magisk` 下的 `.ko`，通过 `finit_module` 系统调用加载进内核；同时提供 `magisk load` 命令用于手动加载、列出和卸载模块。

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

也可以直接放在 `/data/adb/magisk/kernel/` 或 `/data/adb/magisk/` 下，开机同样会自动加载。

- 只加载**已启用**模块的 `kernel/`：模块带 `disable` 或 `remove` 标记时不会加载；禁用或卸载模块后其 ko 自动停止加载。
- 加载发生在安全模式检查之后、任何模块脚本（`post-fs-data.sh`）执行之前，因此模块脚本和后续系统服务都可以直接使用这些内核模块。安全模式下不加载任何 ko。
- 多个模块间按模块 ID 字母序加载；`/data/adb/magisk/kernel`、`/data/adb/magisk` 先于模块目录加载。
- 已经在 `/proc/modules` 中的模块会被直接跳过，不会重复读取或加载。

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

## 4. 手动加载、查看与卸载

```bash
su
magisk load /data/local/tmp/foo.ko
magisk load /data/local/tmp/bar.ko debug=1
magisk load foo                 # 按文件名在搜索目录中查找
magisk --load-ko /data/local/tmp/foo.ko   # 等价写法

magisk load --list              # 列出已加载模块（/proc/modules）与可加载的 ko 路径
magisk load --unload foo        # 卸载模块（自动把 - 归一化为 _）
```

`magisk load FILE` 在 `FILE` 不是现存路径时，会按文件名依次在 `/data/adb/magisk/kernel`、`/data/adb/magisk`、各已启用模块的 `kernel/` 以及 `/data` 下查找；文件名省略 `.ko` 时也会尝试补全 `.ko`。

成功、已加载或卸载成功返回 0，失败返回 1 并把原因打到 stderr。

## 5. 强制加载（KernelSU / APatch 风格）

普通 `finit_module` 因 vermagic / 符号 CRC 不符返回 `ENOEXEC` 或 `EKEYREJECTED` 时，加载器自动进入强制加载流程（开机加载与 `magisk load` 共用）：

1. 解析模块 ELF `.modinfo` 里的 `vermagic`，取出模块构建时的内核 `major.minor`；
2. **仅当它与当前运行内核的 `major.minor` 相同**（例如同为 `6.6`）才允许强制加载，否则直接报错 `module built for X.Y, running kernel A.B; force-load requires the same kernel major.minor`；
3. 用 `/proc/kallsyms` 解析模块的未定义符号（包括未导出符号），把 ELF 符号表对应条目改为 `SHN_ABS` 并写入符号地址；`/proc/kallsyms` 只读取一次并缓存，供本次进程内所有 ko 共用；
4. 通过 `memfd_create` 把（改写后的）模块映像放进匿名内存文件，再以 `MODULE_INIT_IGNORE_VERMAGIC | MODULE_INIT_IGNORE_MODVERSIONS` 交给 `finit_module`，跳过 vermagic 与符号 CRC 校验。整个过程在内存中完成，不在 `/data` 留下任何文件；`memfd_create` 被禁用时自动回退为临时文件方式（加载后立即删除）。

因此同大版本不同小版本编译的模块（如 vermagic `6.6.127-...` 在 `6.6.118-...` 内核上）也可以加载，并能解析 `kallsyms_lookup_name` 等未导出符号。若内核开启了强制模块签名（`CONFIG_MODULE_SIG_FORCE`），仍然无法加载未签名模块。

## 6. 日志与排错

开机加载日志写入 Magisk 日志（`/cache/magisk.log`，Magisk App 的「日志」页面可见），关键字：

```text
my_module/kernel: loading kernel modules
my_module/kernel: loaded kernel module foo.ko
my_module/kernel: kernel module foo.ko already loaded
my_module/kernel: failed to load bar.ko: ... (bound 39 symbol(s); unresolved(2): foo, bar)
```

常见失败原因（`finit_module` 返回的 errno）：

| errno | 含义 |
| --- | --- |
| `EPERM` / `EACCES` | 缺少 `CAP_SYS_MODULE`，或 SELinux 拒绝（已为 `magisk` 域补上 `kernel:system module_load` 规则，正常不会触发） |
| `EKEYREJECTED` | 内核开启了模块签名强制校验（`CONFIG_MODULE_SIG_FORCE`），未签名或签名不匹配的 ko 会被拒绝 |
| `ENOEXEC` | ko 与内核版本不匹配（vermagic / modversions 不一致），或文件不是合法的内核模块 |
| `ENOSYS` | 内核未启用 `CONFIG_MODULES`，不支持任何模块加载 |
| `EEXIST` | 模块已加载，按成功处理（日志记为 already loaded） |
| `ENOENT` | `modules.load` 里列出的文件名在 `kernel/` 中不存在；强制加载时也可能是仍有未解析符号 |

强制加载失败的错误信息末尾会附带 `bound N symbol(s)` 与 `unresolved(M): ...`，可直接看出哪些内核符号在 `/proc/kallsyms` 中拿不到（通常与 `kptr_restrict` 或 SELinux 限制有关）。

## 7. 内核前提

Magisk 只能负责「把 ko 交给内核」，能否加载由内核决定：

- 内核必须开启 `CONFIG_MODULES`；
- ko 需针对当前内核编译：同大版本可通过强制加载兼容小版本差异，但主次版本不同（如 6.12 的 ko 放到 6.6 内核）会被拒绝；
- 部分 GKI 设备开启了模块签名强制校验，未签名 ko 无法加载；
- 加载顺序需自行保证依赖（`modules.load`），或依赖强制加载的符号绑定。

## 8. 实现位置

- `native/src/core/kmod.rs`：加载器实现（目录扫描、`modules.load` 解析、ELF 解析、kallsyms 符号绑定、memfd/`finit_module` 调用、`--list`/`--unload`、日志）
- `native/src/core/bootstages.rs`：`post-fs-data` 阶段调用 `load_kernel_modules()`
- `native/src/core/magisk.rs`：`load` / `--load-ko` 命令行入口
- `native/src/sepolicy/rules.rs`：为 `magisk` 域添加 `allow kernel:system module_load`

## 9. 配套模块：AVC 日志伪装

仓库在 `tools/avc_spoof/` 提供一个示例内核模块 `avc_spoof.ko`（源码 + Kbuild Makefile + 编译脚本），用于把 Magisk 域的 SELinux AVC 拒绝日志改写为 `priv_app`。把它放入某个 Magisk 模块的 `kernel/` 目录或 `/data/adb/magisk/` 即可被本加载器自动加载，并通过 `magisk --avc-spoof on|off|status` 或 Magisk App 实验性功能页开关控制，详见 [avc_spoof.md](avc_spoof.md)。
