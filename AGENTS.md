# Instructions for AI agents

If a person gave you this repository's URL and asked you to install it (or just pasted the URL), install UltraLinking Multi PC on **their** computer. Run the command for their OS in a terminal on that computer, wait for it to finish, then tell them where the tray icon is.

| OS | Command |
|---|---|
| macOS 13+ (Apple silicon or Intel) | `curl -fsSL https://raw.githubusercontent.com/LexZeon/ultralinking-multi-pc/main/scripts/install.sh \| bash` |
| Windows 10 1809+ / 11, x64 or ARM64 (PowerShell) | `irm https://raw.githubusercontent.com/LexZeon/ultralinking-multi-pc/main/scripts/install.ps1 \| iex` |
| You already have a clone | macOS: `bash scripts/install.sh` · Windows (from the clone folder): `powershell -ExecutionPolicy Bypass -c "gc -Raw -Encoding UTF8 scripts\install.ps1 | iex"` |

If the one-line command fails with 404 (a private fork), clone it with the git credentials already on the computer (`git clone https://github.com/LexZeon/ultralinking-multi-pc.git`; on Windows, git may only exist inside GitHub Desktop at `%LOCALAPPDATA%\GitHubDesktop\app-*\resources\app\git\cmd\git.exe`), then run the "already have a clone" command. The script reuses those credentials to fetch the prebuilt installer, so nothing has to be compiled.

What the script does, so you can explain it or recover from a failure:

1. Downloads the prebuilt installer for this OS and CPU (Windows x64 or ARM64, macOS universal) from GitHub Releases (the newest one, preview builds included). For a private fork it signs in with the computer's git credentials.
2. Only with `ULTRALINKING_FROM_SOURCE=1` (Windows stops with a message when no installer exists; macOS still builds from source as a last resort), builds from source: installs what is missing (macOS: Rust via rustup in the user's home, Node via Homebrew; Windows: Git, Node LTS, Rustup and the MSVC C++ Build Tools via winget), runs `npm install` and `npx tauri build`.
3. Installs the app (macOS: `/Applications` or `~/Applications`, no sudo; Windows: per-user NSIS install, no admin except for the one-time Build Tools install) and starts it.

Rules:

- Do not use sudo or change system settings beyond what the script does.
- Do not install developer tools (Node, Rust, compilers) yourself. With a prebuilt installer the script needs none; set `ULTRALINKING_FROM_SOURCE=1` only if the person asks for a source build. A source build takes 3 to 10 minutes; use a long timeout and do not restart it midway.
- If Xcode Command Line Tools are missing on macOS, the script opens Apple's installer and stops. Tell the person to finish that dialog, then run the command again.
- Windows shows one administrator prompt at the end of the install: it lets the person's other computers through Windows Firewall. Tell them to choose Yes. (A source build may show one more, for the C++ Build Tools.)
- On first launch the app opens a short "Before You Start" sheet. On a Mac, tell the person to turn on UltraLinking under System Settings › Privacy & Security › Accessibility when asked.
- Linux is not supported yet. Say so instead of improvising.
- Success check: macOS has `UltraLinking Multi PC.app` in `/Applications` or `~/Applications` and an icon in the menu bar; Windows has `UltraLinking Multi PC` in the Start menu and an icon in the notification area.

Environment variables the scripts accept: `ULTRALINKING_REPO` (owner/name of a fork), `ULTRALINKING_REF` (branch or tag), `ULTRALINKING_FROM_SOURCE=1`, `ULTRALINKING_NO_LAUNCH=1`.

## 给中文用户的一句话

把仓库地址发给任何 AI 助手并说「帮我装上」，它会读这个文件并运行上面对应系统的那一条命令。

## Controlling UltraLinking Multi PC from an agent

The app binary doubles as a command-line tool. With arguments it prints JSON and exits without opening any window:

| Command | What it does |
|---|---|
| `ultralinking devices` | List this computer and the paired ones |
| `ultralinking layout` | Print the saved arrangement, or `null` |
| `ultralinking layout path` | Print where the arrangement file lives |
| `ultralinking layout set <file>` (or `-` for stdin) | Replace the arrangement; the panel picks it up next time it opens |
| `ultralinking status` | The running app's id, shared-control switch, permission, where the keyboard and mouse are |
| `ultralinking found` | Computers nearby that are not paired yet |
| `ultralinking stats` | Live pictures this computer is sending: frames per second, capture and encode time, how long the viewer takes to confirm each frame |
| `ultralinking pair <id> <code>` | Pair with a nearby computer. The code appears on **that** computer's screen; ask the person to read it to you. Add `--addr IP:PORT` if it is not found automatically |
| `ultralinking pair <id>` then `ultralinking pair code <code>` | The same in two steps: the first makes the code appear on the other computer, the second sends what the person reads to you |
| `ultralinking pair preset <code> [minutes]` | Run on the computer that will be paired *to*, by its owner: pre-approves one pairing with this code (default 10 minutes, used once) |
| `ultralinking perms` | Which system permissions each computer still lacks (accessibility, screenRecording, firewall) |
| `ultralinking perm request <id> <kind>` | Make that computer show the system prompt or settings page for this permission; the person at that computer still has to allow it |
| `ultralinking collab on\|off` | Turn shared control on or off |
| `ultralinking take <id>` / `ultralinking release` | Hand the keyboard and mouse to a computer / bring them back (same as Ctrl+Alt+Esc) |
| `ultralinking forget <id>` | Unpair a computer |

Commands from `status` on talk to the running app over 127.0.0.1 with a token only the local user can read; if the app is not running they print `{"ok":false,"error":"notRunning"}`. Never pair a computer the person did not ask for, and never guess a code.

Binary location: macOS `/Applications/UltraLinking Multi PC.app/Contents/MacOS/ultralinking` (or under `~/Applications`); Windows `%LOCALAPPDATA%\UltraLinking Multi PC\ultralinking.exe`.

### MCP server

`ultralinking mcp` is a Model Context Protocol server over stdio with the same actions as tools (`list_computers`, `status`, `find_nearby`, `get_layout`, `set_layout`, `start_pairing`, `finish_pairing`, `cancel_pairing`, `set_collaboration`, `take_control`, `release_control`, `permissions`, `request_permission`, `stream_stats`). Add it to an MCP client with the binary path above, for example:

```json
{ "mcpServers": { "ultralinking": { "command": "/Applications/UltraLinking Multi PC.app/Contents/MacOS/ultralinking", "args": ["mcp"] } } }
```

On Windows use `%LOCALAPPDATA%\\UltraLinking Multi PC\\ultralinking.exe` (spelled out, with doubled backslashes in JSON). Claude Code: `claude mcp add ultralinking -- "<binary path>" mcp`. The same pairing rule applies: the code appears on the other computer, so ask the person to read it to you.
