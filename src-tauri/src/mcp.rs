//! MCP 服务（Model Context Protocol，stdio）：`ultralinking mcp`
//!
//! 让 Claude、Cursor 等 AI 助手直接调用和命令行一样的能力。每行一条 JSON-RPC 2.0 消息。
//! 只在本机用：它和命令行一样，通过 127.0.0.1 + 只有本机用户能读的令牌和正在运行的程序说话。
//! 配对码只显示在对方电脑的屏幕上，工具说明里要求 agent 请人念给它，绝不猜码。

use serde_json::{json, Value};
use std::io::{BufRead, Write};

const PROTOCOL: &str = "2025-06-18";

fn tool(name: &str, description: &str, props: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object", "properties": props, "required": required },
    })
}

fn tools() -> Value {
    let id = json!({ "type": "string", "description": "Computer id from list_computers" });
    json!([
        tool("list_computers", "List this computer and the computers paired with it: id, name, OS, online, screens.", json!({}), &[]),
        tool("status", "The running app's state: this computer's id, whether shared control (Collaboration) is on, where the keyboard and mouse are now, and the screen edges that link computers.", json!({}), &[]),
        tool("find_nearby", "Computers on the local network that run UltraLinking and are not paired yet.", json!({}), &[]),
        tool("get_layout", "The saved arrangement of every computer's screens (JSON, version 3; units are 0.25 mm). Only screens that touch in it pass the pointer to each other.", json!({}), &[]),
        tool("set_layout", "Replace the arrangement with a full layout object (same shape as get_layout returns). It takes effect at once and syncs to the other computers. Read get_layout first and change only what the person asked for.", json!({ "layout": { "type": "object" } }), &["layout"]),
        tool("start_pairing", "Step 1 of pairing with a nearby computer the person asked to connect: a 6-digit code appears on THAT computer's screen. Then ask the person to read the code to you and call finish_pairing. Never pair a computer the person did not ask for.", json!({ "id": id, "addr": { "type": "string", "description": "Optional IP:PORT if it is not found automatically" } }), &["id"]),
        tool("finish_pairing", "Step 2 of pairing: send the 6-digit code the person read from the other computer's screen. Never guess a code; a wrong code ends the attempt.", json!({ "code": { "type": "string", "pattern": "^[0-9]{6}$" } }), &["code"]),
        tool("cancel_pairing", "Cancel a pairing that is waiting for its code.", json!({}), &[]),
        tool("set_collaboration", "Turn shared control on or off on all paired computers. When on, the pointer crosses to the next computer at screen edges that touch in the arrangement.", json!({ "on": { "type": "boolean" } }), &["on"]),
        tool("take_control", "Hand this computer's keyboard and mouse to another computer (like clicking Control in the overview). The person can always press Ctrl+Alt+Esc to bring them back.", json!({ "id": id }), &["id"]),
        tool("release_control", "Bring the keyboard and mouse back to this computer.", json!({}), &[]),
        tool("permissions", "Which system permissions each computer still lacks (accessibility, screenRecording, firewall).", json!({}), &[]),
        tool("request_permission", "Show the system prompt or settings page for a permission on that computer. Someone at that computer still has to allow it.", json!({ "id": id, "kind": { "type": "string", "enum": ["accessibility", "screenRecording", "firewall"] } }), &["id", "kind"]),
        tool("stream_stats", "Live screen pictures this computer is sending: frames per second, capture and encode time, confirmation delay.", json!({}), &[]),
    ])
}

