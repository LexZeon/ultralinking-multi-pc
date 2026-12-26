//! 命令行：让人或 AI agent 不打开界面也能查看和调整。输出都是 JSON，方便程序读。
//!
//!   ultralinking devices                 列出本机和配对过的电脑（在线状态要看正在运行的程序）
//!   ultralinking layout                  打印当前布局
//!   ultralinking layout set <file|->     用 JSON 文件（或标准输入）替换布局，面板下次打开时生效
//!   ultralinking layout path             布局文件的位置
//!
//! 下面这些要和正在运行的程序通信（本机 127.0.0.1 + 令牌，见 core 的 control 模块）：
//!   ultralinking status                  本机 id、协同开关、权限、键鼠在哪、光标位置
//!   ultralinking found                   附近还没配对的电脑
//!   ultralinking stats                   正在发出的画面：帧率、截屏/编码耗时、对方确认用时
//!   ultralinking pair <id> <code> [--addr IP:PORT]   和附近的电脑配对（码显示在对方屏幕上）
//!   ultralinking pair <id> [--addr IP:PORT] 然后 pair code <code>   两步配对（码在对方屏幕上）
//!   ultralinking pair preset <code> [分钟] 本机先放好一次性配对码，下一次有电脑来配对时用它
//!   ultralinking collab on|off           开关协同模式
//!   ultralinking border on|off           被看、被操控时亮蓝框（默认关，所有电脑一起）
//!   ultralinking keep-awake on|off       在别的电脑上用着时这台不黑屏、不睡、不闲置锁屏（默认开，所有电脑一起）
//!   ultralinking monitors read|write     显示器操控：只读（只看不动）/ 读写（谁最后操作归谁，默认），所有电脑一起
//!   ultralinking lock-together on|off    锁一台，其他几台跟着锁（默认关，所有电脑一起）
//!   ultralinking take <id>               键鼠直接交给某台电脑（地图总览里的「操控」）
//!   ultralinking perms                   每台电脑缺哪些系统权限（辅助功能、屏幕录制、防火墙）
//!   ultralinking perm request <id> <kind> 让那台电脑弹出这一项的授权（那台前的人点允许）
//!   ultralinking release                 键鼠回到本机（和 Ctrl+Alt+Esc 一样）
//!   ultralinking lock [on|off]           光标锁在它此刻所在的电脑上（推到屏边不走）/ 放开；不带参数就切换
//!   ultralinking buttons release         系统里卡着（一直按着）的鼠标键补一个松开；协同关着也行
//!   ultralinking shot <id|名字> [屏] [--out 文件.png]   截那台（或本机）的一块屏，全分辨率放进本机剪贴板（要有「看」的授权）
//!   ultralinking clipboard               本机剪贴板上现在有什么（种类、大小、图片宽高、文件）
//!   ultralinking clipboard put [--text T] [--html 文件] [--rtf 文件] [--png 文件] [--files 路径…]   测试：像在本机复制了这些
//!   ultralinking forget <id>             忘掉一台电脑
//!   ultralinking test push <side>        测试：假装光标从本机某条边推出去
//!   ultralinking test move <dx> <dy>     测试：键鼠在别的电脑上时假装鼠标移动
//!
//!
//! AI 助手经由本机看、操作任意一台连上的电脑（授权由人在面板里给，或亲手运行 agent allow）：
//!   ultralinking agent access                         每台电脑现在给助手的授权（off / view / control）
//!   ultralinking agent request [id|名字] [view|control]   请人给授权：面板打开到「助手能做什么」（授权只能在面板里点）
//!   ultralinking agent log [条数]                      最近的截屏和操作记录
//!   ultralinking agent shot <id|名字> [屏] [--out 文件.jpg]   截一张图（默认打印 JSON，里面是 Base64）
//!   ultralinking agent click|double|right|move <id|名字> <x> <y>   点按 / 移动指针（截图像素）
//!   ultralinking agent drag <id|名字> <x> <y> <x2> <y2>
//!   ultralinking agent scroll <id|名字> up|down|left|right [格数]
//!   ultralinking agent key <id|名字> <组合键>           比如 ctrl+c、primary+s、enter
//!   ultralinking agent type <id|名字> <文字>
//!   ultralinking agent paste <id|名字> <文字>      （剪贴板粘贴：中文、表情）
//!   ultralinking agent nudge <id|名字> <dx> <dy>  （鼠标相对移动，游戏里转视角）
//!   ultralinking agent do <id|名字> <动作 JSON>         比如 '{"action":"click","x":700,"y":400}'（PowerShell 5 会吃掉引号，用上面的写法更省事）
//!   ultralinking agent clip <id|名字> [文字]            读（不给文字）/ 写那台的剪贴板
//!   ultralinking agent end                             把那台的键鼠马上还回去
//!
//!   ultralinking version                 版本和发布编号（比如 v0.1.0-build.68）
//!   ultralinking mcp                     MCP 服务（stdio）：给 Claude、Cursor 等 AI 助手用，能力同上
//!   ultralinking mcp install [auto|all|<助手>]   把上面这个服务写进 AI 助手的配置（mcp clients 看有哪些、接没接；mcp prompt 打印给任何助手的提示词）

