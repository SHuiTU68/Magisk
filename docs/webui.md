# 模块 WebUI

管理器内置了模块 WebUI 支持。模块在根目录提供 `webroot/index.html` 时，模块卡片会出现 **WebUI**
按钮，点击后在应用内全屏 WebView 中打开页面（与 KernelSU / APatch 一样由页面自己绘制标题栏，
不再额外叠加管理器标题栏，内容延伸到状态栏下方）。

```
/data/adb/modules/<module>/
├── module.prop
└── webroot/
    ├── index.html      # 入口，必需
    ├── style.css
    └── app.js
```

页面资源由管理器以 root 身份从模块 `webroot/` 读取（不会把目录复制到外部存储），并通过虚拟域名
`https://mui.kernelsu.org/` 提供，因此相对/绝对路径引用都可以正常加载。`webroot/` 的权限和 SELinux
上下文不需要额外修改。使用与 KernelSU 相同的虚拟源还能兼容那些检查 origin 或固定加载
`/internal/*` 的模块页面。

管理器还提供 KernelSU/APatch 风格的内置虚拟资源：

| 路径 | 说明 |
| --- | --- |
| `/internal/insets.css` | 系统栏安全区 CSS 变量（`--window-inset-top` 等），页面加载它后 WebView 进入 edge-to-edge，页面需自行避让安全区 |
| `/internal/colors.css` | 当前管理器主题色（Monet / Material 色板）CSS 变量，供模块界面配色 |
| `/internal/insets.js` | 通过 JS 直接设置安全区变量的兼容脚本 |

内置的 `colors.css` 只有页面主动引入时才会生效；为了让未引入它的模块页面（例如 PUI Theme
的 WebUI）也能跟随管理器配色，管理器在返回 HTML 时会自动注入一段 `:root` 覆盖样式，把
Material 色板映射到常见变量名（`--bg`、`--card`、`--line`、`--txt`、`--dim`、`--dim2`、
`--ok`、`--warn`、`--bad`、`--info` 等），并在管理器主题变化时同步更新。进入 WebUI 时有
淡入 + 缩放的过渡动画，页面加载完成后 WebView 内容再渐显，避免白屏突兀切换。

所有响应都带有 `Access-Control-Allow-Origin: *`，`<script type="module" crossorigin>` 构建的
Vite 页面（如 Zygisk Next、KPatch-Next）可以正常加载；小文件会先完整读入内存再交给 WebView，
避免大体积脚本读取中断导致白屏。

## JavaScript API

页面中注入 `window.ksu`（同时提供 `window.magisk` 别名），兼容 KernelSU 模块 WebUI 的常用接口，
也可以直接使用 npm 的 `kernelsu` 库：

| 方法 | 说明 |
| --- | --- |
| `ksu.exec(cmd)` | 同步执行 root 命令，返回 stdout 字符串 |
| `ksu.exec(cmd, options, callback)` | 异步执行；`options` 为 JSON 字符串，支持 `cwd`、`env`；回调 `callback(errno, stdout, stderr)`。命令在独立线程执行，不会阻塞页面渲染 |
| `ksu.spawn(cmd, argsJson, optionsJson, callbackName)` | 异步执行并触发 `stdout/stderr` 的 `data` 事件与 `exit` 事件 |
| `ksu.toast(msg)` | 显示 Toast |
| `ksu.fullScreen(enable)` | 进入/退出全屏（隐藏/恢复系统栏） |
| `ksu.enableInsets(enable)` | 页面启用安全区模式（等价于加载 `/internal/insets.css`） |
| `ksu.enableEdgeToEdge(enable)` | 兼容接口（页面本身已全屏 edge-to-edge） |
| `ksu.moduleInfo()` | 返回当前模块信息的 JSON 字符串 |
| `ksu.listModules()` | 返回所有已安装模块信息的 JSON 数组（Magisk 扩展） |
| `ksu.listPackages(type)` | 返回已安装包名 JSON 数组，`type` 为 `user` / `system` / `all` |
| `ksu.getPackagesInfo(packagesJson)` | 返回包信息 JSON 数组 |
| `ksu.exit()` | 关闭 WebUI 页面 |

### `moduleInfo()` 字段

`moduleDir`、`modulePath`（模块目录）、`webroot`（WebUI 目录）、`id` / `moduleId`、
`name`、`version`、`versionCode`、`author`、`description`、`hasWebUi`（恒为 `true`）、
`manager`（`magisk`）、`managerName`、`managerVersion`、`managerVersionCode`。

```js
const info = JSON.parse(ksu.moduleInfo());
console.log(info.id, info.moduleDir, info.webroot);
const modules = JSON.parse(ksu.listModules());
```

> 注意：WebUI 中的命令以 root 身份执行，页面拥有与模块相同的最高权限，请只安装可信模块。

## 实验性功能页

设置 → Magisk → **实验性功能** 中集中放置实验性开关：

- **AVC 日志伪装**：开关始终显示，不再依赖 `avc_spoof.ko` 是否已加载。对应命令为
  `magisk --avc-spoof on|off`；开启时会尝试从已启用模块的 `kernel/avc_spoof.ko` 加载模块，
  未找到时提示失败。未加载状态下页面会额外显示提示文字，但勾选状态会回退到持久化的开机设置。
- **KPatch-Next LKM**：控制 `post-fs-data` 阶段是否自动加载 `kernelpatch.ko`，对应命令为
  `magisk --kp-lkm on|off`。页面会显示内核版本与 KMI、是否已加载及版本、KPM 数量，以及当前
  检测到的候选 ko 文件（默认在 `/data/adb/magisk/`、`/data/adb/magisk/kp-next/` 或已启用模块的
  `kernel/` 目录查找）。
