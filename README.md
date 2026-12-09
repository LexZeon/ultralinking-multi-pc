# UltraLinking Multi PC

把你登录过的几台电脑连成一套：在托盘里打开「协同模式」，鼠标键盘就能像多显示器一样从一台电脑划到另一台。
现在是预览版，Windows（x64 / ARM64）和 macOS 都能用，三台电脑互联已在真机上测通。主要有三块：

1. **托盘**：图标常驻托盘（Windows）/ 菜单栏（Mac）。右键菜单里可以开关协同模式、打开排列面板、退出；左键单击直接打开面板。关闭面板窗口只是隐藏，程序留在托盘。
2. **排列页**：每块显示器按实际物理大小画出来，可以单独拖动（按住 Option/Alt 拖整台电脑），拖右下角调大小，拖动中靠近边线、中线会吸住并显示参考线。只有挨着的电脑之间鼠标才会穿过去。两台电脑挨着的地方有连接按钮，可以单独断开；多选后可以编组一起移动。侧栏写出鼠标路线，比如「DELL U2723QE 从右边出去 → MacBook Pro · Studio Display」。改动自动保存并同步到其他电脑，放错了按 ⌘Z / Ctrl+Z 撤销。附近还没连上的电脑直接出现在侧栏，点「连接」就开始配对；装好的版本默认开机自动运行（托盘菜单里可关）。
3. **总览页**（和排列分开）：所有电脑一张地图，不管挨不挨着。这里不改摆放，只看和操控：打开「实时画面」后每块屏显示那台电脑此刻的画面，点一块屏放大，直接在画面上操作；侧栏的「操控」把键盘鼠标整个交给那台电脑；点侧栏的电脑地图会飞过去。托盘菜单可以直接打开排列或总览。
   两页都能像地图一样缩放和平移：滚轮或双指捏合缩放，拖动或双指滑动平移，`+` `-` `0` 快捷键；两页各记各的视角。

第一次打开会有一页「开始前」：逐项打开需要的系统权限（Mac 的辅助功能、Windows 防火墙），状态一目了然；别的电脑缺权限时，侧栏里可以直接让那台弹出授权。

## 一句话安装

把仓库地址发给任何 AI 助手（Claude、Codex、Cursor……）说「帮我装上」就行，它会照 [AGENTS.md](AGENTS.md) 运行安装命令。自己装也只要一条：

```bash
# macOS
curl -fsSL https://raw.githubusercontent.com/LexZeon/ultralinking-multi-pc/main/scripts/install.sh | bash
```
```powershell
# Windows（PowerShell）
irm https://raw.githubusercontent.com/LexZeon/ultralinking-multi-pc/main/scripts/install.ps1 | iex
```

脚本直接下载对应系统和 CPU 的预编译安装包（Windows x64/ARM64、macOS 通用包），不用装任何开发工具；想从源码编译设 `ULTRALINKING_FROM_SOURCE=1`。

## 让 AI 助手帮你连电脑

接上以后，可以直接跟 Claude、Cursor、Codex 这类助手说「把那台电脑连上」「把 Mac 挪到左边」「打开协同」。配对码只显示在被连的那台电脑屏幕上，助手会问你要。三种接法，任选一种：

1. **装的时候**：让 agent 照 [AGENTS.md](AGENTS.md) 安装，装完它会问你要不要把软件接到它自己身上，说「要」就行。
2. **在软件里**：侧栏底部（或托盘菜单）点「连接 AI 助手」，本机装了的助手一键接入；别的助手点「复制提示词」粘给它，或者「复制路径」把程序路径发给它，它会自己接好。
3. **命令行**：`ultralinking mcp install <助手>`，助手可以是 `claude-desktop`、`claude-code`、`cursor`、`windsurf`、`codex`、`gemini`、`vscode`（`auto` = 本机装了的全部）；`ultralinking mcp clients` 看装了哪些、接没接上。

手动配置也可以：在助手的 MCP 设置里加一个 stdio 服务，命令是程序路径（Windows `%LOCALAPPDATA%\UltraLinking Multi PC\ultralinking.exe`，Mac `/Applications/UltraLinking Multi PC.app/Contents/MacOS/ultralinking`），参数 `mcp`。只改 `ultralinking` 这一项，原来的设置都保留，第一次改之前会留一份 `.ultralinking-backup`。

### 经由一台电脑看、操作所有电脑

助手只要接在一台电脑上，就能截任何一台连上的电脑的屏、在上面点按、拖动、滚动、按快捷键、打字（中文也行，走粘贴，输入法不捣乱，用完把剪贴板换回去）、读写剪贴板，和地图总览一样不受排列里挨不挨着的限制。比如在 Windows 上跟 Claude 说「在 Mac 上打开设置，切成深色模式」。

