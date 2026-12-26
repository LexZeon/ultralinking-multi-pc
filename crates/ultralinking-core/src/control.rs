//! 本机控制接口：让命令行和 AI agent 操作正在运行的程序。
//!
//! 只监听 127.0.0.1，端口和随机令牌写在配置目录的 control.json 里（只有本机用户能读）。
//! 协议：一行 JSON 请求 `{"token","cmd","args"}`，一行 JSON 回复 `{"ok",...}`。
//! 配对仍要对方电脑本机同意：对方屏幕上显示配对码，或对方本机用 `pair preset` 事先放好码。

use crate::agent::Level;
use crate::engine::{AgentCmd, AgentOp, Handle};
use crate::geometry::Side;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

pub const FILE: &str = "control.json";

/// 另一份放在用户目录下（不在 AppData 里）。Windows 上从应用商店版的 AI 助手里运行命令行时，
/// AppData 会被换成那个应用自己的私有副本，命令行读不到真正的 control.json；用户目录不会被换。
pub fn home_file() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    Some(std::path::PathBuf::from(home).join(".ultralinking").join(FILE))
}

/// home：同时写一份到用户目录（只有正式运行的程序这样做，测试和示例节点不写）
pub async fn serve(h: Handle, dir: &Path, home: bool) -> Result<(), String> {
    let l = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| e.to_string())?;
    let port = l.local_addr().map_err(|e| e.to_string())?.port();
    let mut b = [0u8; 16];
    getrandom::getrandom(&mut b).map_err(|e| e.to_string())?;
    let token = crate::store::hex(&b);
    let info = json!({ "port": port, "token": token, "pid": std::process::id() }).to_string();
    write_private(&dir.join(FILE), &info)?;
    if home {
        if let Some(h) = home_file() {
            if let Some(p) = h.parent() {
                let _ = std::fs::create_dir_all(p);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700));
                }
            }
            let _ = write_private(&h, &info);
        }
    }
    let dir = dir.to_path_buf();
    tokio::spawn(async move {
        loop {
            let (s, peer) = match l.accept().await {
                Ok(v) => v,
                Err(e) => {
                    // 偶尔一次出错不能停，不然命令行和助手要等软件重启才连得上
                    log::warn!("本机控制接口接受连接出错：{e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            };
            if !peer.ip().is_loopback() {
                continue;
            }
            let (h, token, dir) = (h.clone(), token.clone(), dir.clone());
            tokio::spawn(async move {
                let (r, mut w) = s.into_split();
                let mut line = String::new();
                let mut r = tokio::io::BufReader::new(r);
                if tokio::time::timeout(Duration::from_secs(5), r.read_line(&mut line)).await.is_err() {
                    return;
                }
                let reply = match serde_json::from_str::<Value>(&line) {
                    Ok(req) if req.get("token").and_then(Value::as_str) == Some(token.as_str()) => {
                        let cmd = req.get("cmd").and_then(Value::as_str).unwrap_or("");
                        let args = req.get("args").cloned().unwrap_or(Value::Null);
                        if cmd == "probe" {
                            let id = args.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                            let ms = args.get("seconds").and_then(Value::as_f64).unwrap_or(10.0).clamp(1.0, 60.0) * 1000.0;
                            match tokio::time::timeout(Duration::from_millis(ms as u64 + 5000), h.probe(&id, ms as u64, args.get("watch").and_then(Value::as_bool).unwrap_or(false))).await {
                                Ok(Ok(v)) => v,
                                _ => json!({ "ok": false, "error": "timeout" }),
                            }
                        } else if cmd == "releaseButtons" {
                            // 系统里卡着的鼠标键补一个松开（status.stuckButtons 列着哪些可能卡住了）
                            match tokio::time::timeout(Duration::from_secs(3), h.release_stuck_buttons()).await {
                                Ok(v) => json!({ "ok": true, "released": v }),
                                _ => json!({ "ok": false, "error": "timeout" }),
                            }
                        } else if cmd == "send" {
                            // 把文件放到那台电脑某块屏的 (nx, ny) 处（和总览里拖过去一样）
                            let paths: Vec<std::path::PathBuf> = args.get("paths").and_then(Value::as_array).map(|v| v.iter().filter_map(Value::as_str).map(std::path::PathBuf::from).collect()).unwrap_or_default();
                            let g = |k: &str, d: f64| args.get(k).and_then(Value::as_f64).unwrap_or(d) as f32;
                            let st = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                            match tokio::time::timeout(Duration::from_secs(5), h.drop_files(&st("id"), &st("screen"), g("nx", 0.5), g("ny", 0.5), paths)).await {
                                Ok(Ok(v)) => v,
                                _ => json!({ "ok": false, "error": "timeout" }),
                            }
                        } else if cmd == "clipboard" {
                            // 本机剪贴板上有什么；带 put 时先写入（测试：text / html / rtf 文字，png / files 是本机路径）
                            let put = args.get("put").filter(|p| p.is_object()).map(|p| {
                                let st = |k: &str| p.get(k).and_then(Value::as_str).map(str::to_string);
                                let rd = |k: &str| st(k).and_then(|f| std::fs::read_to_string(f).ok());
                                crate::clipboard::Content {
                                    text: st("text"),
                                    html: rd("html"),
                                    rtf: rd("rtf"),
                                    png: st("png").and_then(|f| std::fs::read(f).ok()),
                                    files: p.get("files").and_then(Value::as_array).map(|v| v.iter().filter_map(Value::as_str).map(std::path::PathBuf::from).collect()).unwrap_or_default(),
                                }
                            });
                            match tokio::time::timeout(Duration::from_secs(10), h.clipboard_info(put)).await {
                                Ok(Ok(v)) => v,
                                _ => json!({ "ok": false, "error": "timeout" }),
                            }
                        } else if cmd == "shot" {
                            // 截那台电脑的一块屏放进本机剪贴板（和总览大图上的按钮一样；助手要有「看」的授权）
                            let st = |k: &str| args.get(k).and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_string);
                            let save = st("out").map(std::path::PathBuf::from);
                            match tokio::time::timeout(Duration::from_secs(40), h.shot_to_clipboard(&st("id").unwrap_or_default(), st("screen"), save, true)).await {
                                Ok(Ok(v)) => v,
                                _ => json!({ "ok": false, "error": "timeout" }),
                            }
                        } else if cmd == "logs" {
                            // 本机和每台连着的电脑最近的日志，存到 out（默认配置目录/logs/<时间>）
                            let minutes = args.get("minutes").and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
                            let since = if minutes > 0.0 { crate::store::now_ms().saturating_sub((minutes * 60_000.0) as u64) } else { 0 };
                            let out = args.get("out").and_then(Value::as_str).filter(|v| !v.is_empty()).map(std::path::PathBuf::from)
                                .unwrap_or_else(|| dir.join("logs").join(crate::store::now_ms().to_string()));
                            match tokio::time::timeout(Duration::from_secs(25), h.logs(since, out)).await {
                                Ok(Ok(v)) => v,
                                _ => json!({ "ok": false, "error": "timeout" }),
                            }
                        } else if cmd == "transfers" {
                            match tokio::time::timeout(Duration::from_secs(3), h.transfers()).await {
                                Ok(Ok(v)) => v,
                                _ => json!({ "ok": false, "error": "timeout" }),
                            }
                        } else if cmd.starts_with("agent") {
                            agent_cmd(&h, cmd, &args).await
                        } else {
                            handle(&h, &dir, cmd, args)
                        }
                    }
                    Ok(_) => json!({ "ok": false, "error": "badToken" }),
                    Err(e) => json!({ "ok": false, "error": e.to_string() }),
                };
                let _ = w.write_all(format!("{reply}\n").as_bytes()).await;
            });
        }
    });
    Ok(())
}

fn write_private(path: &Path, s: &str) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, s).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

