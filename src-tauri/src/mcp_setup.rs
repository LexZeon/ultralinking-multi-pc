//! 把 UltraLinking 接到 AI 助手上：`ultralinking mcp install [助手|auto|all]`、`mcp uninstall`、`mcp clients`
//!
//! 给每个助手的 MCP 配置里加一项 "ultralinking" → 本程序 + 参数 mcp。只改这一项，别的设置原样保留；
//! 配置文件读不懂（不是合法 JSON）就不动它，报错让人自己看。第一次改之前留一份 .ultralinking-backup。

use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const NAME: &str = "ultralinking";

#[derive(Clone, Copy)]
enum Kind {
    /// {"mcpServers": {name: {command, args}}}
    McpServers,
    /// VS Code：{"servers": {name: {type: "stdio", command, args}}}
    VsCode,
    /// Codex：config.toml 里的 [mcp_servers.name]
    CodexToml,
    /// Claude Code：优先用它自己的命令 `claude mcp add -s user`，没有命令时改 ~/.claude.json
    ClaudeCode,
}

struct Client {
    id: &'static str,
    name: &'static str,
    kind: Kind,
    /// 配置文件；它所在的文件夹存在，就算装了这个助手
    path: PathBuf,
}

fn home() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_default()
}

/// Mac ~/Library/Application Support，Windows %APPDATA%，其他 ~/.config
fn app_data() -> PathBuf {
    if cfg!(target_os = "macos") {
        home().join("Library").join("Application Support")
    } else if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| home().join("AppData").join("Roaming"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config"))
    }
}

/// Windows 上从微软商店装的 Claude 把配置放在包目录里
fn claude_desktop_config() -> PathBuf {
    #[cfg(windows)]
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        if let Ok(rd) = fs::read_dir(PathBuf::from(local).join("Packages")) {
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().starts_with("Claude_") {
                    let p = e.path().join("LocalCache").join("Roaming").join("Claude");
                    if p.is_dir() {
                        return p.join("claude_desktop_config.json");
                    }
                }
            }
        }
    }
    app_data().join("Claude").join("claude_desktop_config.json")
}

fn clients() -> Vec<Client> {
    let h = home();
    vec![
        Client { id: "claude-desktop", name: "Claude Desktop", kind: Kind::McpServers, path: claude_desktop_config() },
        Client { id: "claude-code", name: "Claude Code", kind: Kind::ClaudeCode, path: h.join(".claude.json") },
        Client { id: "cursor", name: "Cursor", kind: Kind::McpServers, path: h.join(".cursor").join("mcp.json") },
        Client { id: "windsurf", name: "Windsurf", kind: Kind::McpServers, path: h.join(".codeium").join("windsurf").join("mcp_config.json") },
        Client { id: "codex", name: "Codex", kind: Kind::CodexToml, path: h.join(".codex").join("config.toml") },
        Client { id: "gemini", name: "Gemini CLI", kind: Kind::McpServers, path: h.join(".gemini").join("settings.json") },
        Client { id: "vscode", name: "VS Code (Copilot)", kind: Kind::VsCode, path: app_data().join("Code").join("User").join("mcp.json") },
    ]
}

fn claude_cli() -> Option<Command> {
    // Windows 上 claude 往往是 claude.cmd，要经 cmd 才找得到
    let mut c = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", "claude"]);
        c
    } else {
        Command::new("claude")
    };
    let ok = {
        let mut probe = if cfg!(windows) {
            let mut p = Command::new("cmd");
            p.args(["/C", "claude", "--version"]);
            p
        } else {
            let mut p = Command::new("claude");
            p.arg("--version");
            p
        };
        probe.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success())
    };
    if !ok {
        return None;
    }
    c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    Some(c)
}

fn installed(c: &Client) -> bool {
    match c.kind {
        Kind::ClaudeCode => c.path.exists() || h_dir(".claude").is_dir() || claude_cli().is_some(),
        _ => c.path.parent().is_some_and(Path::is_dir),
    }
}

fn h_dir(rel: &str) -> PathBuf {
    home().join(rel)
}

fn exe() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| fs::canonicalize(&p).ok().or(Some(p)))
        .map(|p| {
            let s = p.display().to_string();
            // canonicalize 在 Windows 上给 \\?\ 前缀，别的程序不一定认
            s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s)
        })
        .unwrap_or_else(|| "ultralinking".into())
}

