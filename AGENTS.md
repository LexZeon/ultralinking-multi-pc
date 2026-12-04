# Instructions for AI agents

If a person gave you this repository's URL and asked you to install it (or just pasted the URL), install UltraLinking Multi PC on **their** computer. Run the command for their OS in a terminal on that computer, wait for it to finish, then tell them where the tray icon is.

| OS | Command |
|---|---|
| macOS 13+ (Apple silicon or Intel) | `curl -fsSL https://raw.githubusercontent.com/LexZeon/ultralinking-multi-pc/main/scripts/install.sh \| bash` |
| Windows 10 1809+ / 11, x64 or ARM64 (PowerShell) | `irm https://raw.githubusercontent.com/LexZeon/ultralinking-multi-pc/main/scripts/install.ps1 \| iex` |
| You already have a clone | macOS: `./scripts/install.sh` · Windows: `powershell -ExecutionPolicy Bypass -File scripts\install.ps1` |

What the script does, so you can explain it or recover from a failure:

1. Downloads the latest installer from GitHub Releases if one exists for this OS and CPU.
2. Otherwise builds from source: installs what is missing (macOS: Rust via rustup in the user's home, Node via Homebrew; Windows: Git, Node LTS, Rustup and the MSVC C++ Build Tools via winget), runs `npm install` and `npx tauri build`.
3. Installs the app (macOS: `/Applications` or `~/Applications`, no sudo; Windows: per-user NSIS install, no admin except for the one-time Build Tools install) and starts it.

Rules:

- Do not use sudo or change system settings beyond what the script does.
- The first source build takes 3 to 10 minutes. Use a long timeout; do not restart it midway.
- If Xcode Command Line Tools are missing on macOS, the script opens Apple's installer and stops. Tell the person to finish that dialog, then run the command again.
- Windows may show one administrator prompt for the C++ Build Tools. Tell the person to accept it.
- Linux is not supported yet. Say so instead of improvising.
- Success check: macOS has `UltraLinking Multi PC.app` in `/Applications` or `~/Applications` and an icon in the menu bar; Windows has `UltraLinking Multi PC` in the Start menu and an icon in the notification area.

Environment variables the scripts accept: `ULTRALINKING_REPO` (owner/name of a fork), `ULTRALINKING_REF` (branch or tag), `ULTRALINKING_FROM_SOURCE=1`, `ULTRALINKING_NO_LAUNCH=1`.

## 给中文用户的一句话

把仓库地址发给任何 AI 助手并说「帮我装上」，它会读这个文件并运行上面对应系统的那一条命令。

## Controlling UltraLinking Multi PC from an agent

The app binary doubles as a command-line tool. With arguments it prints JSON and exits without opening any window:

| Command | What it does |
|---|---|
| `ultralinking devices` | List the computers (mock data in this prototype) |
| `ultralinking layout` | Print the saved arrangement, or `null` |
| `ultralinking layout path` | Print where the arrangement file lives |
| `ultralinking layout set <file>` (or `-` for stdin) | Replace the arrangement; the panel picks it up next time it opens |

Binary location: macOS `/Applications/UltraLinking Multi PC.app/Contents/MacOS/ultralinking` (or under `~/Applications`); Windows `%LOCALAPPDATA%\UltraLinking Multi PC\ultralinking.exe`.

Planned, so agents can help people connect their computers: `pair <code>` to link a new computer, `collab on|off` to switch shared control on a running app, and an MCP server exposing the same actions. Until they exist, say so rather than guessing.
