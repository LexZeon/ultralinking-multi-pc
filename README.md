<div align="center">

<p align="right"><a href="#zh"><img src="docs/images/lang-zh.svg" alt="中文" height="30"></a></p>

<img src="design/app-icon.svg" alt="UltraLinking Multi PC icon" width="96">

# UltraLinking Multi PC

<b>Several computers, one keyboard and mouse. Use them like one multi-monitor desk.</b><br>
<b>电脑好几台，键鼠只要一套：把它们当成一张多显示器的桌子来用。</b>

<a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-1d1d1f" alt="Apache-2.0"></a>
<img src="https://img.shields.io/badge/macOS-13%2B-1d1d1f?logo=apple" alt="macOS 13+">
<img src="https://img.shields.io/badge/Windows-10%20%2F%2011%20·%20x64%20%2B%20ARM64-1d1d1f?logo=windows" alt="Windows 10 / 11, x64 and ARM64">
<a href="https://github.com/LexZeon/ultralinking-multi-pc/releases"><img src="https://img.shields.io/github/v/release/LexZeon/ultralinking-multi-pc?include_prereleases&label=preview&color=1d1d1f" alt="Latest preview"></a>

<img src="docs/images/hero.jpg" alt="The Arrange page: five displays from four computers laid out the way they sit on the desk, shared control on" width="100%">

<a href="#install">🚀 Install</a> · <a href="#features">✨ What it feels like</a> · <a href="#agents">🤖 For AI agents</a> · <a href="#safety">🛡️ Safety</a> · <a href="#thanks">🙏 Thanks</a> · <a href="#zh">📖 中文</a>

<!-- DEMO VIDEO: replace the next line with the link (or an embedded video) once the new demo is ready. -->
**▶ Demo video: coming soon · 演示视频：制作中**

</div>

> **Preview.** UltraLinking Multi PC works across the Macs and Windows PCs on one home or office network, and is tested daily on three of them (a Mac, a Windows ARM64 PC and a Windows x64 PC). Expect rough edges, and press **Ctrl+Alt+Esc** whenever you want your keyboard and mouse back.
>
> **预览版。** 同一个家庭或办公网络里的 Mac 和 Windows 电脑都能连，每天在三台电脑上实测（一台 Mac、一台 Windows ARM64、一台 Windows x64）。还会有毛糙的地方；随时按 **Ctrl+Alt+Esc** 就能把键盘鼠标收回来。

<a id="en"></a>

## 🌍 English

You have a Mac for one thing and a PC for another, maybe a laptop on the side, and a keyboard and mouse in front of each. UltraLinking Multi PC turns them into one desk: lay out every screen the way it really sits, turn on **shared control** in the tray, and push the pointer off an edge onto the next computer. Your keyboard follows. Push back and you are home.

And when a computer is not next to you, open **Overview**: every computer's screen on one map, live, and you can work on any of them right in the picture.

<a id="features"></a>

### ✨ What it feels like

<table>
<tr>
<td width="50%" valign="top"><img src="docs/images/arrange-en.jpg" alt="The Arrange page with every display at its real size" width="100%"><br><sub><b>🖥️ Arrange like monitors</b><br>Each display at its real physical size; drag it to where it sits on your desk. Displays snap, show guides, and only the ones that touch let the pointer through.</sub></td>
<td width="50%" valign="top"><img src="docs/images/overview-en.jpg" alt="Overview: live pictures of every computer, and a note that the keyboard and mouse are now on the MacBook Pro" width="100%"><br><sub><b>🗺️ Overview, live</b><br>Every computer on one map, touching or not, showing what it shows right now. Click Control and the keyboard and mouse go there.</sub></td>
</tr>
<tr>
<td width="50%" valign="top"><img src="docs/images/closeup-en.jpg" alt="One display opened from Overview, with Operate and Look modes" width="100%"><br><sub><b>🔍 Work right in the picture</b><br>Click a display to open it. Operate to click and type on it, Look to just watch. Zoom like a camera; only the part you see is sent, so it stays sharp.</sub></td>
<td width="50%" valign="top"><img src="docs/images/pair-en.jpg" alt="Entering the 6-digit code shown on the other computer" width="100%"><br><sub><b>🔗 Pair with a code</b><br>Computers nearby show up by themselves. A 6-digit code appears on the other computer; type it once and the two remember each other.</sub></td>
</tr>
<tr>
<td width="50%" valign="top"><img src="docs/images/assistant-en.jpg" alt="Connect an AI assistant: Claude Code connected, per-computer See and Operate access" width="100%"><br><sub><b>🤖 Hand it to your AI assistant</b><br>Connect Claude, Cursor, Codex and others in one click. Choose per computer whether an assistant may see or operate it, and for how long.</sub></td>
<td width="50%" valign="top"><img src="docs/images/welcome-en.jpg" alt="Before You Start: network access, keyboard and mouse, open at login" width="100%"><br><sub><b>👋 One short setup</b><br>"Before You Start" asks for the few permissions it needs, once. A computer can even ask another one to show its permission prompt.</sub></td>
</tr>
</table>

