# 引擎结构（ultralinking-core）

一件事只在一个地方说了算，其他地方只读结果。改代码前先看这里，新功能也照这个分。

| 问题 | 唯一说了算的地方 | 谁来读 |
|---|---|---|
| 这块共享显示器此刻在显示哪台、本机每块屏该用 / 摘 / 不动 | `shared.rs`（纯逻辑，`Tracker::step` → `Plan`） | 摘屏接屏（`engine_displays.rs` 的 `Parked::sync`）、启用接着没启用的屏、光标路线（`World`）、面板（`DeviceView.owners`） |
| 鼠标在哪台、键盘跟去哪台、本机被谁控制 | `engine_handoff.rs` 的 `set_focus` / `set_kb` / `set_controlled` | 其余代码只读 `focus` / `kb_to` / `controlled_by`，不直接赋值 |
| 光标从哪条边能去哪台 | `geometry.rs` 的 `World::routes` / `zones` | 钩子（`Hub::set_zones`） |
| 哪台暂时不在（锁屏、睡眠、离线、没授权） | `engine_skip.rs` 的 `absent` | 路线、键鼠交接 |

## 共享显示器的规则（shared.rs）

1. 同一块显示器 = 各台上同型号的那一块（每台只一块这个型号才算）。
2. 「在显示 X」：X 亲自读出在显示自己、连着报够 3 秒。几台同时这么说维持原判。
3. 确知的归属一直算数，直到 X 自己读出切走了或另一台稳定读出在显示它。读不出 ≠ 切走；X 掉线也不算。
4. 用户改「给谁用」、只剩一份没标走：就算在显示那份，直到读数变了。
5. 其他各份都读出不在显示自己、只剩一份：推断在显示它（只用来留着 / 接回 / 启用本机那份）。
6. 本机：自己读出在显示本机的屏绝不摘；确知 / 推断在显示本机就用；确知在显示别人就自动摘（不切输入）；不知道就照用户的标记。

场景测试按真实摆法写在 `shared.rs` 末尾。新发现的显示器问题先在那里加一条场景测试，再改规则。

## 诊断

- `ultralinking status` → `monitors.shared`：每块共享屏归谁、为什么（`readsHere` / `keep` / `userSet` / `othersAway` / `unknown`），本机每块屏的决定和原因。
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