use std::{fs, io::Read, path::PathBuf};

const IDENTIFIER: &str = "dev.ultralinking.multipc";

/// 发布流程编的版本（v0.1.0-build.68）；自己编译的是 dev
pub fn build_tag() -> &'static str {
    option_env!("REL_TAG").unwrap_or("dev")
}

pub(crate) fn config_dir() -> Option<PathBuf> {
    layout_path().and_then(|p| p.parent().map(PathBuf::from))
}

fn layout_path() -> Option<PathBuf> {
    // 和 Tauri 的 app_config_dir 一致：Mac ~/Library/Application Support/<id>，Windows %APPDATA%\<id>
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"));
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    base.map(|b| b.join(IDENTIFIER).join("layout.json"))
}

fn usage() -> i32 {
    eprintln!("usage: ultralinking devices | layout [path | set <file|->] | status | found | stats | pair <id> <code> [--addr IP:PORT] | pair preset <code> [minutes] | collab on|off | take <id> | release | buttons release | lock [on|off] | pref <key> <value> | forget <id> | test push <side> | test move <dx> <dy> | firewall [status|setup] | update [status|latest|preview|build.N] | version | mcp [install|uninstall [auto|all|<client>] | clients]");
    2
}

/// 发给正在运行的程序，打印回复
/// 相对路径按当前目录补全（程序的工作目录不一样）
fn abs(p: &str) -> String {
    let pb = PathBuf::from(p);
    let full = if pb.is_absolute() { pb } else { std::env::current_dir().map(|d| d.join(&pb)).unwrap_or(pb) };
    full.to_string_lossy().to_string()
}

fn live(cmd: &str, args: serde_json::Value) -> i32 {
    let Some(dir) = config_dir() else { return 1 };
    match ultralinking_core::control::request(&dir, cmd, args) {
        Ok(v) => {
            println!("{}", serde_json::to_string_pretty(&v).unwrap());
            if v.get("ok").and_then(|o| o.as_bool()) == Some(true) { 0 } else { 1 }
        }
        Err(e) => {
            println!("{}", serde_json::json!({ "ok": false, "error": e }));
            if e == "notRunning" {
                eprintln!("UltraLinking Multi PC 没在运行，先打开它");
            }
            1
        }
    }
}

/// 配对：发起后等结果（最多 30 秒），成功时打印对方的设备信息
fn pair(id: &str, code: &str, addr: Option<&str>) -> i32 {
    use serde_json::json;
    let Some(dir) = config_dir() else { return 1 };
    let mut args = json!({ "id": id, "code": code });
    if let Some(a) = addr {
        args["addr"] = a.into();
    }
    if let Err(e) = ultralinking_core::control::request(&dir, "pair", args) {
        println!("{}", json!({ "ok": false, "error": e }));
        return 1;
    }
    let t = std::time::Instant::now();
    while t.elapsed() < std::time::Duration::from_secs(30) {
        std::thread::sleep(std::time::Duration::from_millis(250));
        let Ok(v) = ultralinking_core::control::request(&dir, "devices", json!({})) else { continue };
        if let Some(d) = v["devices"].as_array().and_then(|a| a.iter().find(|d| d["id"] == id)) {
            println!("{}", json!({ "ok": true, "device": d }));
            return 0;
        }
        let st = ultralinking_core::control::request(&dir, "status", json!({})).unwrap_or_default();
        if st["status"]["pairing"].is_null() && t.elapsed() > std::time::Duration::from_secs(3) {
            println!("{}", json!({ "ok": false, "error": "pairFailed" }));
            return 1;
        }
    }
    println!("{}", json!({ "ok": false, "error": "timeout" }));
    1
}