<p align="center"><sub>Pictures from the panel's preview with sample computers. Interface in English, 简体中文 and 日本語; it follows your system language.</sub></p>

Also in the box:

- 📁 **Drag files across.** Drag a file from Finder or Explorer over the screen edge and drop it anywhere on the next computer: the desktop, a folder, a chat window, any app. It is a real system drag on that computer, so it lands exactly where you let go. Or drop files onto a computer's live picture in Overview and they land at that spot. Encrypted, with progress at the bottom of the screen; Esc cancels, and a big file picks up where it stopped if the connection drops.
- ⌨️ **Mac ↔ Windows feels native.** ⌘ and Ctrl swap when you cross, so copy and paste stay where your fingers expect. Text you copy on one computer pastes on the next.
- 🖥️ **One monitor, two computers.** A screen wired to two computers can be marked as "in use by another computer", so the pointer and windows stay off it.
- 🎮 **Games are safe.** While a full-screen game holds the pointer, the screen edges don't hand off.
- 🔁 **Comes back by itself.** Opens at login and reconnects after a restart. Layout changes save automatically, sync to your other computers, and can be undone.
- 🪟 **Lives in the tray / menu bar.** Turn shared control on or off, open Arrange or Overview, and that's it.

<a id="install"></a>

### 🚀 Install: give the address to your AI agent

Send this to Claude Code, Codex, Cursor or any agent that can run commands on your computer:

> Please install UltraLinking Multi PC from https://github.com/LexZeon/ultralinking-multi-pc by following its AGENTS.md, then tell me where the tray icon is.

It reads [AGENTS.md](AGENTS.md), downloads the prebuilt installer for your system and starts the app. Nothing is compiled and no developer tools are installed. Do the same on each computer you want to link.

Or run one line yourself:

```bash
# macOS 13+ (Apple silicon or Intel)
curl -fsSL https://raw.githubusercontent.com/LexZeon/ultralinking-multi-pc/main/scripts/install.sh | bash
```
```powershell
# Windows 10 1809+ / 11, x64 or ARM64 (PowerShell)
irm https://raw.githubusercontent.com/LexZeon/ultralinking-multi-pc/main/scripts/install.ps1 | iex
```

- **Windows** shows one administrator prompt at the end: it lets your other computers through Windows Firewall. Choose Yes.
- **Mac**: turn on UltraLinking under System Settings › Privacy & Security › Accessibility when asked. Screen Recording is only asked for when someone first wants to see that Mac's screen.
- Linux is not supported yet.

<a id="agents"></a>

### 🤖 For AI agents

Agents can do more than install it. The app is also a command-line tool that prints JSON, and an MCP server (`ultralinking mcp`), so an assistant can list computers, pair a new one, rearrange screens, hand the keyboard over, and, if you allow it, see and operate any connected computer through this one.

```text
ultralinking devices        computers, paired and this one
ultralinking found          computers nearby, not paired yet
ultralinking pair <id>      shows a code on that computer; the person reads it to the agent
ultralinking layout set -   replace the arrangement
ultralinking take <id>      hand the keyboard and mouse over   ·   ultralinking release
ultralinking send <id> <file>... [--at 0.5,0.5]   drop files at that spot on that computer
```

The full list is in [AGENTS.md](AGENTS.md). Pairing always needs the code from the other computer's screen, so an agent can't pair a computer you didn't ask for.

<a id="safety"></a>

### 🛡️ Safety

