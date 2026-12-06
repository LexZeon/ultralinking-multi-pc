//! 本机控制接口：让命令行和 AI agent 操作正在运行的程序。
//!
//! 只监听 127.0.0.1，端口和随机令牌写在配置目录的 control.json 里（只有本机用户能读）。
//! 协议：一行 JSON 请求 `{"token","cmd","args"}`，一行 JSON 回复 `{"ok",...}`。
//! 配对仍要对方电脑本机同意：对方屏幕上显示配对码，或对方本机用 `pair preset` 事先放好码。

use crate::engine::Handle;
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
        while let Ok((s, peer)) = l.accept().await {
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
                        handle(&h, &dir, cmd, req.get("args").cloned().unwrap_or(Value::Null))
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
            ("ring", Some(v @ Value::Bool(_))) => {
                h.local_pref("ring", v.clone());
                ok
            }
            ("lang", Some(v @ Value::String(_))) => {
                h.set_pref("lang", v.clone());
                ok
            }
            _ => json!({ "ok": false, "error": "pref" }),
        },
        "collab" => {
            h.set_collab(a.get("on").and_then(Value::as_bool).unwrap_or(true));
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
        "release" => {
            h.release();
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
    s.set_read_timeout(Some(Duration::from_secs(5))).ok();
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