- **授权只有你能给**：「连接 AI 助手」里的「助手能做什么」，所有电脑一键设，或逐台设：关 / 只看（截屏）/ 操作（键鼠、剪贴板），有效期可选一直、1 小时、8 小时。默认全关。授权只能在面板里点：本机任何程序都能跑命令行和 MCP，所以助手只能用 `request_access`（命令行 `ultralinking agent request`）把面板打开到这一栏、标出它想要的那台，点不点由你。
- **看得见**：助手在操作哪台，那台四周亮框、顶上写「“X”上的 AI 助手正在操作本机」，不管蓝框开关开没开；助手所在的电脑顶上也写着它在操作哪台。10 秒没动作就把键鼠还回去。
- **急停**：在助手所在的电脑或被操作的那台按 Ctrl+Alt+Esc（Mac ⌃⌥⎋），立刻停下，所有「操作」授权降为「只看」，要你重新打开。
- **日志**：每次截屏和操作（包括被拒的和原因）都记在本机 `agent-log.jsonl`（打字只记字数，不记内容），面板里能看最近几条，`ultralinking agent log` 看更多。
- MCP 工具：`request_access`、`screenshot`、`click`、`move_pointer`、`drag`、`scroll`、`press_keys`、`type_text`、`paste_text`、`move_mouse_by`、`read_clipboard`、`write_clipboard`、`done_operating`、`agent_access`。坐标是那块屏最近一张截图里的像素（长边最多 1400）。
- 键鼠和人用的跨屏键鼠走同一条路，就像那台电脑接了键盘鼠标：`press_keys` 按真实快捷键；`type_text` 逐键按下抬起（只限键盘上的字符，中文/日文输入法打字时临时切英文、打完切回）；`move_mouse_by` 相对移动，游戏里能转视角；中文、表情等用 `paste_text`（剪贴板粘贴，用完还原）。
- 要开着协同模式（它是所有电脑一起的总开关）。
- 读剪贴板、粘贴文字、「AI 正在操作」提示和对方急停需要两边都是这一版；旧版的电脑只能截屏、点按、打英文。

## 排列和总览

- **排列**：每块屏按实际物理大小显示（系统报的毫米数），可以单独拖动，一台电脑的几块屏也能分开摆；按住 Option/Alt 拖动整台电脑。选中后拖右下角调大小，双击把手回到实际大小。只有挨着的屏之间鼠标会穿过去，跨电脑时按比例换算位置。
- **总览**：打开「实时画面」后，每块屏显示那台电脑此刻的画面（只请求看得见的屏，清晰度跟着地图缩放走）。点一块屏放大来看：「操作」模式下直接在画面上点击、滚动、打字，操作那台电脑，不要求挨着；「查看」模式下只看。⌘/Ctrl+滚轮或双指捏合像摄像头一样放大缩小，放大时只传看得见的那一块，所以是清楚的。Ctrl+Alt+Esc 立刻停止操作。被看、被操作的电脑四周会亮一圈蓝边。
- 看屏需要被看的电脑开着协同模式；Mac 还要允许「屏幕与系统录音」（打开实时画面、或第一次有人来看时才请求）。
- 现在的 Mac 预览包没有正式签名，换新版后 macOS 会把它当成另一个程序，「辅助功能」和「屏幕与系统录音」要在系统设置里关掉再打开一次（或用「－」删掉再「＋」加回来），然后重开软件。
- 画面目前是系统截屏 + JPEG，按对方处理的节奏发（慢了自动降帧，画面不变不发）。下一步换成硬件 H.264/HEVC 编码以达到 60 帧、低于 50 毫秒。

## 连接方式：局域网 + 蓝牙

两台电脑之间可以走局域网（Wi-Fi / 网线），也可以走低功耗蓝牙，两条路同时工作，每一对电脑各自选路：

- 在同一个网络里：走局域网，蓝牙同时连着当热备用。Wi-Fi 一断立刻换到蓝牙，键盘鼠标不断；网络回来后自动换回去。
- 不在同一个网络里（比如一台连公司 Wi-Fi、一台没联网）：在蓝牙上互相发现、配对、共享键鼠和剪贴板。
- 可以混着来：A 只靠蓝牙、B 只靠局域网，第三台 C 同时用蓝牙连 A、用局域网连 B。
- 不需要先在系统设置里配对蓝牙；身份验证和加密和局域网完全一样（配对码 + Noise 加密）。
- 蓝牙一秒只能传几十 KB：键鼠和剪贴板文字（64 KB 以内）走得动，实时画面不走蓝牙，总览里会写明原因。
- Mac 第一次会问能不能用蓝牙，选「允许」；Windows 需要蓝牙网卡支持「外围设备」角色才能被别人连（近几年的网卡基本都支持；不支持时只能去连别人）。

## 开发运行

需要 Rust（stable）和 Node 18+。Windows 需要 WebView2（Win10/11 一般自带），Mac 需要 Xcode 命令行工具。