/// 截图：--out 时把图写成文件，只打印大小；否则打印整个 JSON
fn agent_shot(id: &str, rest: &[&str]) -> i32 {
    use serde_json::json;
    let Some(dir) = config_dir() else { return 1 };
    let mut out = None;
    let mut display = None;
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == "--out" && i + 1 < rest.len() {
            out = Some(rest[i + 1]);
            i += 2;
        } else {
            display = Some(rest[i]);
            i += 1;
        }
    }
    let mut args = json!({ "id": id });
    if let Some(d) = display {
        args["display"] = d.into();
    }
    match ultralinking_core::control::request(&dir, "agentShot", args) {
        Ok(mut v) if v["ok"] == true => {
            if let Some(path) = out {
                let bytes = crate::mcp::unbase64(v["data"].as_str().unwrap_or(""));
                if let Err(e) = fs::write(path, bytes) {
                    eprintln!("写不了 {path}：{e}");
                    return 1;
                }
                v["data"] = json!(path);
            }
            println!("{}", serde_json::to_string_pretty(&v).unwrap());
            0
        }
        Ok(v) => {
            println!("{}", serde_json::to_string_pretty(&v).unwrap());
            1
        }
        Err(e) => {
            println!("{}", json!({ "ok": false, "error": e }));
            1
        }
    }
}