fn read_json(path: &Path) -> Result<Value, String> {
    match fs::read_to_string(path) {
        Ok(s) if s.trim().is_empty() => Ok(json!({})),
        Ok(s) => serde_json::from_str(s.trim_start_matches('\u{feff}')).map_err(|e| format!("{} is not valid JSON ({e}); left unchanged", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn backup(path: &Path) {
    let b = path.with_extension(format!("{}.ultralinking-backup", path.extension().and_then(|e| e.to_str()).unwrap_or("bak")));
    if path.exists() && !b.exists() {
        let _ = fs::copy(path, b);
    }
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    backup(path);
    // 先写临时文件再改名，写到一半断电也不会把对方的配置写坏
    let tmp = path.with_extension("ultralinking-tmp");
    fs::write(&tmp, text).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())
}

fn set_json(path: &Path, table: &str, entry: Option<Value>) -> Result<bool, String> {
    let mut v = read_json(path)?;
    let Some(root) = v.as_object_mut() else { return Err(format!("{} is not a JSON object; left unchanged", path.display())) };
    let servers = root.entry(table).or_insert_with(|| json!({}));
    let Some(servers) = servers.as_object_mut() else { return Err(format!("\"{table}\" in {} is not an object; left unchanged", path.display())) };
    let changed = match entry {
        Some(e) => servers.insert(NAME.into(), e.clone()).as_ref() != Some(&e),
        None => servers.remove(NAME).is_some(),
    };
    if changed {
        write(path, &(serde_json::to_string_pretty(&v).unwrap() + "\n"))?;
    }
    Ok(changed)
}

/// TOML 里一个字符串：用 JSON 的转义规则，基本字符串和它一致
fn toml_str(s: &str) -> String {
    serde_json::to_string(s).unwrap()
}

fn set_codex(path: &Path, on: bool) -> Result<bool, String> {
    let old = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.to_string()),
    };
    // 去掉已有的 [mcp_servers.ultralinking] 段（到下一个 [ 开头的行为止）
    let header = format!("[mcp_servers.{NAME}]");
    let mut kept = Vec::new();
    let mut skip = false;
    for line in old.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            skip = t == header || t.starts_with(&format!("[mcp_servers.{NAME}."));
        }
        if !skip {
            kept.push(line);
        }
    }
    let mut text = kept.join("\n").trim_end().to_string();
    if on {
        if !text.is_empty() {
            text += "\n\n";
        }
        text += &format!("{header}\ncommand = {}\nargs = [\"mcp\"]", toml_str(&exe()));
    }
    if !text.is_empty() {
        text.push('\n');
    }
    if text == old {
        return Ok(false);
    }
    write(path, &text).map(|_| true)
}

fn apply(c: &Client, on: bool) -> Result<bool, String> {
    let entry = json!({ "command": exe(), "args": ["mcp"] });
    match c.kind {
        Kind::McpServers => set_json(&c.path, "mcpServers", on.then_some(entry)),
        Kind::VsCode => set_json(&c.path, "servers", on.then(|| json!({ "type": "stdio", "command": exe(), "args": ["mcp"] }))),
        Kind::CodexToml => set_codex(&c.path, on),
        Kind::ClaudeCode => {
            if let Some(mut cmd) = claude_cli() {
                // 先删再加，路径变了（重装到别处）也能更新
                let _ = claude_cli().map(|mut r| r.args(["mcp", "remove", "-s", "user", NAME]).status());
                if !on {
                    return Ok(true);
                }
                let st = cmd.args(["mcp", "add", "-s", "user", NAME, "--", &exe(), "mcp"]).status().map_err(|e| e.to_string())?;
                return if st.success() { Ok(true) } else { Err("claude mcp add failed".into()) };
            }
            set_json(&c.path, "mcpServers", on.then(|| json!({ "type": "stdio", "command": exe(), "args": ["mcp"], "env": {} })))
        }
    }
}

fn usage() -> i32 {
    eprintln!("usage: ultralinking mcp install|uninstall [auto|all|<client>…]   (clients: {})", clients().iter().map(|c| c.id).collect::<Vec<_>>().join(", "));
    eprintln!("       ultralinking mcp clients | mcp prompt [en|ja|zh-CN]");
    2
}

/// 本机有哪些 AI 助手、接没接上（给面板和 `mcp clients` 用）
pub fn list() -> Value {
    let list: Vec<Value> = clients()
        .iter()
        .map(|c| json!({ "id": c.id, "name": c.name, "installed": installed(c), "connected": connected(c), "config": c.path }))
        .collect();
    json!({ "command": exe(), "args": ["mcp"], "clients": list })
}