```bash
npm install
npm run dev      # 启动后看托盘/菜单栏图标
```

只想看面板，不装 Rust 也行：用任意静态服务器打开 `src/` 目录（`npm run preview`），浏览器里会出现一个模拟的托盘按钮在右下角，布局存在 localStorage。

## 目录

```
src/                 面板前端（纯 HTML/CSS/JS，无框架）
  layout.js          吸附、对齐、邻接边、连通性检查
  i18n.js            读取语言文件
  locales/*.json     每种语言一个文件（托盘菜单也用它）
  api.js             在 Tauri 里调 Rust 命令；在浏览器里用 localStorage 模拟
  main.js            拖动、渲染、保存
src-tauri/src/lib.rs 托盘菜单、协同模式状态、模拟设备、布局读写
src-tauri/src/i18n.rs 托盘菜单读语言文件
scripts/install.*   一键安装（macOS / Windows）
AGENTS.md           给 AI 助手看的安装说明
```

布局保存位置：系统的应用配置目录下 `dev.ultralinking.multipc/layout.json`
（Windows：`%APPDATA%`，Mac：`~/Library/Application Support`）。
格式（v2）：`{"version":2,"devices":[{"id","x","y","pose":null}]}`，每台电脑一个偏移，单位是虚拟桌面像素，本机第一块屏左上角为 (0,0)。
每块屏的位置 = 电脑偏移 + 它在系统设置里的位置。显示器还带 `physicalMm`（实际尺寸），`pose` 留给以后的 VR/AR 版放三维位置和朝向。

## 性能

`node scripts/perf.mjs <面板地址>` 用无头 Chrome 测首屏、平移缩放的帧间隔、事件处理耗时、拖动松手的重排耗时和内存，输出 JSON 方便前后对比。加 `?stress=30` 可以模拟 30 台电脑、60 块屏。

做法：元素只在结构变化时重建；平移缩放只改 `transform`，每帧最多算一次；滚轮里不读排版信息。

## 技术选型（目前是猜测，欢迎推翻）

| 选择 | 为什么 | 待确认 |
|---|---|---|
| Tauri 2（Rust + 系统 WebView） | 一套代码出 Windows 和 Mac；安装包小；Rust 适合以后写底层的键鼠捕获和网络 | 是否接受 Rust |
| 前端不用框架 | 原型只有一个面板，框架是负担 | 面板变复杂后可能换 Svelte 或 React |
| 布局存本地 JSON | 原型够用 | 以后要在各台电脑之间同步布局 |
| 「登录过的电脑」= 模拟列表 | 还没决定账号体系 | 用账号登录同步设备列表，还是局域网自动发现 + 配对码 |

后面真正连接电脑时还要定：键鼠捕获方式（Windows 低级钩子 / Mac CGEventTap + 辅助功能权限）、传输（局域网 QUIC 或 TCP+TLS）、点对点还是主从。

## 语言

界面和托盘菜单默认跟随系统语言，面板左下角可以切换。现在有简体中文、English、日本語。

**加一种语言不用改代码**：复制 `src/locales/en.json`，改名成新语言代码（如 `ko.json`、`fr.json`、`zh-TW.json`），翻译里面的文字，`_name` 写这种语言自己的名字，提交即可。没翻译的词自动用英文。桌面版编译时会自动把所有语言文件打进程序；浏览器预览运行 `npm run locales` 刷新语言列表。

## 设计

完整规范见 [DESIGN.md](DESIGN.md)，图标源文件在 `design/`。

面板按「极简、像艺术品」的方向做：界面本身近乎无彩，排列区像一间安静的展厅，每台电脑是一块发光的画布，颜色只留给画面和一个主按钮。
分层遵循 Apple 的人机界面指南：侧栏、开关、托盘菜单属于功能层，用玻璃材质；排列区属于内容层，不用玻璃。
桌面版窗口底材用系统材质（Mac 毛玻璃，Win11 Mica），通过 `window-vibrancy` 实现；浏览器预览里用 CSS `backdrop-filter` 近似。
支持深色模式、减少透明度、增强对比度、减少动态效果。

## 鸣谢

- UI 设计参考了 [apple-design-skill](https://github.com/dickwu/apple-design-skill)（MIT，Peilin Wu）整理的 Apple HIG 与 Liquid Glass 跨平台做法，以及 [glisse](https://github.com/0kzh/glisse)（MIT，Kelvin Zhang）的 Liquid Glass 网页实现思路。没有复制它们的代码。
- 产品思路参考了 [Oink](https://github.com/oinkvm/oink)（Oink Is Not only a KVM）：点对点、跨 Windows/Mac、用 Tauri 做桌面外壳。本项目没有使用 Oink 的任何代码，与 Oink 无隶属关系。谢谢 Oink 的作者。

## 许可证

[Apache-2.0](LICENSE)。