fn side(s: &str) -> Option<Side> {
    Some(match s {
        "left" => Side::Left,
        "right" => Side::Right,
        "top" => Side::Top,
        "bottom" => Side::Bottom,
        _ => return None,
    })
}

fn handle(h: &Handle, dir: &Path, cmd: &str, a: Value) -> Value {
    let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let ok = json!({ "ok": true });
    match cmd {
        "status" => {
            let (x, y) = h.cursor();
            json!({ "ok": true, "status": h.status(), "cursor": [x, y], "edges": h.edges() })
        }
        "devices" => json!({ "ok": true, "devices": h.devices() }),
        // 本机版本和自更新状态；want=latest / preview / 标签：去找新版，下好马上装（本软件会重启）
        "update" => {
            let want = s("want");
            if want.is_empty() || want == "status" {
                json!({ "ok": true, "update": h.update_status() })
            } else {
                match h.update(crate::update::Want::from_arg(&want)) {
                    Ok(()) | Err("busy") => json!({ "ok": true, "update": h.update_status() }),
                    Err(e) => json!({ "ok": false, "error": e, "update": h.update_status() }),
                }
            }
        }
        // 本机正在发出的每一路画面：帧率、截屏/编码耗时、对方确认用时
        "stats" => json!({ "ok": true, "streams": crate::screen::stats() }),
        "found" => json!({ "ok": true, "found": h.found() }),
        "layout" => json!({ "ok": true, "layout": h.layout() }),
        "setLayout" => match a.get("layout") {
            Some(l) if l.get("devices").is_some_and(|d| d.is_array()) => {
                h.set_layout(l.clone());
                ok
            }
            _ => json!({ "ok": false, "error": "layout.devices" }),
        },
        // 设置：ring（被看/被操控时亮蓝框，默认关）只存本机；lang（界面语言）所有电脑共用
        "setPref" => match (s("key").as_str(), a.get("value")) {
            ("gameEdge", Some(Value::Bool(on))) => {
                h.set_game_edge(*on);
                ok
            }
            ("ring", Some(v @ Value::Bool(_))) => {
                h.local_pref("ring", v.clone());
                ok
            }
            // 热键、过屏边、四角、找光标（所有电脑共用，见 switch.rs）
            ("switchKeys" | "edgeMode", Some(v @ Value::String(_))) | ("edgeDelay", Some(v @ Value::Number(_))) | ("edgeCorners" | "findCursor", Some(v @ Value::Bool(_))) | ("switchNums", Some(v @ Value::Object(_))) => {
                h.set_pref(&s("key"), v.clone());
                ok
            }
            // 有人在用别的电脑时这台保持唤醒（默认开）、一起锁屏（默认关）：所有电脑共用
            (k @ ("keepAwake" | "lockTogether"), Some(v @ Value::Bool(_))) => {
                h.set_pref(k, v.clone());
                ok
            }
            // 显示器操控：write 读写（默认，谁后操作归谁）/ read 只读（只看只显示，什么都不动）。所有电脑共用
            ("monitorControl", Some(v @ Value::String(m))) if m == "read" || m == "write" => {
                log::info!("命令行 / 助手要求显示器操控改成 {m}");
                h.set_pref("monitorControl", v.clone());
                ok
            }
            ("lang", Some(v @ Value::String(_))) => {
                h.set_pref("lang", v.clone());
                ok
            }
            _ => json!({ "ok": false, "error": "pref" }),
        },
        // 「刷新显示器」：各台按现在的归属把自己的共享屏切过来、降分辨率再拉回（只读时不做）
        "refreshMonitors" => {
            if h.prefs().get("monitorControl").and_then(Value::as_str) == Some("read") {
                return json!({ "ok": false, "error": "readOnly" });
            }
            h.refresh_monitors();
            ok
        }
        // 显示器遮罩：display 不给 = 那台的所有屏
        "mask" => {
            let on = a.get("on").and_then(Value::as_bool).unwrap_or(true);
            let id = s("id");
            let Some(d) = h.devices().into_iter().find(|d| d.id == id || (id == "me" && d.local)) else { return json!({ "ok": false, "error": "notFound" }) };
            let one = s("display");
            let ids: Vec<String> = d.displays.iter().map(|x| x.id.clone()).filter(|x| one.is_empty() || *x == one).collect();
            if ids.is_empty() {
                return json!({ "ok": false, "error": "noDisplay" });
            }
            log::info!("命令行要求{} {} 的遮罩：{}", if on { "打开" } else { "关掉" }, d.name, ids.join("、"));
            ids.iter().for_each(|x| h.mask(&d.id, x, on));
            ok
        }
        "unmask" => {
            h.unmask_all();
            ok
        }
        "btRace" => {
            h.set_bt_race(a.get("on").and_then(Value::as_bool).unwrap_or(true));
            ok
        }
        "collab" => {
            let on = a.get("on").and_then(Value::as_bool).unwrap_or(true);
            log::info!("命令行 / 助手要求协同模式{}", if on { "打开" } else { "关闭" });
            h.set_collab(on);
            ok
        }
        "pair" => {
            let (id, code) = (s("id"), s("code"));
            if let Ok(addr) = s("addr").parse::<SocketAddr>() {
                h.add_peer_address(&id, &s("name"), &s("os"), addr);
            }
            h.pair(&id);
            if !code.is_empty() {
                // 发起方在对方回应前就把码记下，收到对方的消息后自动继续
                h.pair_code(&code);
            }
            ok
        }
        // 由正在运行的程序自己写预留码：命令行可能跑在别的应用的容器里（Windows 应用商店版的 AI 助手），
        // 它写的文件程序看不到
        "pairPreset" => {
            let minutes = a.get("minutes").and_then(Value::as_u64).unwrap_or(10);
            match preset_pair_code(dir, &s("code"), minutes) {
                Ok(()) => json!({ "ok": true, "minutes": minutes }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "pairCode" => {
            h.pair_code(&s("code"));
            ok
        }
        "pairCancel" => {
            h.pair_cancel();
            ok
        }
        "forget" => {
            h.forget(&s("id"));
            ok
        }
        "take" => {
            h.take_control(&s("id"));
            ok
        }
        "perms" => json!({ "ok": true, "devices": h.devices().into_iter().map(|d| json!({ "id": d.id, "name": d.name, "online": d.online, "perms": d.perms })).collect::<Vec<_>>() }),
        "permRequest" => {
            h.request_perm(&s("id"), &s("kind"));
            ok
        }
        "cancelTransfer" => {
            h.cancel_transfer(a.get("id").and_then(Value::as_u64).unwrap_or(0));
            ok
        }
        "release" => {
            h.release();
            ok
        }
        "lock" => {
            h.set_lock(a.get("on").and_then(Value::as_bool));
            ok
        }
        "testPush" => match side(&s("side")) {
            Some(sd) => {
                h.test_push(sd);
                ok
            }
            None => json!({ "ok": false, "error": "side: left|right|top|bottom" }),
        },
        "testMove" => {
            let f = |k: &str| a.get(k).and_then(Value::as_f64).unwrap_or(0.0);
            h.test_move(f("dx"), f("dy"));
            ok
        }
        _ => json!({ "ok": false, "error": "unknownCommand" }),
    }
}

/// 客户端：给正在运行的程序发一条命令。程序没在运行时返回 Err("notRunning")
pub fn request(dir: &Path, cmd: &str, args: Value) -> Result<Value, String> {
    // 先试配置目录，再试用户目录；哪个连得上用哪个（容器里的旧 control.json 端口已经失效）
    let mut cands = vec![dir.join(FILE)];
    if let Some(h) = home_file() {
        cands.push(h);
    }
    let mut last = "notRunning".to_string();
    for f in cands {
        match request_via(&f, cmd, args.clone()) {
            Ok(v) if v.get("error").and_then(Value::as_str) == Some("badToken") => last = "badToken".into(),
            Ok(v) => return Ok(v),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn request_via(file: &Path, cmd: &str, args: Value) -> Result<Value, String> {
    let info: Value = std::fs::read_to_string(file)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .ok_or("notRunning")?;
    let port = info.get("port").and_then(Value::as_u64).ok_or("notRunning")? as u16;
    let token = info.get("token").and_then(Value::as_str).ok_or("notRunning")?;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut s = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(|_| "notRunning".to_string())?;
    // 截屏要等对方出图，最多 8 秒；其余命令很快
    s.set_read_timeout(Some(Duration::from_secs(if cmd == "probe" { 70 } else if cmd == "shot" { 45 } else if cmd == "logs" || cmd.starts_with("agent") { 30 } else { 5 }))).ok();
    let req = json!({ "token": token, "cmd": cmd, "args": args });
    s.write_all(format!("{req}\n").as_bytes()).map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).map_err(|e| e.to_string())?;
    serde_json::from_str(&line).map_err(|e| e.to_string())
}

/// 本机放一个一次性配对码（默认 10 分钟内有效），下一次别的电脑来配对时用它
pub fn preset_pair_code(dir: &Path, code: &str, minutes: u64) -> Result<(), String> {
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
        return Err("配对码要 6 位数字".into());
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let until = crate::store::now_ms() + minutes.clamp(1, 60) * 60_000;
    write_private(&dir.join("pair-preset.json"), &json!({ "code": code, "untilMs": until }).to_string())
}

// —— AI 助手：经由本机看、操作任意一台连上的电脑（见 crate::agent） ——

async fn ask(h: &Handle, c: AgentCmd) -> Value {
    match tokio::time::timeout(Duration::from_secs(12), h.agent(c)).await {
        Ok(Ok(v)) => v,
        _ => json!({ "ok": false, "error": "timeout" }),
    }
}

fn num(a: &Value, k: &str) -> Option<f64> {
    a.get(k).and_then(Value::as_f64)
}

fn point(a: &Value, kx: &str, ky: &str) -> Option<(f64, f64)> {
    Some((num(a, kx)?, num(a, ky)?))
}

fn button(a: &Value) -> u8 {
    match a.get("button").and_then(Value::as_str).unwrap_or("left") {
        "right" => 1,
        "middle" => 2,
        "back" => 3,
        "forward" => 4,
        _ => 0,
    }
}

async fn pause(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// 动作 → 一串底层操作（中间留一点时间，程序才认得出是点击、双击、拖动）
async fn agent_cmd(h: &Handle, cmd: &str, a: &Value) -> Value {
    let s = |k: &str| a.get(k).and_then(Value::as_str).map(str::to_string);
    let id = s("id").unwrap_or_default();
    match cmd {
        "agentAccess" => ask(h, AgentCmd::Access).await,
        // 授权只能由人在面板里点：这个接口本机任何程序都能连，助手也能，所以这里只能「请求」，不能「给」
        "agentRequest" => {
            let level = s("level").as_deref().and_then(Level::parse).unwrap_or(Level::Control);
            let dev = Some(id).filter(|d| !d.is_empty() && d != "all");
            ask(h, AgentCmd::RequestAccess { dev, level, why: s("why").unwrap_or_default() }).await
        }
        "agentLog" => ask(h, AgentCmd::Log { n: num(a, "n").unwrap_or(50.0) as usize }).await,
        "agentEnd" => ask(h, AgentCmd::End).await,
        "agentShot" => {
            let zoom = a.get("zoom").and_then(|z| serde_json::from_value::<[f64; 4]>(z.clone()).ok());
            match tokio::time::timeout(Duration::from_secs(12), h.agent(AgentCmd::Shot { dev: id, display: s("display"), zoom })).await {
                Ok(Ok(v)) => v,
                _ => json!({ "ok": false, "error": "timeout" }),
            }
        }
        "agentClipboard" => match s("text") {
            Some(text) => ask(h, AgentCmd::ClipSet { dev: id, text }).await,
            None => ask(h, AgentCmd::ClipGet { dev: id }).await,
        },
        "agentAct" => agent_act(h, id, s("display"), a).await,
        _ => json!({ "ok": false, "error": "unknownCommand" }),
    }
}

async fn agent_act(h: &Handle, id: String, display: Option<String>, a: &Value) -> Value {
    let action = a.get("action").and_then(Value::as_str).unwrap_or("").to_string();
    let at = point(a, "x", "y");
    let needs_point = matches!(action.as_str(), "move" | "click" | "double_click" | "triple_click" | "right_click" | "middle_click" | "drag");
    if needs_point && at.is_none() {
        return json!({ "ok": false, "error": "x and y are required (pixels in that screen's screenshot)" });
    }
    let mut detail = json!({});
    match action.as_str() {
        "type" | "paste" => detail = json!({ "chars": a.get("text").and_then(Value::as_str).map(|t| t.chars().count()).unwrap_or(0) }),
        "move_by" => detail = json!({ "dx": num(a, "dx"), "dy": num(a, "dy") }),
        "key" => detail = json!({ "keys": a.get("keys") }),
        _ => {
            if let Some((x, y)) = at {
                detail = json!({ "x": x, "y": y });
            }
        }
    }
    let begin = ask(h, AgentCmd::Begin { dev: id.clone(), display, what: action.clone(), detail, need: Level::Control, at }).await;
    if begin["ok"] != true {
        return begin;
    }
    let dev = begin["id"].as_str().unwrap_or_default().to_string();
    let target_mac = begin["os"] == "macos";
    let disp = begin["display"].as_str().unwrap_or_default().to_string();
    // 开头那一下接管可能刚把光标放过去：给对方一点时间
    let op = |o: AgentOp| AgentCmd::Op { dev: dev.clone(), op: o };
    macro_rules! run {
        ($o:expr) => {{
            let r = ask(h, op($o)).await;
            if r["ok"] != true {
                return r;
            }
        }};
    }
    let pt = |x: f64, y: f64| AgentOp::Point { display: disp.clone(), x, y };
    match action.as_str() {
        "move" => {
            let (x, y) = at.unwrap();
            run!(pt(x, y));
        }
        "click" | "double_click" | "triple_click" | "right_click" | "middle_click" => {
            let (x, y) = at.unwrap();
            let b = match action.as_str() {
                "right_click" => 1,
                "middle_click" => 2,
                _ => button(a),
            };
            let n = match action.as_str() {
                "double_click" => 2,
                "triple_click" => 3,
                _ => num(a, "count").unwrap_or(1.0).clamp(1.0, 3.0) as u32,
            };
            run!(pt(x, y));
            pause(40).await;
            for i in 0..n {
                if i > 0 {
                    pause(60).await;
                }
                run!(AgentOp::Button { b, down: true });
                pause(30).await;
                run!(AgentOp::Button { b, down: false });
            }
        }
        "mouse_down" | "mouse_up" => {
            if let Some((x, y)) = at {
                run!(pt(x, y));
                pause(30).await;
            }
            run!(AgentOp::Button { b: button(a), down: action == "mouse_down" });
        }
        "drag" => {
            let (x, y) = at.unwrap();
            let Some((x2, y2)) = point(a, "to_x", "to_y") else {
                return json!({ "ok": false, "error": "drag needs to_x and to_y" });
            };
            let b = button(a);
            run!(pt(x, y));
            pause(50).await;
            run!(AgentOp::Button { b, down: true });
            pause(80).await;
            // 分几步走过去，程序才认得出是拖动
            let steps = 12;
            for i in 1..=steps {
                let t = i as f64 / steps as f64;
                run!(pt(x + (x2 - x) * t, y + (y2 - y) * t));
                pause(16).await;
            }
            pause(80).await;
            run!(AgentOp::Button { b, down: false });
        }
        "scroll" => {
            if let Some((x, y)) = at {
                run!(pt(x, y));
                pause(30).await;
            }
            let amount = num(a, "amount").unwrap_or(3.0).clamp(1.0, 50.0) as i32;
            let (dx, dy) = match a.get("direction").and_then(Value::as_str).unwrap_or("down") {
                "up" => (0, amount),
                "left" => (-amount, 0),
                "right" => (amount, 0),
                _ => (0, -amount),
            };
            // 一格一格滚，和真滚轮一样
            for _ in 0..dx.abs().max(dy.abs()) {
                run!(AgentOp::Wheel { dx: dx.signum() * 120, dy: dy.signum() * 120 });
                pause(15).await;
            }
        }
        "key" => {
            let keys = a.get("keys").and_then(Value::as_str).unwrap_or("");
            let combo = match crate::agent::parse_combo(keys, target_mac) {
                Ok(c) => c,
                Err(e) => return json!({ "ok": false, "error": "badKey", "hint": e }),
            };
            let repeat = num(a, "repeat").unwrap_or(1.0).clamp(1.0, 50.0) as u32;
            for _ in 0..repeat {
                for &k in &combo {
                    run!(AgentOp::Key { hid: k, down: true });
                    pause(12).await;
                }
                for &k in combo.iter().rev() {
                    run!(AgentOp::Key { hid: k, down: false });
                    pause(12).await;
                }
                pause(30).await;
            }
        }
        "type" => {
            // 真按键：一个字符一次按下、抬起，和接在那台电脑上的键盘一样
            let text = a.get("text").and_then(Value::as_str).unwrap_or("").to_string();
            if text.is_empty() {
                return json!({ "ok": false, "error": "text is empty" });
            }
            if let Some(c) = text.chars().find(|c| *c != '\r' && crate::agent::char_hid(*c).is_none()) {
                return json!({ "ok": false, "error": "notOnKeyboard", "hint": format!("{c:?} is not a key on the keyboard; type_text presses real keys only. Use paste_text for Chinese, emoji and other characters") });
            }
            // 中文/日文输入法开着时字母会变成拼音：先临时切到英文，打完切回
            run!(AgentOp::Ascii(true));
            // 对方要读回确认、必要时按 Shift 再确认，最多两三百毫秒
            pause(350).await;
            let chars: Vec<char> = text.chars().collect();
            let mut res = json!({ "ok": true });
            // 一个字一个字地按，中间停一下：和人打字一样，输入法和游戏都来得及处理
            for c in chars {
                res = ask(h, op(AgentOp::Text(c.to_string()))).await;
                if res["ok"] != true {
                    break;
                }
                pause(15).await;
            }
            // 等对方把键都送进程序再切回输入法，不然最后几个键会被当成拼音
            pause(200).await;
            let _ = ask(h, op(AgentOp::Ascii(false))).await;
            if res["ok"] != true {
                return res;
            }
        }
        "paste" => {
            let text = a.get("text").and_then(Value::as_str).unwrap_or("").to_string();
            if text.is_empty() {
                return json!({ "ok": false, "error": "text is empty" });
            }
            run!(AgentOp::Paste(text));
            // 粘贴在对方那边异步完成：等它按完粘贴键再回，助手接着截屏才看得到字
            pause(250).await;
        }
        "move_by" => {
            // 相对移动，和真鼠标一样（游戏里转视角）；分几步走，每步不超过 40 点
            let (dx, dy) = (num(a, "dx").unwrap_or(0.0), num(a, "dy").unwrap_or(0.0));
            let steps = ((dx.abs().max(dy.abs()) / 40.0).ceil() as u32).clamp(1, 200);
            for _ in 0..steps {
                run!(AgentOp::Motion { dx: (dx / steps as f64) as f32, dy: (dy / steps as f64) as f32 });
                pause(8).await;
            }
        }
        _ => {
            return json!({ "ok": false, "error": "unknownAction", "hint": "move, move_by, click, double_click, triple_click, right_click, middle_click, mouse_down, mouse_up, drag, scroll, key, type, paste" });
        }
    }
    json!({ "ok": true, "id": dev, "display": disp, "space": begin["space"] })
}