- **Ctrl+Alt+Esc** brings your keyboard and mouse back at once, from anywhere. It also stops an AI assistant on the spot.
- Computers talk directly over your local network, encrypted end to end (Noise, the same family of protocol as WireGuard). No account, no cloud, no relay server.
- Pairing uses a one-time 6-digit code checked with SPAKE2; a wrong guess ends the attempt.
- A computer that is being watched or controlled can glow a blue border, so nobody uses it behind your back.
- Assistants only reach the app on the same computer, and only with the access you gave, per computer and for as long as you chose. Every action is in a log you can read.

<details>
<summary>🛠️ <b>Build from source</b></summary>

You need Rust (stable) and Node 18+. Windows needs WebView2 (built into Windows 10/11); a Mac needs the Xcode Command Line Tools.

```bash
npm install
npm run dev        # then look for the tray / menu bar icon
npm run preview    # just the panel, in a browser, with sample computers
```

Or let the installer build it: `ULTRALINKING_FROM_SOURCE=1 bash scripts/install.sh` (macOS) or set the same variable before `scripts\install.ps1` (Windows).

- `crates/ultralinking-core`: discovery, pairing, encrypted links, keyboard and mouse capture and injection, screen pictures.
- `src-tauri`: the tray app, the command line and the MCP server.
- `src`: the panel (plain HTML, CSS and JavaScript). Each language is one file in `src/locales/`; to add one, copy `en.json`, translate it and send a pull request. No code changes needed.
- Design rules are in [DESIGN.md](DESIGN.md); icon sources in `design/`.

</details>

<a id="thanks"></a>

### 🙏 Thanks