pub fn main(args: &[String]) -> i32 {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["devices"] => {
            let Some(dir) = config_dir() else { return 1 };
            // 程序在运行就问它（带在线状态；也绕开容器里的旧数据），否则读文件
            if let Ok(v) = ultralinking_core::control::request(&dir, "devices", serde_json::json!({})) {
                println!("{}", serde_json::to_string_pretty(&v["devices"]).unwrap());
                return 0;
            }
            let store = ultralinking_core::store::Store::new(dir);
            let (_, public) = store.identity();
            let mut out = vec![serde_json::json!({
                "id": ultralinking_core::store::device_id(&public),
                "name": crate::computer_name(),
                "os": std::env::consts::OS.replace("macos", "macos"),
                "local": true,
                "displays": ultralinking_core::input::native().displays(),
            })];
            for p in store.peers() {
                out.push(serde_json::json!({ "id": p.id, "name": p.name, "os": p.os, "local": false, "displays": p.displays }));
            }
            println!("{}", serde_json::to_string_pretty(&out).unwrap());
            0
        }
        ["layout"] if config_dir().and_then(|d| ultralinking_core::control::request(&d, "layout", serde_json::json!({})).ok()).is_some() => {
            let v = ultralinking_core::control::request(&config_dir().unwrap(), "layout", serde_json::json!({})).unwrap();
            println!("{}", serde_json::to_string_pretty(&v["layout"]).unwrap());
            0
        }
        ["layout"] => match layout_path().map(fs::read_to_string) {
            Some(Ok(s)) => {
                println!("{}", s.trim_end());
                0
            }
            _ => {
                println!("null");
                0
            }
        },
        ["layout", "path"] => {
            println!("{}", layout_path().map(|p| p.display().to_string()).unwrap_or_default());
            0
        }
        ["layout", "set", src] => {
            let mut raw = String::new();
            let read = if *src == "-" {
                std::io::stdin().read_to_string(&mut raw).map(|_| ())
            } else {
                fs::read_to_string(src).map(|s| raw = s)
            };
            if let Err(e) = read {
                eprintln!("读取失败：{e}");
                return 1;
            }
            let mut v: serde_json::Value = match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("不是合法的 JSON：{e}");
                    return 1;
                }
            };
            if !v.get("devices").is_some_and(|r| r.is_array()) {
                eprintln!("布局需要 {{\"version\":2,\"devices\":[{{\"id\",\"x\",\"y\"}}]}}");
                return 1;
            }
            // 程序在运行：交给它，马上生效并同步给其他电脑
            if let Some(dir) = config_dir() {
                if let Ok(r) = ultralinking_core::control::request(&dir, "setLayout", serde_json::json!({ "layout": v.clone() })) {
                    println!("{r}");
                    return if r["ok"] == true { 0 } else { 1 };
                }
            }
            // 版本号用当前时间：运行中的程序下次启动或同步时以新的为准
            if let Some(o) = v.as_object_mut() {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
                o.insert("rev".into(), now.into());
            }
            let Some(path) = layout_path() else { return 1 };
            let _ = fs::create_dir_all(path.parent().unwrap());
            match fs::write(&path, serde_json::to_string_pretty(&v).unwrap()) {
                Ok(()) => {
                    println!("{}", serde_json::json!({ "ok": true, "path": path }));
                    0
                }
                Err(e) => {
                    eprintln!("写入失败：{e}");
                    1
                }
            }
        }
        ["firewall"] | ["firewall", "status"] => {
            println!("{}", serde_json::json!({ "firewall": crate::firewall::state() }));
            0
        }
        // 安装程序装完后调用：请求一次管理员确认
        ["firewall", "setup"] => {
            let ok = crate::firewall::setup();
            println!("{}", serde_json::json!({ "ok": ok, "firewall": crate::firewall::state() }));
            if ok { 0 } else { 1 }
        }
        // 由 setup 以管理员身份调用
        ["firewall", "apply"] => {
            if crate::firewall::apply() { 0 } else { 1 }
        }
        ["version"] | ["--version"] | ["-V"] => {
            println!("{}", serde_json::json!({ "version": env!("CARGO_PKG_VERSION"), "build": build_tag() }));
            0
        }
        ["mcp"] => crate::mcp::serve(),
        ["mcp", rest @ ..] => crate::mcp_setup::main(rest),
        ["status"] => live("status", serde_json::json!({})),
        ["perms"] => live("perms", serde_json::json!({})),
        ["perm", "request", id, kind] => live("permRequest", serde_json::json!({ "id": id, "kind": kind })),
        ["found"] => live("found", serde_json::json!({})),
        ["stats"] => live("stats", serde_json::json!({})),
        // 把文件放到那台电脑上（和总览里拖到它的画面上一样）：默认放在主屏正中，--at 0.2,0.8 指定位置，--screen 指定屏
        ["send", id, rest @ ..] if !rest.is_empty() => {
            let (mut paths, mut at, mut screen) = (Vec::new(), (0.5f64, 0.5f64), String::new());
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                match *a {
                    "--at" => {
                        if let Some((x, y)) = it.next().and_then(|v| v.split_once(',')) {
                            at = (x.trim().parse().unwrap_or(0.5), y.trim().parse().unwrap_or(0.5));
                        }
                    }
                    "--screen" => screen = it.next().map(|s| s.to_string()).unwrap_or_default(),
                    p => {
                        let pb = std::path::PathBuf::from(p);
                        let abs = if pb.is_absolute() { pb } else { std::env::current_dir().map(|d| d.join(&pb)).unwrap_or(pb) };
                        paths.push(abs.to_string_lossy().to_string());
                    }
                }
            }
            live("send", serde_json::json!({ "id": id, "paths": paths, "nx": at.0, "ny": at.1, "screen": screen }))
        }
        // 截那台电脑的一块屏放进本机剪贴板（总览大图上的「复制截图」）
        ["shot", id, rest @ ..] => {
            let (mut screen, mut out) = (String::new(), String::new());
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                match *a {
                    "--out" => out = it.next().map(|p| abs(p)).unwrap_or_default(),
                    s => screen = s.to_string(),
                }
            }
            live("shot", serde_json::json!({ "id": id, "screen": screen, "out": out }))
        }
        ["clipboard"] => live("clipboard", serde_json::json!({})),
        ["clipboard", "put", rest @ ..] => {
            let mut put = serde_json::json!({});
            let mut files = Vec::new();
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                match *a {
                    "--text" => put["text"] = it.next().copied().unwrap_or("").into(),
                    k @ ("--html" | "--rtf" | "--png") => put[&k[2..]] = it.next().map(|p| abs(p)).unwrap_or_default().into(),
                    "--files" => files.extend(it.by_ref().map(|p| abs(p))),
                    _ => {}
                }
            }
            put["files"] = files.into();
            live("clipboard", serde_json::json!({ "put": put }))
        }
        ["transfers"] => live("transfers", serde_json::json!({})),
        ["transfer", "cancel", id] => live("cancelTransfer", serde_json::json!({ "id": id.parse::<u64>().unwrap_or(0) })),
        ["probe", id, rest @ ..] => {
            let secs = rest.iter().find_map(|s| s.parse::<f64>().ok()).unwrap_or(10.0);
            let watch = rest.contains(&"--watch");
            live("probe", serde_json::json!({ "id": id, "seconds": secs, "watch": watch }))
        }
        ["logs", rest @ ..] => {
            // ultralinking logs [分钟] [--out 文件夹]：本机和每台连着的电脑最近的日志存到一处
            let minutes = rest.iter().find_map(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
            let out = rest.iter().position(|s| *s == "--out").and_then(|i| rest.get(i + 1)).map(|p| abs(p)).unwrap_or_default();
            live("logs", serde_json::json!({ "minutes": minutes, "out": out }))
        }
        // ultralinking update [status|latest|preview|build.N]：本机版本和更新状态 / 去装新版（装好自动重启；别的电脑会跟上）
        ["update"] | ["update", "status"] => live("update", serde_json::json!({ "want": "status" })),
        ["update", want] => live("update", serde_json::json!({ "want": want })),
        ["bt-race", on @ ("on" | "off")] => live("btRace", serde_json::json!({ "on": *on == "on" })),
        ["pair", "preset", code, rest @ ..] => {
            let Some(dir) = config_dir() else { return 1 };
            let minutes: u64 = rest.first().and_then(|m| m.parse().ok()).unwrap_or(10);
            if let Ok(r) = ultralinking_core::control::request(&dir, "pairPreset", serde_json::json!({ "code": code, "minutes": minutes })) {
                println!("{r}");
                return if r["ok"] == true { 0 } else { 1 };
            }
            match ultralinking_core::control::preset_pair_code(&dir, code, minutes) {
                Ok(()) => {
                    println!("{}", serde_json::json!({ "ok": true, "minutes": minutes }));
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }
        // 两步配对：先发起（对方屏幕上出现配对码），再输入对方念给你的码
        ["pair", "code", code] => live("pairCode", serde_json::json!({ "code": code })),
        ["pair", "cancel"] => live("pairCancel", serde_json::json!({})),
        ["pair", id] => live("pair", serde_json::json!({ "id": id })),
        ["pair", id, "--addr", addr] => live("pair", serde_json::json!({ "id": id, "addr": addr })),
        ["pair", id, code] => pair(id, code, None),
        ["pair", id, code, "--addr", addr] => pair(id, code, Some(addr)),
        // 被看、被操控时亮蓝框（默认关；所有电脑一起）
        ["border", on @ ("on" | "off")] => live("setPref", serde_json::json!({ "key": "ring", "value": *on == "on" })),
        ["keep-awake", on @ ("on" | "off")] => live("setPref", serde_json::json!({ "key": "keepAwake", "value": *on == "on" })),
        // 显示器遮罩：只有屏幕前的人看到黑，截图照常。<电脑 id | me> [屏 id]，不给屏 = 那台的所有屏
        ["mask", "off"] => live("unmask", serde_json::json!({})),
        ["mask", id] => live("mask", serde_json::json!({ "id": id })),
        ["mask", id, "off"] => live("mask", serde_json::json!({ "id": id, "on": false })),
        ["mask", id, display] => live("mask", serde_json::json!({ "id": id, "display": display })),
        ["mask", id, display, "off"] => live("mask", serde_json::json!({ "id": id, "display": display, "on": false })),
        ["monitors", "refresh"] => live("refreshMonitors", serde_json::json!({})),
        ["monitors", m @ ("read" | "write")] => live("setPref", serde_json::json!({ "key": "monitorControl", "value": *m })),
        ["lock-together", on @ ("on" | "off")] => live("setPref", serde_json::json!({ "key": "lockTogether", "value": *on == "on" })),
        ["game-edge", on @ ("on" | "off")] => live("setPref", serde_json::json!({ "key": "gameEdge", "value": *on == "on" })),
        // 共用偏好：switchKeys ctrlAlt|ctrlShift|altShift|off、edgeMode instant|dwell|double、edgeDelay 毫秒、edgeCorners / findCursor true|false、switchNums '{"id":1}'
        ["pref", key, value] => {
            let v = serde_json::from_str::<serde_json::Value>(value).unwrap_or_else(|_| serde_json::Value::String(value.to_string()));
            live("setPref", serde_json::json!({ "key": key, "value": v }))
        }
        ["collab", on @ ("on" | "off")] => live("collab", serde_json::json!({ "on": *on == "on" })),
        ["take", id] => live("take", serde_json::json!({ "id": id })),
        ["release"] => live("release", serde_json::json!({})),
        ["buttons", "release"] => live("releaseButtons", serde_json::json!({})),
        ["lock"] => live("lock", serde_json::json!({})),
        ["lock", on @ ("on" | "off")] => live("lock", serde_json::json!({ "on": *on == "on" })),
        ["agent"] | ["agent", "access"] => live("agentAccess", serde_json::json!({})),
        // 授权只能在面板里点（本机任何程序都能跑命令行，包括助手自己）：这里只把面板打开到那一栏
        ["agent", "request", rest @ ..] | ["agent", "allow", rest @ ..] => {
            let id = rest.first().copied().unwrap_or("all");
            let level = rest.get(1).copied().unwrap_or("control");
            live("agentRequest", serde_json::json!({ "id": id, "level": level }))
        }
        ["agent", verb @ ("click" | "double" | "right" | "move"), id, x, y] => {
            let (Ok(x), Ok(y)) = (x.parse::<f64>(), y.parse::<f64>()) else { return usage() };
            let action = match *verb {
                "double" => "double_click",
                "right" => "right_click",
                v => v,
            };
            live("agentAct", serde_json::json!({ "id": id, "action": action, "x": x, "y": y }))
        }
        ["agent", "drag", id, x, y, x2, y2] => {
            let n: Vec<f64> = [x, y, x2, y2].iter().filter_map(|v| v.parse().ok()).collect();
            if n.len() != 4 {
                return usage();
            }
            live("agentAct", serde_json::json!({ "id": id, "action": "drag", "x": n[0], "y": n[1], "to_x": n[2], "to_y": n[3] }))
        }
        ["agent", "scroll", id, dir, rest @ ..] => {
            let amount = rest.first().and_then(|n| n.parse::<u32>().ok()).unwrap_or(3);
            live("agentAct", serde_json::json!({ "id": id, "action": "scroll", "direction": dir, "amount": amount }))
        }
        ["agent", "key", id, keys] => live("agentAct", serde_json::json!({ "id": id, "action": "key", "keys": keys })),
        ["agent", "type", id, text @ ..] if !text.is_empty() => live("agentAct", serde_json::json!({ "id": id, "action": "type", "text": text.join(" ") })),
        ["agent", "paste", id, text @ ..] if !text.is_empty() => live("agentAct", serde_json::json!({ "id": id, "action": "paste", "text": text.join(" ") })),
        ["agent", "nudge", id, dx, dy] => match (dx.parse::<f64>(), dy.parse::<f64>()) {
            (Ok(dx), Ok(dy)) => live("agentAct", serde_json::json!({ "id": id, "action": "move_by", "dx": dx, "dy": dy })),
            _ => usage(),
        },
        ["agent", "log", rest @ ..] => live("agentLog", serde_json::json!({ "n": rest.first().and_then(|n| n.parse::<u64>().ok()).unwrap_or(30) })),
        ["agent", "end"] => live("agentEnd", serde_json::json!({})),
        ["agent", "clip", id] => live("agentClipboard", serde_json::json!({ "id": id })),
        ["agent", "clip", id, text] => live("agentClipboard", serde_json::json!({ "id": id, "text": text })),
        ["agent", "do", id, action] => {
            let Ok(mut v) = serde_json::from_str::<serde_json::Value>(action) else {
                eprintln!("动作要是 JSON，比如 '{{\"action\":\"click\",\"x\":700,\"y\":400}}'");
                return 2;
            };
            v["id"] = (*id).into();
            live("agentAct", v)
        }
        ["agent", "shot", id, rest @ ..] => agent_shot(id, rest),
        ["forget", id] => live("forget", serde_json::json!({ "id": id })),
        ["test", "push", side] => live("testPush", serde_json::json!({ "side": side })),
        ["test", "move", dx, dy] => {
            let (Ok(dx), Ok(dy)) = (dx.parse::<f64>(), dy.parse::<f64>()) else { return usage() };
            live("testMove", serde_json::json!({ "dx": dx, "dy": dy }))
        }
        _ => usage(),
    }
}
