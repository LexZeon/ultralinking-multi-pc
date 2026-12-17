# 引擎结构（ultralinking-core）

一件事只在一个地方说了算，其他地方只读结果。改代码前先看这里，新功能也照这个分。

| 问题 | 唯一说了算的地方 | 谁来读 |
|---|---|---|
| 这块共享显示器此刻在显示哪台、本机每块屏该用 / 摘 / 不动 | `shared.rs`（纯逻辑，`Tracker::step` → `Plan`） | 摘屏接屏（`engine_displays.rs` 的 `Parked::sync`）、启用接着没启用的屏、光标路线（`World`）、面板（`DeviceView.owners`） |
| 鼠标在哪台、键盘跟去哪台、本机被谁控制 | `engine_handoff.rs` 的 `set_focus` / `set_kb` / `set_controlled` | 其余代码只读 `focus` / `kb_to` / `controlled_by`，不直接赋值 |
| 光标从哪条边能去哪台 | `geometry.rs` 的 `World::routes` / `zones` | 钩子（`Hub::set_zones`） |
| 哪台暂时不在（锁屏、睡眠、离线、没授权） | `engine_skip.rs` 的 `absent` | 路线、键鼠交接 |

## 共享显示器：一块显示器一台电脑，谁后操作是谁的（用户 2026-12-17 定）

「操作」有三个来源，以最后一次为准，覆盖之前的一切判断：
1. **软件**：面板选「仅 X」（排列里 `pinned` + 别的电脑那份标 `away`）→ `why: userSet`。
2. **显示器**：某台读出「在显示我」连着 3 秒（`readsHere`）；或某台读出「不在显示我」连着 1 秒、只剩另一份（`readsAway`，两台共用时就是另一台）。
3. **电脑系统**：本机系统里这块屏自己出现（不是本软件接回 / 启用的）并连着 2 秒（`appeared`）：显示器切到了本机，或用户在系统设置里启用了它。

本机认出的 2、3 由本机把「仅本机」写进排列（`claim`），同步给别的电脑，之后大家都照排列走。一次操作都没见过就照排列（`pinned`）；
都没有就不知道（`unknown`），**不动系统**：摘着的照样摘着，系统里有的不去摘。面板刚改了「给谁用」，本软件正把显示器切过去时，读数还照着改之前那台的，等 10 秒（`SETTLE`）还这么读才算一次操作（不然切换途中会被抢回去 1 秒）。刚出现的屏先等 3 秒（`freshWait`）不摘，本机正读出在显示本机还没稳定也不摘（`iReadHere`）。

不打扰显示器：读显示器只在有动静时读一阵（4 秒），之后不再追着读；不再为了「学输入口」反复读（以前每 0.7 秒读、连读一分钟），本机这一路靠平常读到的记下。

**黑屏自动重新协商**：归本机、刚启用的共享屏，6 秒后看一眼：没读出在显示本机、读不出输入、而这型号在本机回过话（`ddc-ok.json`）→ 电脑以为在送、显示器没接住，降一档再升回（`Platform::relink_display`，Windows 用 ChangeDisplaySettingsEx），每次启用只做一次（display-log `kind: relink`）。

场景测试按真实摆法写在 `shared.rs` 末尾。新发现的显示器问题先在那里加一条场景测试，再改规则。

## 诊断

- `ultralinking status` → `monitors.shared`：每块共享屏归谁、为什么（`userSet` / `readsHere` / `readsAway` / `appeared` / `pinned` / `unknown`），本机每块屏的决定和原因。
- `ultralinking status` → `handoffs`：最近 30 次键鼠归属变化和原因（`edge`、`hotkey…`、`localMouseMoved`、`peerLost`、`hookLost`……）。
- 数据文件夹里的 `display-log.jsonl`（`kind: owner` 是归属变化）和 `ultralinking.log`（`键鼠归属：` 开头的行）。

## 什么时候读显示器（DDC/CI）

读显示器会关掉很多显示器自己的屏幕菜单（OSD），所以不勤问，靠事件：

| 时机 | 读法 |
|---|---|
| 本机系统屏单变了（插拔、启用、摘掉、分辨率） | 马上读，之后 4 秒内 0.4 秒一次 |
| 别的电脑屏单变了 / 读出换了输入 / 说某块屏关了 | 马上读，同上 |
| 人停了 ≥2 秒又碰键鼠（刚才可能在按显示器按钮） | 本机看一眼，并发 `Msg::Look` 请别的电脑各看一眼 |
| 平时兜底 | 只在人正用着这台（3 秒内碰过键鼠）时：协同开 10 秒一次，关 30 秒一次 |
| 系统的杂通知（屏单没变） | 20 秒内最多读一次 |

显示器关着（`Msg::Dark`，协议 18）：电源状态 VCP 0xD6 读出 2–5，或一直稳稳回话（连着回过 3 次）的显示器连着 3 次、12 秒以上不回；时灵时不灵的（Mac 经 HDMI 转接的 ASUS）永远不当关了。
引擎 `is_dark`（engine_displays.rs）是唯一判断：共享显示器正在显示的那台读出它关了，几份都算关；
`World` 里 `Rect.dark` 像拔掉一样被穿过，本机光标也不进（hub away）。诊断：`status.monitors.shared.dark`、display-log `kind=dark`。

## 共享剪贴板跟着人走（PR #24，合进 61zlp4）

被操作的电脑一复制就把剪贴板送回控制方，控制方再转给键鼠此刻所在的那台；接管、交出、键盘跟随时各读一次。改动集中在 engine_clip.rs。
