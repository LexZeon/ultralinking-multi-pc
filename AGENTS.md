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

## After installing: offer to connect this assistant

When the install succeeds, ask the person one question: **"Do you want me to connect UltraLinking to me (this assistant), so you can ask me to pair computers, move screens or turn shared control on?"** If they say yes, run the app's own setup with the id of the assistant you are running in:

```
"<binary>" mcp install <client>
```

On Windows the app is a windowed program, so in PowerShell pipe it to make the shell wait and show the JSON: `& "<binary>" mcp install <client> | Out-String`.

`<binary>` is printed by the install script on its last line (`ULTRALINKING_BINARY=…`; see "Binary location" below). `<client>` is one of `claude-desktop`, `claude-code`, `cursor`, `windsurf`, `codex`, `gemini`, `vscode`. It adds only an `ultralinking` entry to that client's MCP config, keeps everything else, and backs the file up first. `"<binary>" mcp clients` shows which assistants are installed and already connected; `"<binary>" mcp prompt` prints the same setup text the panel copies. Then tell the person to restart you or start a new chat so the tools load. If they say no, don't ask again; they can do it later from the panel (sidebar › Connect an AI assistant) or the tray menu.

## If the person sends you the app's path or the in-app prompt

The panel has **Connect an AI assistant › Copy Prompt / Copy Path**. If a person pastes that prompt, or just a path ending in `ultralinking.exe` or `…/Contents/MacOS/ultralinking`, connect yourself the same way: `"<that path>" mcp install <your client id>`. If your client is not in the list, add an MCP server (stdio) named `ultralinking` with that path as the command and `mcp` as the only argument.

Environment variables the scripts accept: `ULTRALINKING_REPO` (owner/name of a fork), `ULTRALINKING_REF` (branch or tag), `ULTRALINKING_FROM_SOURCE=1`, `ULTRALINKING_NO_LAUNCH=1`.

## 给中文用户的一句话

把仓库地址发给任何 AI 助手并说「帮我装上」，它会读这个文件并运行上面对应系统的那一条命令。

## Controlling UltraLinking Multi PC from an agent

The app binary doubles as a command-line tool. With arguments it prints JSON and exits without opening any window:

| Command | What it does |
|---|---|
| `ultralinking devices` | List this computer and the paired ones; `link` says whether each is reached over `lan` or `bluetooth`, `backup` whether the other path is standing by |
| `ultralinking layout` | Print the saved arrangement, or `null` |
| `ultralinking layout path` | Print where the arrangement file lives |
| `ultralinking layout set <file>` (or `-` for stdin) | Replace the arrangement; the panel picks it up next time it opens |
| `ultralinking status` | The running app's id, shared-control switch, permission, where the keyboard and mouse are (`keyboard`: the keyboard alone followed a click on another computer), Bluetooth state (`on` / `centralOnly` / `off` / `unsupported` / `denied`), `feedback`: per computer, how long until its pointer really moved (`ms`), how much of that it spent itself (`busyMs`), and `waitingMs` when it hasn't answered yet (over 1 s the screen says so, over 3 s the keyboard and mouse come back) |
| `ultralinking found` | Computers nearby that are not paired yet |
| `ultralinking stats` | Live pictures this computer is sending: frames per second, capture and encode time, how long the viewer takes to confirm each frame |
| `ultralinking probe <id\|name> [seconds] [--watch]` | Measure the link to that computer for a few seconds (default 10): round trip p50/p95/p99/max, jitter and loss for each path (`lan` TCP, `udp` fast lane, `bluetooth` backup); `race` compares Wi-Fi alone with Wi-Fi plus Bluetooth (whichever arrives first) on the same pings; `--watch` streams that computer's screen meanwhile (live-picture load); plus `loop` (main-loop stalls, `udpFirst`/`tcpFirst`/`btFirst`) and `inject` (cursor snap-back counters) |
| `ultralinking logs [minutes] [--out folder]` | Collect the logs of this computer and every connected one into one folder (default: the config folder's `logs/<time>`), each computer in its own subfolder: `ultralinking.log`, `display-log.jsonl` (every screen change, detach, input switch), `panic.log` and the monitor state files. `minutes` keeps only that many recent minutes. Sent only over the encrypted link between paired computers; keys and pairing data are never included |
| `ultralinking update [status\|latest\|preview\|build.N]` | This computer's version, each paired computer's version (`devices` → `build`) and the self-update state / install a new version now. The app restarts itself, keeps a backup and puts it back if the new version doesn't start within 90 s. Every computer also updates on its own: hourly it installs the GitHub release marked **Latest**, and when a paired computer runs a newer version it installs that same version (while nobody is using it). So updating one computer is enough; the others follow. Turn off in Settings › Update automatically |
| `ultralinking bt-race on\|off` | Also send mouse movement over the Bluetooth backup while Wi-Fi is the main path, using whichever copy arrives first (default on; not saved, for measuring) |
| `ultralinking pair <id> <code>` | Pair with a nearby computer. The code appears on **that** computer's screen; ask the person to read it to you. Add `--addr IP:PORT` if it is not found automatically |
| `ultralinking pair <id>` then `ultralinking pair code <code>` | The same in two steps: the first makes the code appear on the other computer, the second sends what the person reads to you |
| `ultralinking pair preset <code> [minutes]` | Run on the computer that will be paired *to*, by its owner: pre-approves one pairing with this code (default 10 minutes, used once) |
| `ultralinking perms` | Which system permissions each computer still lacks (accessibility, screenRecording, firewall) |
| `ultralinking perm request <id> <kind>` | Make that computer show the system prompt or settings page for this permission; the person at that computer still has to allow it |
| `ultralinking collab on\|off` | Turn shared control on or off |
| `ultralinking take <id>` / `ultralinking release` | Hand the keyboard and mouse to a computer / bring them back (same as Ctrl+Alt+Esc) |
| `ultralinking lock [on\|off]` | Keep the pointer on the computer it is on now (pushing a screen edge won't leave; hotkeys still switch) / let it go; no argument toggles. Same as Ctrl+Alt+L. `devices` shows each computer's `hotkey` number: Ctrl+Alt+that number jumps straight to it |
| `ultralinking buttons release` | A mouse button the system thinks is still held (pointer moves, nothing clicks; `status` → `stuckButtons` lists it after 10 s, 30 s for the left button) gets a release. Works with shared control off. The panel also offers it, and Ctrl+Alt+Esc does it too |
| `ultralinking monitors read\|write` | Monitor control for all computers: `read` only watches and shows who each shared monitor belongs to (never switches inputs, removes screens or changes resolution); `write` (default) lets the monitor follow whoever used it last |
| `ultralinking monitors refresh` | The panel's **Refresh monitors** button: following the ownership the panel shows, every computer switches the shared monitors it owns to its own input and lowers then restores the resolution once to wake them (about 8 s). Does nothing in `read` mode |
| `ultralinking mask <id\|me> [display] [off]` / `ultralinking mask off` | Monitor mask: only the person in front of the screen sees black; the computer keeps working and screenshots, recordings and remote views are unchanged. Where the monitor's brightness can be set (DDC/CI, laptop panels) the backlight also goes to its lowest and comes back with the picture. Without a display it covers every monitor of that computer. `mask off` ends every mask everywhere, like pressing Shift+Esc on a real keyboard (synthetic or remote Shift+Esc doesn't end it). On Windows, notifications and the open Start menu still show over it; suggest Do Not Disturb for the night |
| `ultralinking forget <id>` | Unpair a computer |
| `ultralinking send <id\|name> <file>... [--at nx,ny] [--screen id]` | Drop files on that computer at that spot (0..1 of the screen, default the middle of its main screen), like dragging them onto its picture in Overview. It fetches them over an encrypted data connection, then does a real system drag-and-drop there, so they land in whatever folder or app is under that point. Shared control must be on there |
| `ultralinking shot <id\|name> [screen] [--out file.png]` | Screenshot of that computer (or this one; default the screen its pointer is on) at full resolution, put on **this** computer's clipboard as an image, ready to paste. Also kept as a PNG (`file`); `--out` saves a copy. Needs `view` access for assistants; shared control must be on |
| `ultralinking clipboard` | What is on this computer's clipboard now: kinds (`text`, `html`, `rtf`, `image`, `files`), sizes, image size, file paths |
| `ultralinking transfers` / `ultralinking transfer cancel <id>` | Recent file transfers with progress and state (`receiving`, `retrying`, `done`, `dropped`, `cancelled`, `failed`) / cancel one |
| `ultralinking agent access` | What the person allows assistants to do on each computer: `off`, `view`, `control` |
| `ultralinking agent shot <id\|name> [screen] [--out file.jpg]` | Screenshot of any connected computer (needs `view`) |
| `ultralinking agent request [id\|name] [view\|control]` | Open the panel on the person's screen at "What assistants may do", with that computer highlighted; only the person can allow it there |
| `ultralinking agent click\|double\|right\|move <id\|name> <x> <y>`, `agent drag <id> <x> <y> <x2> <y2>`, `agent scroll <id> up\|down\|left\|right [n]`, `agent key <id> ctrl+c`, `agent type <id> <text>`, `agent nudge <id> <dx> <dy>`, `agent paste <id> <text>` | Act on it (needs `control`; shared control must be on). Keys and mouse arrive as real input, like a keyboard and mouse plugged into that computer: `type` presses one key per character (US keyboard characters; a Chinese/Japanese input method is switched to English while typing), `nudge` moves the mouse relatively (games turn), `paste` goes through the clipboard for Chinese, emoji and the like |
| `ultralinking agent do <id\|name> '<json>'` | The same as JSON (PowerShell 5 strips the inner quotes; prefer the forms above there): `{"action":"click","x":700,"y":400}`; actions `move`, `click`, `double_click`, `triple_click`, `right_click`, `middle_click`, `mouse_down`, `mouse_up`, `drag` (`to_x`,`to_y`), `scroll` (`direction`,`amount`), `key` (`keys`: `"ctrl+c"`, `"primary+s"`), `type` (`text`, any language) |
| `ultralinking agent clip <id\|name> [text]` | Read / write that computer's clipboard (needs `control`) |
| `ultralinking agent end` / `agent log [n]` | Hand the keyboard and mouse back now / recent screenshots and actions |

### Operating every connected computer through this one

An assistant connected to one computer can see and operate all of them (screenshots, mouse, keyboard, clipboard), whatever the arrangement, but only as far as the person allowed in the panel (sidebar › Connect an AI assistant › What assistants may do: off / see / operate, all computers or one by one). If a call returns `notAllowed`, call `request_access` (CLI `agent request`): it opens the panel for the person with the computer highlighted; tell them what you want to do and wait. There is no way for an assistant to grant itself access. If it returns `collabOff`, ask whether to turn shared control on. Work in a loop: screenshot, act, screenshot. Coordinates are pixels of the latest full screenshot of that screen (longest side ≤ 1400). The operated computer shows a frame saying an AI is operating it, and Ctrl+Alt+Esc (Ctrl+Option+Esc on a Mac) on either computer stops you and turns `control` back into `view`.

Commands from `status` on talk to the running app over 127.0.0.1 with a token only the local user can read; if the app is not running they print `{"ok":false,"error":"notRunning"}`. Never pair a computer the person did not ask for, and never guess a code.

Binary location: macOS `/Applications/UltraLinking Multi PC.app/Contents/MacOS/ultralinking` (or under `~/Applications`); Windows `%LOCALAPPDATA%\UltraLinking Multi PC\ultralinking.exe`.

### MCP server

`ultralinking mcp` is a Model Context Protocol server over stdio with the same actions as tools (`list_computers`, `status`, `find_nearby`, `get_layout`, `set_layout`, `start_pairing`, `finish_pairing`, `cancel_pairing`, `set_collaboration`, `take_control`, `release_control`, `permissions`, `request_permission`, `stream_stats`, and for operating any connected computer `agent_access`, `request_access`, `screenshot`, `click`, `move_pointer`, `drag`, `scroll`, `press_keys`, `type_text`, `paste_text`, `move_mouse_by`, `read_clipboard`, `write_clipboard`, `copy_screenshot`, `done_operating`). Add it to an MCP client with the binary path above, for example:

```json
{ "mcpServers": { "ultralinking": { "command": "/Applications/UltraLinking Multi PC.app/Contents/MacOS/ultralinking", "args": ["mcp"] } } }
```

On Windows use `%LOCALAPPDATA%\\UltraLinking Multi PC\\ultralinking.exe` (spelled out, with doubled backslashes in JSON). Claude Code: `claude mcp add ultralinking -- "<binary path>" mcp`. Easier: `"<binary path>" mcp install <client>` writes the right config for Claude Desktop, Claude Code, Cursor, Windsurf, Codex, Gemini CLI or VS Code (`mcp uninstall <client>` takes it out again). The same pairing rule applies: the code appears on the other computer, so ask the person to read it to you.