/// 接上（on）或断开这些助手；ids 为空 = 本机装了的全部
pub fn connect(ids: &[&str], on: bool) -> Result<Value, String> {
    let all = clients();
    let pick: Vec<&Client> = match ids {
        [] | ["auto"] => all.iter().filter(|c| installed(c)).collect(),
        ["all"] => all.iter().collect(),
        ids => {
            let mut v = Vec::new();
            for id in ids {
                v.push(all.iter().find(|c| c.id == *id).ok_or_else(|| format!("unknown client {id}"))?);
            }
            v
        }
    };
    let mut ok = true;
    let results: Vec<Value> = pick
        .iter()
        .map(|c| match apply(c, on) {
            Ok(changed) => json!({ "id": c.id, "name": c.name, "ok": true, "changed": changed, "config": c.path }),
            Err(e) => {
                ok = false;
                json!({ "id": c.id, "name": c.name, "ok": false, "error": e })
            }
        })
        .collect();
    Ok(json!({
        "ok": ok,
        "results": results,
        "note": if on { "Restart the assistant (or start a new chat) to load the ultralinking tools." } else { "" },
    }))
}

/// 给任何 AI 助手的提示词（和面板里「复制提示词」一样）：路径、参数、一键接入命令、手动配置片段
pub fn prompt(lang: &str) -> String {
    let path = exe();
    let snippet = serde_json::to_string_pretty(&json!({ "mcpServers": { NAME: { "command": path, "args": ["mcp"] } } })).unwrap();
    // Windows 上助手多半用 PowerShell：带引号的路径前面要加 & 才能运行
    let run = if cfg!(windows) { format!("& \"{path}\"") } else { format!("\"{path}\"") };
    crate::i18n::t(lang, "aiPrompt").replace("{run}", &run).replace("{path}", &path).replace("{json}", &snippet)
}

pub fn main(args: &[&str]) -> i32 {
    match args {
        ["prompt"] => {
            println!("{}", prompt(&crate::i18n::system_lang()));
            0
        }
        ["prompt", lang] => {
            println!("{}", prompt(&crate::i18n::normalize(lang)));
            0
        }
        ["clients"] => {
            println!("{}", serde_json::to_string_pretty(&list()).unwrap());
            0
        }
        [verb @ ("install" | "uninstall"), rest @ ..] => match connect(rest, *verb == "install") {
            Ok(v) => {
                println!("{}", serde_json::to_string_pretty(&v).unwrap());
                if v["ok"] == true { 0 } else { 1 }
            }
            Err(_) => usage(),
        },
        _ => usage(),
    }
}

fn connected(c: &Client) -> bool {
    match c.kind {
        Kind::CodexToml => fs::read_to_string(&c.path).is_ok_and(|s| s.contains(&format!("[mcp_servers.{NAME}]"))),
        Kind::VsCode => read_json(&c.path).is_ok_and(|v| v["servers"][NAME].is_object()),
        _ => read_json(&c.path).is_ok_and(|v| v["mcpServers"][NAME].is_object()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_other_settings_and_is_idempotent() {
        let dir = std::env::temp_dir().join(format!("ulpc-mcp-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let p = dir.join("claude_desktop_config.json");
        fs::write(&p, r#"{"theme":"dark","mcpServers":{"other":{"command":"x"}}}"#).unwrap();
        assert!(set_json(&p, "mcpServers", Some(json!({"command":"u","args":["mcp"]}))).unwrap());
        assert!(!set_json(&p, "mcpServers", Some(json!({"command":"u","args":["mcp"]}))).unwrap());
        let v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert_eq!(v["mcpServers"]["ultralinking"]["args"][0], "mcp");
        assert!(dir.join("claude_desktop_config.json.ultralinking-backup").exists());
        assert!(set_json(&p, "mcpServers", None).unwrap());

        let bad = dir.join("bad.json");
        fs::write(&bad, "{ not json").unwrap();
        assert!(set_json(&bad, "mcpServers", Some(json!({}))).is_err());
        assert_eq!(fs::read_to_string(&bad).unwrap(), "{ not json");

        let t = dir.join("config.toml");
        fs::write(&t, "model = \"o3\"\n\n[mcp_servers.ultralinking]\ncommand = \"old\"\nargs = [\"mcp\"]\n\n[mcp_servers.other]\ncommand = \"y\"\n").unwrap();
        assert!(set_codex(&t, true).unwrap());
        let s = fs::read_to_string(&t).unwrap();
        assert!(s.contains("model = \"o3\"") && s.contains("[mcp_servers.other]") && !s.contains("\"old\""));
        assert_eq!(s.matches("[mcp_servers.ultralinking]").count(), 1);
        assert!(!set_codex(&t, true).unwrap());
        assert!(set_codex(&t, false).unwrap());
        assert!(!fs::read_to_string(&t).unwrap().contains("ultralinking"));
        let _ = fs::remove_dir_all(&dir);
    }
}