/// 工具名 → 控制接口的命令和参数
fn route(name: &str, a: &Value) -> Result<(&'static str, Value), String> {
    let s = |k: &str| a.get(k).and_then(Value::as_str).map(str::to_string).ok_or(format!("missing {k}"));
    Ok(match name {
        "list_computers" => ("devices", json!({})),
        "status" => ("status", json!({})),
        "find_nearby" => ("found", json!({})),
        "get_layout" => ("layout", json!({})),
        "set_layout" => {
            let l = a.get("layout").cloned().ok_or("missing layout")?;
            if !l.get("displays").is_some_and(Value::is_array) && !l.get("devices").is_some_and(Value::is_array) {
                return Err("layout needs a displays or devices array; start from get_layout".into());
            }
            ("setLayout", json!({ "layout": l }))
        }
        "start_pairing" => {
            let mut v = json!({ "id": s("id")? });
            if let Some(addr) = a.get("addr").and_then(Value::as_str) {
                v["addr"] = addr.into();
            }
            ("pair", v)
        }
        "finish_pairing" => {
            let code = s("code")?;
            if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
                return Err("the code is 6 digits; ask the person to read it from the other computer's screen".into());
            }
            ("pairCode", json!({ "code": code }))
        }
        "cancel_pairing" => ("pairCancel", json!({})),
        "set_collaboration" => ("collab", json!({ "on": a.get("on").and_then(Value::as_bool).ok_or("missing on")? })),
        "take_control" => ("take", json!({ "id": s("id")? })),
        "release_control" => ("release", json!({})),
        "permissions" => ("perms", json!({})),
        "request_permission" => ("permRequest", json!({ "id": s("id")?, "kind": s("kind")? })),
        "stream_stats" => ("stats", json!({})),
        _ => return Err(format!("unknown tool {name}")),
    })
}

fn call(name: &str, args: &Value) -> Value {
    let text = |t: String, err: bool| json!({ "content": [{ "type": "text", "text": t }], "isError": err });
    let (cmd, params) = match route(name, args) {
        Ok(r) => r,
        Err(e) => return text(e, true),
    };
    let Some(dir) = crate::cli::config_dir() else { return text("no config folder".into(), true) };
    match ultralinking_core::control::request(&dir, cmd, params) {
        Ok(v) => {
            let ok = v.get("ok").and_then(Value::as_bool) != Some(false);
            text(serde_json::to_string_pretty(&v).unwrap_or_default(), !ok)
        }
        Err(e) if e == "notRunning" => text("UltraLinking Multi PC is not running on this computer. Ask the person to open it (it lives in the menu bar / notification area).".into(), true),
        Err(e) => text(e, true),
    }
}

fn handle(msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned()?; // 通知没有 id，不回
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let result = match method {
        "initialize" => {
            let asked = msg["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL);
            json!({
                "protocolVersion": if asked < "2024-11-05" { PROTOCOL } else { asked },
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "ultralinking", "title": "UltraLinking Multi PC", "version": env!("CARGO_PKG_VERSION") },
                "instructions": "Controls UltraLinking Multi PC on this computer: list and pair computers, arrange their screens, turn shared keyboard and mouse on or off. Pairing codes appear only on the other computer's screen: ask the person to read them, never guess. Only pair or control computers the person asked for.",
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => call(msg["params"]["name"].as_str().unwrap_or(""), &msg["params"]["arguments"]),
        "resources/list" => json!({ "resources": [] }),
        "prompts/list" => json!({ "prompts": [] }),
        _ => return Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("method not found: {method}") } })),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

pub fn serve() -> i32 {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(Value::Array(batch)) => {
                let r: Vec<Value> = batch.iter().filter_map(handle).collect();
                (!r.is_empty()).then(|| Value::Array(r))
            }
            Ok(m) => handle(&m),
            Err(e) => Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": e.to_string() } })),
        };
        if let Some(r) = reply {
            if writeln!(out, "{r}").and_then(|_| out.flush()).is_err() {
                break;
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_tools_and_validates_codes() {
        let r = handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } })).unwrap();
        assert_eq!(r["result"]["serverInfo"]["name"], "ultralinking");
        let r = handle(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })).unwrap();
        assert!(r["result"]["tools"].as_array().unwrap().len() >= 10);
        assert!(handle(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).is_none());
        assert!(route("finish_pairing", &json!({ "code": "12345" })).is_err());
        assert_eq!(route("finish_pairing", &json!({ "code": "123456" })).unwrap().0, "pairCode");
        assert!(route("set_layout", &json!({ "layout": {} })).is_err());
    }
}