- **[Oink](https://github.com/oinkvm/oink)** (Oink Is Not only a KVM) inspired this project: peer-to-peer keyboard and mouse sharing across Windows and Mac, with a desktop app built on Tauri. UltraLinking Multi PC was written independently from scratch; it contains no Oink code and is not affiliated with or endorsed by Oink or its author. Thank you for showing it can be done well.<br>
  Where they differ: UltraLinking arranges every display at its real size and only links the ones that touch; adds Overview, a live map where you can operate any computer from inside its picture; is built to be installed and driven by AI agents (command line, MCP, per-computer access); runs natively on Windows ARM64; and is Apache-2.0. Files are dragged as a real system drag on the receiving computer, so they land exactly where you let go, in any app, and can also be dropped onto a computer's live picture. Oink shares audio, which UltraLinking does not do yet. If that is what you need, go look at Oink.
- UI ideas from [apple-design-skill](https://github.com/dickwu/apple-design-skill) (MIT, Peilin Wu) and [glisse](https://github.com/0kzh/glisse) (MIT, Kelvin Zhang). No code was copied.

License: [Apache-2.0](LICENSE). See [NOTICE](NOTICE). macOS and Windows are trademarks of Apple and Microsoft; this project is not affiliated with them.

---

<a id="zh"></a>

## 🀄 中文

<p align="right"><a href="#top"><img src="docs/images/lang-en.svg" alt="English" height="30"></a></p>

<p align="center"><a href="#zh-install">🚀 安装</a> · <a href="#zh-features">✨ 用起来是什么样</a> · <a href="#zh-agents">🤖 给 AI agent</a> · <a href="#zh-safety">🛡️ 安全</a> · <a href="#zh-thanks">🙏 鸣谢</a></p>

一台 Mac 干这个，一台 PC 干那个，旁边可能还有台笔记本，每台面前都摆一套键盘鼠标。UltraLinking Multi PC 把它们变成一张桌子：照真实位置把每块屏摆好，在托盘里打开**协同模式**，把鼠标推出屏幕边缘，就到了旁边那台电脑，键盘也跟着过去；推回来就回到本机。

不在手边的电脑，打开**总览**：所有电脑的屏幕在一张地图上实时显示，直接在画面上就能操作。

<a id="zh-features"></a>

### ✨ 用起来是什么样

<table>
<tr>
<td width="50%" valign="top"><img src="docs/images/arrange-zh.jpg" alt="排列页：每块屏按真实大小摆放，协同模式已打开" width="100%"><br><sub><b>🖥️ 像排显示器一样排电脑</b><br>每块屏按真实物理尺寸显示，拖到它在桌上的位置。会吸附、有参考线；只有挨着的屏之间鼠标才会穿过去。</sub></td>
<td width="50%" valign="top"><img src="docs/images/overview-zh.jpg" alt="总览：每台电脑的实时画面，提示键盘鼠标已交给 MacBook Pro" width="100%"><br><sub><b>🗺️ 总览，实时画面</b><br>所有电脑一张地图，挨不挨着都在，显示它们此刻的画面。点「操控」，键盘鼠标就交给那台电脑。</sub></td>
</tr>
<tr>
<td width="50%" valign="top"><img src="docs/images/closeup-zh.jpg" alt="从总览点开一块屏，有操作和查看两种模式" width="100%"><br><sub><b>🔍 直接在画面上干活</b><br>点一块屏放大。「操作」模式下直接点击、打字，「查看」模式下只看。像摄像头一样缩放，只传看得见的那块，所以是清楚的。</sub></td>
<td width="50%" valign="top"><img src="docs/images/pair-zh.jpg" alt="输入另一台电脑上显示的 6 位配对码" width="100%"><br><sub><b>🔗 一个配对码连上</b><br>附近的电脑自己会出现。另一台电脑上弹出 6 位码，输一次，两台电脑就记住彼此了。</sub></td>
</tr>
<tr>
<td width="50%" valign="top"><img src="docs/images/assistant-zh.jpg" alt="连接 AI 助手：Claude Code 已接入，可逐台设置查看和操作权限" width="100%"><br><sub><b>🤖 交给你的 AI 助手</b><br>Claude、Cursor、Codex 等一键接入。每台电脑单独决定助手能不能看、能不能操作，给多久。</sub></td>
<td width="50%" valign="top"><img src="docs/images/welcome-zh.jpg" alt="开始之前：网络访问、键盘和鼠标、开机时自动运行" width="100%"><br><sub><b>👋 只设置一次</b><br>「开始之前」把需要的几个权限一次问完。一台电脑还能让另一台弹出它的授权窗口。</sub></td>
</tr>
</table>

<p align="center"><sub>图片来自面板的预览模式，电脑都是示例。界面有简体中文、English、日本語，默认跟随系统语言。</sub></p>

另外还有：

- 📁 **拖着文件过去。** 在 Finder 或资源管理器里拖起一个文件，划过屏幕边缘，放在另一台电脑的任何地方：桌面、文件夹、聊天窗口、任何程序。那台电脑上发起的是一次真正的系统拖放，松手在哪就落在哪。也可以把文件拖到总览里某台电脑的实时画面上，落在画面里松手的位置。全程加密，屏幕下方显示进度，按 Esc 取消；大文件断线了会接着传。
- ⌨️ **Mac 和 Windows 互相操作很顺手。** 跨过去时 ⌘ 和 Ctrl 自动对调，复制粘贴还在手指习惯的位置。一台电脑上复制的文字，到另一台直接粘贴。
- 🖥️ **一台显示器接两台电脑。** 可以标成「正在给别的电脑用」，鼠标和窗口就不会跑到那块屏上。
- 🎮 **打游戏不误交。** 全屏游戏锁住鼠标时，推到屏幕边也不会交出去。
- 🔁 **自己回来。** 开机自动运行，重启后自动重连。排列改动自动保存、同步到其他电脑，可以撤销。
- 🪟 **住在托盘 / 菜单栏里。** 开关协同模式、打开排列或总览，就这些。

<a id="zh-install"></a>

### 🚀 安装：把仓库地址交给你的 AI agent

把下面这句话发给 Claude Code、Codex、Cursor，或者任何能在你电脑上运行命令的 agent：

> 请按照 https://github.com/LexZeon/ultralinking-multi-pc 里的 AGENTS.md 帮我装上 UltraLinking Multi PC，装好后告诉我托盘图标在哪。

它会读 [AGENTS.md](AGENTS.md)，下载适合你系统的预编译安装包并启动。不用编译，也不会给你装开发工具。每台想连起来的电脑都这样装一次。

也可以自己运行一行：

```bash
# macOS 13+（Apple 芯片或 Intel）
curl -fsSL https://raw.githubusercontent.com/LexZeon/ultralinking-multi-pc/main/scripts/install.sh | bash
```
```powershell
# Windows 10 1809+ / 11，x64 或 ARM64（PowerShell）
irm https://raw.githubusercontent.com/LexZeon/ultralinking-multi-pc/main/scripts/install.ps1 | iex
```

- **Windows** 最后会弹一次管理员确认：让你的其他电脑能穿过 Windows 防火墙连进来。选「是」。
- **Mac**：提示时在「系统设置 › 隐私与安全性 › 辅助功能」里打开 UltraLinking。「屏幕录制」只在第一次有人要看这台 Mac 的屏幕时才问。
- 暂不支持 Linux。

<a id="zh-agents"></a>

### 🤖 给 AI agent

agent 不只能帮你装。程序本身也是一个输出 JSON 的命令行工具，还是一个 MCP 服务器（`ultralinking mcp`）：助手可以列出电脑、配对新电脑、重新摆屏幕、把键盘交出去；你允许的话，还能经由这台电脑查看和操作任何一台连着的电脑。

```text
ultralinking devices        已配对的电脑和本机
ultralinking found          附近还没配对的电脑
ultralinking pair <id>      在那台电脑上显示配对码，由你念给 agent
ultralinking layout set -   替换排列
ultralinking take <id>      把键盘鼠标交过去   ·   ultralinking release 收回
ultralinking send <id> <文件>... [--at 0.5,0.5]   把文件放到那台电脑屏上的这个位置
```

完整列表见 [AGENTS.md](AGENTS.md)。配对一定要另一台电脑屏幕上的码，所以 agent 没法连你没让它连的电脑。

<a id="zh-safety"></a>

### 🛡️ 安全

- 任何时候按 **Ctrl+Alt+Esc**，键盘鼠标立刻回到本机；正在操作的 AI 助手也会马上停下。
- 电脑之间在局域网里直连，端到端加密（Noise，和 WireGuard 同一族的协议）。没有账号、没有云、没有中转服务器。
- 配对用一次性 6 位码，SPAKE2 校验；猜错一次这次配对就作废。
- 被看或被操作的电脑可以亮一圈蓝边，没人能背着你用它。
- 助手只能在同一台电脑上和本程序说话，并且只有你给的权限：逐台给、给多久你定。每个动作都记在日志里，随时能看。

<details>
<summary>🛠️ <b>从源码编译</b></summary>

需要 Rust（stable）和 Node 18+。Windows 需要 WebView2（Win10/11 自带），Mac 需要 Xcode 命令行工具。

```bash
npm install
npm run dev        # 启动后看托盘 / 菜单栏图标
npm run preview    # 只看面板：浏览器里打开，用示例电脑
```

也可以让安装脚本来编译：`ULTRALINKING_FROM_SOURCE=1 bash scripts/install.sh`（macOS），Windows 上设同样的环境变量再运行 `scripts\install.ps1`。

- `crates/ultralinking-core`：发现、配对、加密连接、键鼠捕获和注入、屏幕画面。
- `src-tauri`：托盘程序、命令行和 MCP 服务器。
- `src`：面板（纯 HTML、CSS、JavaScript）。每种语言一个文件，在 `src/locales/`；想加一种语言，复制 `en.json` 翻译后提 PR 就行，不用改代码。
- 设计规范见 [DESIGN.md](DESIGN.md)，图标源文件在 `design/`。

</details>

<a id="zh-thanks"></a>

### 🙏 鸣谢

- 本项目受 **[Oink](https://github.com/oinkvm/oink)**（Oink Is Not only a KVM）启发：点对点、跨 Windows 和 Mac 共享键盘鼠标，用 Tauri 做桌面程序。UltraLinking Multi PC 是从零独立写的，不含 Oink 的任何代码，与 Oink 及其作者没有关联，也没有得到其认可。谢谢 Oink 证明了这件事能做好。<br>
  不一样的地方：UltraLinking 按真实尺寸摆每一块屏，只连挨着的屏；多了「总览」，一张实时地图，能在画面里直接操作任何一台电脑；从一开始就为 AI agent 安装和操控而做（命令行、MCP、逐台授权）；原生支持 Windows ARM64；许可证是 Apache-2.0。拖文件时在接收的电脑上发起一次真正的系统拖放，松手在哪就落在哪、任何程序都能接，还能直接拖到总览里某台电脑的画面上。Oink 能共享声音，这个 UltraLinking 还没有；需要的话可以去看看 Oink。
- 界面思路参考了 [apple-design-skill](https://github.com/dickwu/apple-design-skill)（MIT，Peilin Wu）和 [glisse](https://github.com/0kzh/glisse)（MIT，Kelvin Zhang），没有复制它们的代码。

许可证：[Apache-2.0](LICENSE)，另见 [NOTICE](NOTICE)。macOS 和 Windows 分别是 Apple 和 Microsoft 的商标，本项目与它们无关。
