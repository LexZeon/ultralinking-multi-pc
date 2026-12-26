//! `ultralinking logs`：把本机和每台连着的电脑的日志拉到一处查问题。
//! 只经配对过的电脑之间那条加密连接传，只传下面这几个文件（不含密钥、配对信息）。

use std::path::Path;

/// 会传的文件：应用日志、屏幕变化记录、出错记录，加上查显示器问题要看的几份状态
pub const FILES: &[&str] = &[
    "ultralinking.1.log",
    "ultralinking.log",
    "display-log.old.jsonl",
    "display-log.jsonl",
    "panic.log",
    "layout.json",
    "monitor-ids.json",
    "peer-links.json",
    "parked.json",
    "monitor-inputs.json",
    "monitor-codes.json",
    "monitor-mine.json",
    "monitor-seen.json",
    "ddc-caps.json",
    // 自更新：安装脚本的记录和上一次的结果（Mac 连不上远程会话时，更新为什么没成从这里看）
    "update/update.log",
    "update/result.json",
];

/// 一台电脑最多传这么多（一条消息上限 8 MB，留余量）；超了先丢最旧的行
pub const MAX_BYTES: usize = 6 << 20;

/// 一行日志的时间（UTC 毫秒）：ultralinking.log 行首是毫秒数，display-log 是 JSON 里的 "t"
fn line_ms(line: &str) -> Option<u64> {
    if let Some(n) = line.split(' ').next().and_then(|s| s.parse::<u64>().ok()) {
        return Some(n);
    }
    let i = line.find("\"t\":")? + 4;
    line[i..].chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok()
}

/// 只留 since_ms 以后的行（没有时间的行跟着上一行走，比如出错记录的调用栈）
fn since(text: &str, since_ms: u64) -> String {
    let mut keep = false;
    let mut out = String::new();
    for l in text.lines() {
        if let Some(t) = line_ms(l) {
            keep = t >= since_ms;
        }
        if keep {
            out.push_str(l);
            out.push('\n');
        }
    }
    out
}

/// 读本机这几个文件。日志按时间截（since_ms=0 全要），状态文件整份；总量超了从最旧的日志行开始丢
pub fn collect(dir: &Path, since_ms: u64) -> Vec<(String, String)> {
    // 还排着没写的先写完
    crate::disk::flush(std::time::Duration::from_secs(3));
    let mut v: Vec<(String, String)> = Vec::new();
    for f in FILES {
        let Ok(text) = std::fs::read_to_string(dir.join(f)) else { continue };
        let is_log = f.ends_with(".log") || f.ends_with(".jsonl");
        let text = if is_log && *f != "panic.log" { since(&text, since_ms) } else { text };
        if !text.is_empty() {
            v.push((f.to_string(), text));
        }
    }
    let mut total: usize = v.iter().map(|(_, t)| t.len()).sum();
    // 先丢旧的那两份（.1.log / .old.jsonl），再从当前日志开头丢
    for (name, text) in v.iter_mut() {
        if total <= MAX_BYTES {
            break;
        }
        if !(name.ends_with(".log") || name.ends_with(".jsonl")) {
            continue;
        }
        let cut = (total - MAX_BYTES).min(text.len());
        let at = text[cut..].find('\n').map_or(text.len(), |n| cut + n + 1);
        total -= at;
        text.replace_range(..at, "");
    }
    v.retain(|(_, t)| !t.is_empty());
    v
}

/// 文件夹名用电脑名（去掉文件名里不能用的字符），后面跟 id 前 6 位免得重名
pub fn folder_name(name: &str, id: &str) -> String {
    let clean: String = name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    format!("{}-{}", clean, &id[..id.len().min(6)])
}

/// 存到 out/<电脑>/<文件>
pub fn save(out: &Path, name: &str, id: &str, files: &[(String, String)]) -> std::io::Result<Vec<String>> {
    let d = out.join(folder_name(name, id));
    std::fs::create_dir_all(&d)?;
    let mut saved = Vec::new();
    for (f, text) in files {
        // 只认自己那份清单里的名字（对方发来什么名字都不能写到别处去）
        if !FILES.contains(&f.as_str()) {
            continue;
        }
        if let Some(p) = d.join(f).parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::write(d.join(f), text)?;
        saved.push(d.join(f).to_string_lossy().into_owned());
    }
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_recent_lines_and_their_continuations() {
        let t = "100 INFO a old\n200 INFO b new\nstack line\n{\"kind\":\"x\",\"t\":50}\n{\"kind\":\"y\",\"t\":300}\n";
        assert_eq!(since(t, 150), "200 INFO b new\nstack line\n{\"kind\":\"y\",\"t\":300}\n");
        assert_eq!(since(t, 0), t);
    }

    #[test]
    fn collects_listed_files_and_trims_oldest_when_too_big() {
        let d = std::env::temp_dir().join(format!("ulpc-logs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("layout.json"), "{}").unwrap();
        std::fs::write(d.join("identity.json"), "secret").unwrap();
        let line = format!("{} INFO x {}\n", 1000, "a".repeat(1000));
        std::fs::write(d.join("ultralinking.1.log"), line.repeat(4000)).unwrap();
        std::fs::write(d.join("ultralinking.log"), line.repeat(4000)).unwrap();
        let v = collect(&d, 0);
        assert!(v.iter().all(|(f, _)| f != "identity.json"));
        assert!(v.iter().any(|(f, t)| f == "layout.json" && t == "{}"));
        let total: usize = v.iter().map(|(_, t)| t.len()).sum();
        assert!(total <= MAX_BYTES, "{total}");
        // 当前日志整份留着，丢的是旧的那份
        assert!(v.iter().any(|(f, t)| f == "ultralinking.log" && t.len() == line.len() * 4000));
        // 对方发来清单外的名字不写
        let out = d.join("out");
        let saved = save(&out, "True Dragon", "02215bfddafe", &[("../x".into(), "y".into()), ("layout.json".into(), "{}".into())]).unwrap();
        assert_eq!(saved.len(), 1);
        assert!(out.join("True_Dragon-02215b").join("layout.json").exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
