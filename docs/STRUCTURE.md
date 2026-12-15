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
