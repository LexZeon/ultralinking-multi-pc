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

const SHOT_DESC: &str = "See the screen of any connected computer (this one or another one, no matter where it sits in the arrangement). Needs 'view' access. Returns a picture whose longest side is at most 1400 px; click, drag and scroll take x and y in this picture's pixels. Take a new screenshot after acting to see the result.";

fn tools() -> Value {
    let id = json!({ "type": "string", "description": "Computer id from list_computers" });
    let computer = json!({ "type": "string", "description": "Computer id or name from list_computers (\"this\" = this computer)" });
    let screen = json!({ "type": "string", "description": "Screen id from list_computers (displays[].id); default: that computer's main screen" });
    let num = json!({ "type": "number" });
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
        // —— 经由本机看、操作任意一台连上的电脑 ——
        tool("agent_access", "What the person allows AI assistants to do on each computer: off, view (screenshots) or control (mouse, keyboard, clipboard). Only the person can change it, in the panel (sidebar › Connect an AI assistant); request_access opens it for them. Check this first when a screenshot or action is refused.", json!({}), &[]),
        tool("request_access", "Ask the person for access you don't have: opens UltraLinking's panel on their screen at 'What assistants may do', with that computer highlighted. Only the person can allow it there. Say in chat what you want to do and why, then wait and check agent_access.", json!({ "computer": { "type": "string", "description": "Computer id or name; leave out for all computers" }, "level": { "type": "string", "enum": ["view", "control"] }, "reason": { "type": "string", "description": "One short sentence shown to the person" } }), &["level"]),
        tool("screenshot", SHOT_DESC, json!({ "computer": computer.clone(), "screen": screen.clone(), "zoom": { "type": "array", "items": { "type": "number" }, "minItems": 4, "maxItems": 4, "description": "Optional [x, y, width, height] in the full screenshot's pixels: returns a sharper picture of just that part (for small text). Coordinates for actions stay in the full screenshot's pixels." } }), &["computer"]),
        tool("click", "Click on any connected computer at (x, y), in pixels of the latest full screenshot of that screen. Needs 'control' access. The computer shows a frame saying an AI is operating it; the person can press Ctrl+Alt+Esc (Ctrl+Option+Esc on a Mac) to stop you.", json!({ "computer": computer.clone(), "screen": screen.clone(), "x": num.clone(), "y": num.clone(), "button": { "type": "string", "enum": ["left", "right", "middle"], "default": "left" }, "clicks": { "type": "integer", "minimum": 1, "maximum": 3, "default": 1, "description": "2 = double click, 3 = triple click" } }), &["computer", "x", "y"]),
        tool("move_pointer", "Move the mouse pointer on that computer to (x, y) (screenshot pixels), for hover menus and tooltips.", json!({ "computer": computer.clone(), "screen": screen.clone(), "x": num.clone(), "y": num.clone() }), &["computer", "x", "y"]),
        tool("drag", "Press at (x, y), move to (to_x, to_y) and release (screenshot pixels): move windows, select text, drag files.", json!({ "computer": computer.clone(), "screen": screen.clone(), "x": num.clone(), "y": num.clone(), "to_x": num.clone(), "to_y": num.clone(), "button": { "type": "string", "enum": ["left", "right", "middle"], "default": "left" } }), &["computer", "x", "y", "to_x", "to_y"]),
        tool("scroll", "Scroll on that computer, optionally after moving the pointer to (x, y).", json!({ "computer": computer.clone(), "screen": screen.clone(), "x": num.clone(), "y": num.clone(), "direction": { "type": "string", "enum": ["up", "down", "left", "right"] }, "amount": { "type": "integer", "minimum": 1, "maximum": 50, "default": 3, "description": "Wheel notches" } }), &["computer", "direction"]),
        tool("press_keys", "Press a key or shortcut on that computer, e.g. \"enter\", \"ctrl+c\", \"cmd+space\", \"alt+tab\", \"primary+s\" (primary = ⌘ on a Mac, Ctrl elsewhere). Keys are the real keys of THAT computer. Names: ctrl, shift, alt/option, cmd/win, enter, esc, tab, space, backspace, delete, up, down, left, right, home, end, pageup, pagedown, f1–f24, letters, digits, punctuation.", json!({ "computer": computer.clone(), "keys": { "type": "string" }, "repeat": { "type": "integer", "minimum": 1, "maximum": 50, "default": 1 } }), &["computer", "keys"]),
        tool("type_text", "Type text on that computer by pressing real keys, one key down and up per character, exactly like a keyboard plugged into it (works in games and apps that ignore paste). Only characters on a US keyboard; a Chinese or Japanese input method is switched to English while typing and back afterwards. For Chinese, emoji and other characters use paste_text. Click the field first.", json!({ "computer": computer.clone(), "text": { "type": "string" } }), &["computer", "text"]),
        tool("paste_text", "Put text into whatever has focus on that computer through the clipboard (presses paste, then puts the clipboard back). For text type_text can't press: Chinese, emoji, any language.", json!({ "computer": computer.clone(), "text": { "type": "string" } }), &["computer", "text"]),
        tool("move_mouse_by", "Move the mouse on that computer by (dx, dy) points, like pushing a real mouse: relative movement, so games turn the camera. Positive dx = right, positive dy = down.", json!({ "computer": computer.clone(), "dx": num.clone(), "dy": num.clone() }), &["computer", "dx", "dy"]),
        tool("read_clipboard", "Read the text on that computer's clipboard. Needs 'control' access.", json!({ "computer": computer.clone() }), &["computer"]),
        tool("write_clipboard", "Put text on that computer's clipboard. Needs 'control' access.", json!({ "computer": computer.clone(), "text": { "type": "string" } }), &["computer", "text"]),
        tool("copy_screenshot", "Take a full-resolution screenshot of any connected computer (or this one) and put it on THIS computer's clipboard as an image, ready for the person to paste. Also saved as a PNG file (the result gives its path). Needs 'view' access; shared control must be on.", json!({ "computer": computer.clone(), "screen": screen.clone() }), &["computer"]),
        tool("done_operating", "Hand the keyboard and mouse back to the person right away (otherwise this happens after 10 seconds without actions).", json!({}), &[]),
    ])
}

fn computer(a: &Value) -> Result<String, String> {
    a.get("computer").or_else(|| a.get("id")).and_then(Value::as_str).map(str::to_string).ok_or("missing computer (id or name from list_computers)".into())
}

/// 把参数照抄过去；"from:to" 改个名字
fn copy(a: &Value, v: &mut Value, keys: &[&str]) {
    for k in keys {
        let (from, to) = k.split_once(':').unwrap_or((k, k));
        if let Some(x) = a.get(from).filter(|x| !x.is_null()) {
            v[to] = x.clone();
        }
    }
}

/// 标准 Base64 解码（命令行把截图存成文件用）
pub fn unbase64(s: &str) -> Vec<u8> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes().filter_map(val) {
        acc = acc << 6 | c;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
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
        "agent_access" => ("agentAccess", json!({})),
        "done_operating" => ("agentEnd", json!({})),
        "request_access" => ("agentRequest", json!({ "id": a.get("computer").and_then(Value::as_str).unwrap_or(""), "level": a.get("level").and_then(Value::as_str).unwrap_or("control"), "why": a.get("reason").and_then(Value::as_str).unwrap_or("") })),
        "screenshot" => {
            let mut v = json!({ "id": computer(a)? });
            copy(a, &mut v, &["screen:display", "zoom"]);
            ("agentShot", v)
        }
        "copy_screenshot" => {
            let mut v = json!({ "id": computer(a)? });
            copy(a, &mut v, &["screen"]);
            ("shot", v)
        }
        "read_clipboard" => ("agentClipboard", json!({ "id": computer(a)? })),
        "write_clipboard" => ("agentClipboard", json!({ "id": computer(a)?, "text": s("text")? })),
        "click" | "move_pointer" | "drag" | "scroll" | "press_keys" | "type_text" | "paste_text" | "move_mouse_by" => {
            let action = match name {
                "click" => match a.get("clicks").and_then(Value::as_u64).unwrap_or(1) {
                    2 => "double_click",
                    3 => "triple_click",
                    _ => "click",
                },
                "move_pointer" => "move",
                "drag" => "drag",
                "scroll" => "scroll",
                "press_keys" => "key",
                "paste_text" => "paste",
                "move_mouse_by" => "move_by",
                _ => "type",
            };
            let mut v = json!({ "id": computer(a)?, "action": action });
            copy(a, &mut v, &["screen:display", "x", "y", "to_x", "to_y", "button", "direction", "amount", "keys", "repeat", "text", "dx", "dy"]);
            ("agentAct", v)
        }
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
        Ok(mut v) => {
            let ok = v.get("ok").and_then(Value::as_bool) != Some(false);
            // 截图：图片单独给，文字里说明坐标怎么算
            if ok && cmd == "agentShot" {
                let data = v["data"].take();
                let note = format!(
                    "Screen {} of {} ({}): picture {}×{}. Use x/y in {}×{} pixels for click, drag and scroll.{}",
                    v["display"].as_str().unwrap_or(""),
                    v["id"].as_str().unwrap_or(""),
                    if v["zoom"].is_null() { "full screen".to_string() } else { format!("zoomed to {}", v["zoom"]) },
                    v["width"],
                    v["height"],
                    v["space"][0],
                    v["space"][1],
                    match v["cursor"].as_array() {
                        Some(c) if c.len() == 2 => format!(" The pointer is at about ({:.0}, {:.0}).", c[0].as_f64().unwrap_or(0.0) * v["space"][0].as_f64().unwrap_or(0.0), c[1].as_f64().unwrap_or(0.0) * v["space"][1].as_f64().unwrap_or(0.0)),
                        _ => String::new(),
                    }
                );
                return json!({ "content": [{ "type": "image", "data": data, "mimeType": "image/jpeg" }, { "type": "text", "text": note }], "isError": false });
            }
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
                "serverInfo": { "name": "ultralinking", "title": "UltraLinking Multi PC", "version": crate::cli::build_tag() },
                "instructions": "Controls UltraLinking Multi PC on this computer: list and pair computers, arrange their screens, turn shared keyboard and mouse on or off. Through this one computer you can also see and operate every connected computer (screenshot, click, drag, scroll, press_keys, type_text, move_mouse_by, clipboard); keys and mouse arrive as real input, the same as a keyboard and mouse plugged into it, whatever their arrangement, if the person allowed it (agent_access; only they can change it, in the panel; request_access opens it for them). Work in a loop: screenshot, act, screenshot again. Pairing codes appear only on the other computer's screen: ask the person to read them, never guess. Only pair or control computers the person asked for.",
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
        let (cmd, v) = route("click", &json!({ "computer": "Mac", "x": 10, "y": 20, "clicks": 2, "screen": "7" })).unwrap();
        assert_eq!((cmd, v["action"].as_str(), v["display"].as_str(), v["id"].as_str()), ("agentAct", Some("double_click"), Some("7"), Some("Mac")));
        assert_eq!(route("type_text", &json!({ "computer": "this", "text": "你好" })).unwrap().1["text"], "你好");
        assert!(route("screenshot", &json!({})).is_err());
        assert_eq!(unbase64("Zm9vYmFy"), b"foobar");
        assert_eq!(unbase64("Zm8="), b"fo");
        // 没有给自己授权的工具
        assert!(tools().as_array().unwrap().iter().all(|t| !t["name"].as_str().unwrap().contains("allow")));
        assert_eq!(route("request_access", &json!({ "level": "view" })).unwrap().0, "agentRequest");
    }
}
