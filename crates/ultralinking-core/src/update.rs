//! 软件自己更新：不用远程会话、不用到每台电脑前装包。
//!
//! 规则（通用，不针对哪台电脑）：
//! - 版本号就是发布标签（v0.1.0-build.226、v0.2.0）。只往新的走，不自动降级。
//! - 新版从哪来：GitHub Releases 里标成「最新」（latest）的那一版，每小时看一次、开机 2 分钟后看一次；
//!   或者任何一台已配对的电脑报上来的版本比本机新（它装了新版），本机就跟着装同一版。几台最后都到最大的那个版本。
//! - 下载用系统自带的 curl（Mac、Windows 10 1803+ 都有），按 GitHub 给的 SHA-256 和大小校验，对不上就不装。
//! - 安装交给一个独立的小脚本：等本软件退出 → 备份旧版 → 装新版 → 启动 → 等新版报「起来了」（ok 文件）。
//!   90 秒没报就判失败：恢复备份、启动旧版、记下这一版 6 小时内不再试。
//! - 什么时候重启：手点「更新」马上；自动的要等本机闲着（1 分钟没人动键鼠、键鼠没在别的电脑上、没被别的电脑操控）。
//! - 设置里「自动更新」（共用偏好 autoUpdate，默认开）关掉后只在手点时更新。
//! - 自己编译的开发版（标签是 dev）不自动更新。

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 默认仓库；编译时设 UL_REPO（CI 填 github.repository）就换成那个仓库，分叉出去的版本从自己的仓库更新
pub fn repo() -> String {
    std::env::var("ULTRALINKING_REPO").ok().filter(|s| s.contains('/')).unwrap_or_else(|| option_env!("UL_REPO").unwrap_or("LexZeon/ultralinking-multi-pc").to_string())
}

/// 版本：v主.次.修[-build.N]。正式版比同号的 build 版新（semver：带预发布后缀的更旧）
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Ver {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    /// build 号；正式版是 u64::MAX（排在同号所有 build 版之后）
    pub build: u64,
}

pub fn parse(tag: &str) -> Option<Ver> {
    let t = tag.trim().trim_start_matches('v');
    let (core, pre) = match t.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (t, None),
    };
    let mut it = core.split('.').map(|s| s.parse::<u64>().ok());
    let (major, minor, patch) = (it.next()??, it.next()??, it.next()??);
    if it.next().is_some() {
        return None;
    }
    let build = match pre {
        None => u64::MAX,
        Some(p) => p.strip_prefix("build.")?.parse().ok()?,
    };
    Some(Ver { major, minor, patch, build })
}

/// a 比 b 新（任何一个认不出就不算）
pub fn newer(a: &str, b: &str) -> bool {
    matches!((parse(a), parse(b)), (Some(x), Some(y)) if x > y)
}

/// 本机用哪种安装包
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    WinX64,
    WinArm64,
    Mac,
}

impl Target {
    pub fn here() -> Option<Target> {
        if cfg!(target_os = "macos") {
            Some(Target::Mac)
        } else if cfg!(windows) {
            Some(if win_arm64() { Target::WinArm64 } else { Target::WinX64 })
        } else {
            None
        }
    }
    /// 发布里安装包名字的结尾（和 install.ps1 / install.sh 认的一样）
    pub fn suffix(self) -> &'static str {
        match self {
            Target::WinX64 => "_x64-setup.exe",
            Target::WinArm64 => "_arm64-setup.exe",
            Target::Mac => "_universal.app.tar.gz",
        }
    }
}

/// x64 版的程序也可能跑在 ARM64 的 Windows 上（模拟），看系统本身是什么
fn win_arm64() -> bool {
    if cfg!(target_arch = "aarch64") {
        return true;
    }
    let is = |k: &str| std::env::var(k).map(|v| v.eq_ignore_ascii_case("ARM64")).unwrap_or(false);
    is("PROCESSOR_ARCHITEW6432") || is("PROCESSOR_ARCHITECTURE")
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// 小写十六进制；GitHub 2025 年起给每个文件算好（digest: "sha256:…"）
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub tag: String,
    pub draft: bool,
    pub prerelease: bool,
    pub assets: Vec<Asset>,
}

pub fn parse_release(v: &Value) -> Option<Release> {
    let tag = v.get("tag_name")?.as_str()?.to_string();
    let assets = v.get("assets")?.as_array()?.iter().filter_map(|a| {
        Some(Asset {
            name: a.get("name")?.as_str()?.to_string(),
            url: a.get("browser_download_url")?.as_str()?.to_string(),
            size: a.get("size").and_then(Value::as_u64).unwrap_or(0),
            sha256: a.get("digest").and_then(Value::as_str).and_then(|d| d.strip_prefix("sha256:")).map(|s| s.to_ascii_lowercase()),
        })
    }).collect();
    Some(Release {
        tag,
        draft: v.get("draft").and_then(Value::as_bool).unwrap_or(false),
        prerelease: v.get("prerelease").and_then(Value::as_bool).unwrap_or(false),
        assets,
    })
}

pub fn pick(rel: &Release, t: Target) -> Option<Asset> {
    // 同一种包有时有两份（Mac：带版本号的是 CI 自己打的，另一份是 tauri-action 的）：先要名字里带这一版版本号的
    let ver = rel.tag.trim_start_matches('v');
    let all: Vec<&Asset> = rel.assets.iter().filter(|a| a.name.ends_with(t.suffix())).collect();
    all.iter().find(|a| a.name.contains(ver)).or(all.first()).map(|a| (*a).clone())
}

/// 一堆发布里版本最新、有本机安装包的那个（草稿不算；preview=false 时预发布也不算）
pub fn best<'a>(rels: &'a [Release], t: Target, preview: bool) -> Option<&'a Release> {
    rels.iter()
        .filter(|r| !r.draft && (preview || !r.prerelease) && pick(r, t).is_some())
        .filter_map(|r| Some((parse(&r.tag)?, r)))
        .max_by_key(|(v, _)| *v)
        .map(|(_, r)| r)
}

/// 要什么版本
#[derive(Debug, Clone, PartialEq)]
pub enum Want {
    /// GitHub 上标成「最新」的那一版
    Latest,
    /// 最新的一个（内测版也算）
    Preview,
    /// 指定的这一版（跟着别的电脑、或命令行指定）
    Tag(String),
}

impl Want {
    pub fn from_arg(s: &str) -> Want {
        match s.trim() {
            "" | "latest" => Want::Latest,
            "preview" => Want::Preview,
            t => Want::Tag(if t.starts_with('v') || !t.starts_with("build.") { t.to_string() } else { format!("v0.1.0-{t}") }),
        }
    }
}

/// 现在在做什么（给面板和命令行）
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    Idle,
    Checking,
    /// 已经是最新
    UpToDate,
    Downloading,
    /// 下好了、校验过了，等合适的时候重启安装
    Ready,
    /// 安装脚本已经起来，本软件马上退出
    Installing,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub build: String,
    pub phase: Phase,
    /// 正在下 / 下好的那一版
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// 下载进度（字节）
    pub done: u64,
    pub total: u64,
    /// 失败原因：offline（连不上 GitHub）/ noAsset（这一版没有本机的安装包）/ checksum / download / install / rollback …
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 上次看 GitHub 的时间（毫秒）和当时的最新版
    pub checked_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,
    /// 上一次更新的结果（安装脚本写的 result.json）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last: Option<Value>,
    /// 手点的：下好就装，不等闲着
    pub manual: bool,
}

/// 下好的安装包
#[derive(Debug, Clone)]
struct Ready {
    tag: String,
    file: PathBuf,
}

struct Inner {
    status: Status,
    ready: Option<Ready>,
    busy: bool,
    /// 每一版上次尝试（毫秒）：失败的 6 小时内不再自动试，跟别的电脑的 30 分钟内不重复问
    tried: HashMap<String, (u64, bool)>,
}

/// 自动重试的间隔
const RETRY_FAILED_MS: u64 = 6 * 3600 * 1000;
const RETRY_FOLLOW_MS: u64 = 30 * 60 * 1000;
/// 新版起来后多久算「没问题」（安装脚本最多等 90 秒）
pub const HEALTHY_AFTER: Duration = Duration::from_secs(15);

pub struct Updater {
    dir: PathBuf,
    build: String,
    target: Option<Target>,
    inner: Mutex<Inner>,
    notify: Box<dyn Fn() + Send + Sync>,
}

/// 文件都放在配置目录/update 下
pub fn work_dir(dir: &Path) -> PathBuf {
    dir.join("update")
}

impl Updater {
    pub fn new(dir: &Path, build: &str, notify: Box<dyn Fn() + Send + Sync>) -> Arc<Updater> {
        let work = work_dir(dir);
        let last = std::fs::read_to_string(work.join("result.json")).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok());
        let mut tried = HashMap::new();
        if let Some(l) = &last {
            log::info!("上次更新：{l}");
            if let (Some(tag), Some(false), Some(t)) = (l.get("tag").and_then(Value::as_str), l.get("ok").and_then(Value::as_bool), l.get("t").and_then(Value::as_u64)) {
                tried.insert(tag.to_string(), (t, false));
            }
        }
        Arc::new(Updater {
            dir: work,
            build: build.to_string(),
            target: Target::here(),
            inner: Mutex::new(Inner {
                status: Status { build: build.to_string(), phase: Phase::Idle, target: None, done: 0, total: 0, error: None, checked_at: 0, latest: None, last, manual: false },
                ready: None,
                busy: false,
                tried,
            }),
            notify,
        })
    }

    pub fn build(&self) -> &str {
        &self.build
    }

    /// 发布版才自动更新（开发版的标签认不出）
    pub fn can_auto(&self) -> bool {
        parse(&self.build).is_some() && self.target.is_some()
    }

    pub fn status(&self) -> Status {
        let mut s = self.inner.lock().unwrap().status.clone();
        if s.phase == Phase::Downloading {
            if let Some(t) = &s.target {
                s.done = std::fs::metadata(self.dir.join(partial_name(t))).map(|m| m.len()).unwrap_or(0);
            }
        }
        s
    }

    /// 新版起来、跑了一会儿没出事：告诉安装脚本（它在等这个文件）
    pub fn mark_healthy(&self) {
        let _ = std::fs::create_dir_all(&self.dir);
        let _ = std::fs::write(self.dir.join("ok"), &self.build);
    }

    /// 下好了吗；(版本, 是不是手点的)
    pub fn ready(&self) -> Option<(String, bool)> {
        let i = self.inner.lock().unwrap();
        i.ready.as_ref().map(|r| (r.tag.clone(), i.status.manual))
    }

    fn set(&self, f: impl FnOnce(&mut Status)) {
        f(&mut self.inner.lock().unwrap().status);
        (self.notify)();
    }

    /// 自动：要不要去问这一版（失败过的 6 小时内不试、问过的 30 分钟内不重复）
    fn may_try(&self, want: &Want, now: u64) -> bool {
        let i = self.inner.lock().unwrap();
        if i.busy || i.ready.is_some() || i.status.phase == Phase::Installing {
            return false;
        }
        match want {
            Want::Tag(t) => match i.tried.get(t) {
                Some((at, false)) => now.saturating_sub(*at) > RETRY_FAILED_MS,
                Some((at, true)) => now.saturating_sub(*at) > RETRY_FOLLOW_MS,
                None => true,
            },
            _ => true,
        }
    }

    /// 去看 / 去下。manual：手点的（下好马上装；指定版本时旧的也装）。在后台线程做，马上返回
    pub fn check(self: &Arc<Self>, want: Want, manual: bool) -> Result<(), &'static str> {
        let Some(target) = self.target else { return Err("unsupported") };
        if !manual && (!self.can_auto() || !self.may_try(&want, crate::store::now_ms())) {
            return Err("skipped");
        }
        {
            let mut i = self.inner.lock().unwrap();
            if i.status.phase == Phase::Installing {
                return Err("busy");
            }
            if i.busy {
                if manual {
                    i.status.manual = true;
                }
                return Err("busy");
            }
            if let Some(r) = &i.ready {
                // 已经下好了：手点就马上装
                let same = matches!(&want, Want::Tag(t) if *t == r.tag) || !matches!(want, Want::Tag(_));
                if same {
                    if manual {
                        i.status.manual = true;
                    }
                    drop(i);
                    (self.notify)();
                    return Ok(());
                }
            }
            i.busy = true;
            if let Want::Tag(t) = &want {
                i.tried.insert(t.clone(), (crate::store::now_ms(), true));
            }
        }
        self.set(|s| {
            s.phase = Phase::Checking;
            s.error = None;
            s.manual = manual;
        });
        let me = self.clone();
        std::thread::Builder::new()
            .name("update".into())
            .spawn(move || {
                let r = me.run(target, &want, manual);
                let mut i = me.inner.lock().unwrap();
                i.busy = false;
                match r {
                    Ok(Some(ready)) => {
                        log::info!("更新：{} 已下好、校验过，等合适的时候安装", ready.tag);
                        i.status.phase = Phase::Ready;
                        i.status.target = Some(ready.tag.clone());
                        i.ready = Some(ready);
                    }
                    Ok(None) => {
                        i.status.phase = Phase::UpToDate;
                        i.status.target = None;
                    }
                    Err((tag, e)) => {
                        log::warn!("更新失败（{tag:?}）：{e}");
                        // 这一版的包坏了才 6 小时不试；还没编完（noAsset）、连不上这些过一会儿就好，30 分钟后再试
                        if let Some(t) = &tag {
                            let bad = matches!(e.as_str(), "checksum" | "size" | "badJson");
                            i.tried.insert(t.clone(), (crate::store::now_ms(), !bad));
                        }
                        i.status.phase = Phase::Failed;
                        i.status.error = Some(e);
                    }
                }
                drop(i);
                (me.notify)();
            })
            .map(|_| ())
            .map_err(|_| "thread")
    }

    /// 找版本 → 下载 → 校验。Ok(None) = 不用更新
    fn run(&self, target: Target, want: &Want, manual: bool) -> Result<Option<Ready>, (Option<String>, String)> {
        let api = format!("https://api.github.com/repos/{}/releases", repo());
        let rel = match want {
            Want::Latest => match fetch_json(&format!("{api}/latest")) {
                // 还没有标成「最新」的版本：没有要更新的
                Err(e) if e == "notFound" => return Ok(None),
                r => parse_release(&r.map_err(|e| (None, e))?).ok_or((None, "badJson".to_string()))?,
            },
            Want::Tag(t) => parse_release(&fetch_json(&format!("{api}/tags/{t}")).map_err(|e| (Some(t.clone()), e))?).ok_or((Some(t.clone()), "badJson".to_string()))?,
            Want::Preview => {
                let v = fetch_json(&format!("{api}?per_page=30")).map_err(|e| (None, e))?;
                let rels: Vec<Release> = v.as_array().map(|a| a.iter().filter_map(parse_release).collect()).unwrap_or_default();
                best(&rels, target, true).cloned().ok_or((None, "noAsset".to_string()))?
            }
        };
        {
            let mut i = self.inner.lock().unwrap();
            i.status.checked_at = crate::store::now_ms();
            if *want == Want::Latest {
                i.status.latest = Some(rel.tag.clone());
            }
        }
        let tag = rel.tag.clone();
        // 只往新的走；手点指定版本时可以装旧的（退回某一版）
        let explicit = manual && matches!(want, Want::Tag(_));
        if tag == self.build || !(explicit || newer(&tag, &self.build)) {
            return Ok(None);
        }
        let asset = pick(&rel, target).ok_or((Some(tag.clone()), "noAsset".to_string()))?;
        log::info!("更新：{} → {tag}，下载 {}（{} 字节）", self.build, asset.name, asset.size);
        self.set(|s| {
            s.phase = Phase::Downloading;
            s.target = Some(tag.clone());
            s.total = asset.size;
            s.done = 0;
        });
        let file = download(&self.dir, &tag, &asset).map_err(|e| (Some(tag.clone()), e))?;
        Ok(Some(Ready { tag, file }))
    }

    /// 起安装脚本。返回后应用要马上退出（脚本等它退出才动文件；20 秒不退就强制结束）
    pub fn install(&self) -> Result<String, String> {
        // 只起一份安装脚本：拿走下好的包，同时来的第二次调用（手点 + 下载完的通知）拿不到
        let ready = self.inner.lock().unwrap().ready.take().ok_or("notReady")?;
        let check = newer(&ready.tag, &self.build);
        let r = spawn_installer(&self.dir, &ready.file, &ready.tag, check);
        match &r {
            Ok(()) => {
                log::info!("更新：安装脚本已启动（{}），本软件退出", ready.tag);
                self.set(|s| s.phase = Phase::Installing);
            }
            Err(e) => {
                log::warn!("更新：安装脚本起不来：{e}");
                let mut i = self.inner.lock().unwrap();
                i.tried.insert(ready.tag.clone(), (crate::store::now_ms(), false));
                drop(i);
                self.set(|s| {
                    s.phase = Phase::Failed;
                    s.error = Some("install".into());
                });
            }
        }
        r.map(|_| ready.tag)
    }
}

fn partial_name(tag: &str) -> String {
    format!("{}.part", safe(tag))
}

/// 文件名里只留安全的字符
fn safe(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' }).collect()
}

fn curl() -> std::process::Command {
    // Windows 上明确用系统自带的 curl.exe（PowerShell 里的 curl 是别名，这里不经过 PowerShell，但写全了不会找错）
    #[cfg(windows)]
    let mut c = {
        let sys = std::env::var("SystemRoot").map(|r| PathBuf::from(r).join("System32").join("curl.exe")).ok().filter(|p| p.exists());
        std::process::Command::new(sys.unwrap_or_else(|| PathBuf::from("curl.exe")))
    };
    #[cfg(not(windows))]
    let mut c = std::process::Command::new("curl");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c.args(["-fsSL", "--connect-timeout", "15", "--retry", "2", "-H", "User-Agent: ultralinking-updater"]);
    c.stdin(std::process::Stdio::null());
    c
}

fn fetch_json(url: &str) -> Result<Value, String> {
    let out = curl().args(["--max-time", "30", "-H", "Accept: application/vnd.github+json", url]).output().map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        // 404：没有这一版（被清理了）或还没有「最新」版
        return Err(if err.contains("404") { "notFound".into() } else { "offline".into() });
    }
    serde_json::from_slice(&out.stdout).map_err(|_| "badJson".into())
}

/// 下到 update/<标签>.part，校验大小和 SHA-256，改名成安装包原名
fn download(dir: &Path, tag: &str, a: &Asset) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("io: {e}"))?;
    // 只留这一个，以前的安装包、下了一半的都清掉
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.ends_with(".part") || n.ends_with(".exe") || n.ends_with(".tar.gz") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let part = dir.join(partial_name(tag));
    let out = curl().args(["--max-time", "1800", "-o"]).arg(&part).arg(&a.url).output().map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&part);
        return Err("download".into());
    }
    verify(&part, a).inspect_err(|_| {
        let _ = std::fs::remove_file(&part);
    })?;
    let file = dir.join(safe(&a.name));
    std::fs::rename(&part, &file).map_err(|e| format!("io: {e}"))?;
    Ok(file)
}

pub fn verify(file: &Path, a: &Asset) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut f = std::fs::File::open(file).map_err(|e| format!("io: {e}"))?;
    let mut h = Sha256::new();
    let mut n = 0u64;
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let k = f.read(&mut buf).map_err(|e| format!("io: {e}"))?;
        if k == 0 {
            break;
        }
        n += k as u64;
        h.update(&buf[..k]);
    }
    if a.size > 0 && n != a.size {
        return Err("size".into());
    }
    let got: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    match &a.sha256 {
        Some(want) if *want != got => Err("checksum".into()),
        // 老的发布没有 digest：靠 HTTPS 和大小
        _ => Ok(()),
    }
}

/// Windows 的安装脚本（只用 ASCII，Windows PowerShell 5.1 按什么编码读都一样）
pub const WIN_SCRIPT: &str = include_str!("update/install.ps1");
/// Mac 的安装脚本
pub const MAC_SCRIPT: &str = include_str!("update/install.sh");

/// 写出安装脚本并在本软件之外启动它（本软件退出它也继续跑）
fn spawn_installer(dir: &Path, file: &Path, tag: &str, check: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let pid = std::process::id().to_string();
    let check = if check { "1" } else { "0" };
    let _ = std::fs::remove_file(dir.join("result.json"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let script = dir.join("install.ps1");
        std::fs::write(&script, WIN_SCRIPT).map_err(|e| e.to_string())?;
        let mut c = std::process::Command::new("powershell.exe");
        c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-WindowStyle", "Hidden", "-File"])
            .arg(&script)
            .args(["-AppPid", &pid, "-Setup"])
            .arg(file)
            .arg("-Exe")
            .arg(&exe)
            .arg("-Dir")
            .arg(dir)
            .args(["-Tag", tag, "-Check", check])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        // 不跟本程序一起被关：新进程组，能脱离作业对象就脱离
        const NO_WINDOW: u32 = 0x0800_0000;
        const NEW_GROUP: u32 = 0x0000_0200;
        const BREAKAWAY: u32 = 0x0100_0000;
        c.creation_flags(NO_WINDOW | NEW_GROUP | BREAKAWAY);
        if c.spawn().is_err() {
            c.creation_flags(NO_WINDOW | NEW_GROUP);
            c.spawn().map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::process::CommandExt;
        // …/X.app/Contents/MacOS/ultralinking → X.app
        let bundle = exe.ancestors().nth(3).filter(|b| b.extension().is_some_and(|e| e == "app")).ok_or("notBundle")?.to_path_buf();
        let script = dir.join("install.sh");
        std::fs::write(&script, MAC_SCRIPT).map_err(|e| e.to_string())?;
        std::process::Command::new("/bin/bash")
            .arg(&script)
            .arg(&pid)
            .arg(file)
            .arg(&bundle)
            .arg(dir)
            .arg(tag)
            .arg(check)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(|e| e.to_string())?;
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (exe, pid, check, file, tag);
        Err("unsupported".into())
    }
}

/// 给面板：本机版本和更新状态
pub fn status_json(u: &Updater) -> Value {
    json!(u.status())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_order() {
        assert!(newer("v0.1.0-build.226", "v0.1.0-build.225"));
        assert!(!newer("v0.1.0-build.225", "v0.1.0-build.225"));
        assert!(!newer("v0.1.0-build.99", "v0.1.0-build.225"));
        // 正式版比同号 build 版新，比下一号的 build 版旧
        assert!(newer("v0.1.0", "v0.1.0-build.999"));
        assert!(newer("v0.2.0-build.1", "v0.1.0"));
        assert!(newer("v0.1.10", "v0.1.9"));
        // 认不出的不算
        assert!(!newer("dev", "v0.1.0-build.1"));
        assert!(!newer("v0.1.0-build.300", "dev"));
        assert!(!newer("v0.1.0-rc.1", "v0.0.1"));
        assert_eq!(parse("0.1.0-build.7").map(|v| v.build), Some(7));
        assert!(parse("v1.2").is_none());
        assert!(parse("v1.2.3.4").is_none());
    }

    fn rel(tag: &str, pre: bool, names: &[&str]) -> Value {
        json!({
            "tag_name": tag, "draft": false, "prerelease": pre,
            "assets": names.iter().map(|n| json!({ "name": n, "browser_download_url": format!("https://x/{n}"), "size": 10, "digest": "sha256:ABCD" })).collect::<Vec<_>>()
        })
    }

    #[test]
    fn picks_this_computers_installer() {
        let r = parse_release(&rel("v0.1.0-build.226", true, &[
            "UltraLinking.Multi.PC_universal.app.tar.gz",
            "UltraLinking.Multi.PC_0.1.0-build.226_universal.app.tar.gz",
            "UltraLinking.Multi.PC_0.1.0-build.226_universal.dmg",
            "UltraLinking Multi PC_0.1.0_arm64-setup.exe",
            "UltraLinking Multi PC_0.1.0_x64-setup.exe",
        ])).unwrap();
        assert_eq!(pick(&r, Target::WinArm64).unwrap().name, "UltraLinking Multi PC_0.1.0_arm64-setup.exe");
        assert_eq!(pick(&r, Target::WinX64).unwrap().name, "UltraLinking Multi PC_0.1.0_x64-setup.exe");
        assert_eq!(pick(&r, Target::Mac).unwrap().name, "UltraLinking.Multi.PC_0.1.0-build.226_universal.app.tar.gz");
        assert_eq!(pick(&r, Target::Mac).unwrap().sha256.as_deref(), Some("abcd"));
        assert!(r.prerelease);
    }

    #[test]
    fn best_skips_drafts_missing_assets_and_previews() {
        let mut d = rel("v0.1.0-build.230", true, &["a_x64-setup.exe"]);
        d["draft"] = json!(true);
        let rels: Vec<Release> = [
            rel("v0.1.0-build.226", true, &["a_x64-setup.exe", "a_arm64-setup.exe"]),
            rel("v0.1.0-build.228", true, &["a_x64-setup.exe"]), // 这一版 ARM64 没编出来
            d,
            rel("v0.1.0-build.200", false, &["a_x64-setup.exe", "a_arm64-setup.exe"]),
        ].iter().filter_map(parse_release).collect();
        assert_eq!(best(&rels, Target::WinX64, true).unwrap().tag, "v0.1.0-build.228");
        assert_eq!(best(&rels, Target::WinArm64, true).unwrap().tag, "v0.1.0-build.226");
        assert_eq!(best(&rels, Target::WinX64, false).unwrap().tag, "v0.1.0-build.200");
        assert!(best(&rels, Target::Mac, true).is_none());
    }

    #[test]
    fn want_from_arg() {
        assert_eq!(Want::from_arg(""), Want::Latest);
        assert_eq!(Want::from_arg("preview"), Want::Preview);
        assert_eq!(Want::from_arg("build.230"), Want::Tag("v0.1.0-build.230".into()));
        assert_eq!(Want::from_arg("v0.2.0"), Want::Tag("v0.2.0".into()));
    }

    #[test]
    fn verify_checks_size_and_hash() {
        let d = std::env::temp_dir().join(format!("ul-verify-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("x");
        std::fs::write(&f, b"hello").unwrap();
        let good = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        let a = |size, sha: Option<&str>| Asset { name: "x".into(), url: String::new(), size, sha256: sha.map(str::to_string) };
        assert!(verify(&f, &a(5, Some(good))).is_ok());
        assert!(verify(&f, &a(5, None)).is_ok());
        assert_eq!(verify(&f, &a(6, Some(good))), Err("size".into()));
        assert_eq!(verify(&f, &a(5, Some("00"))), Err("checksum".into()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn failed_version_is_not_retried_automatically_for_a_while() {
        let d = std::env::temp_dir().join(format!("ul-upd-{}", std::process::id()));
        let u = Updater::new(&d, "v0.1.0-build.225", Box::new(|| {}));
        let now = crate::store::now_ms();
        let t = Want::Tag("v0.1.0-build.226".into());
        assert!(u.may_try(&t, now));
        u.inner.lock().unwrap().tried.insert("v0.1.0-build.226".into(), (now, false));
        assert!(!u.may_try(&t, now + 60_000));
        assert!(u.may_try(&t, now + RETRY_FAILED_MS + 1));
        u.inner.lock().unwrap().tried.insert("v0.1.0-build.226".into(), (now, true));
        assert!(!u.may_try(&t, now + 60_000));
        assert!(u.may_try(&t, now + RETRY_FOLLOW_MS + 1));
        // 「最新」每次都能问（间隔由调用方控制）
        assert!(u.may_try(&Want::Latest, now));
    }

    #[test]
    fn failed_result_from_last_run_blocks_that_version() {
        let d = std::env::temp_dir().join(format!("ul-upd2-{}", std::process::id()));
        std::fs::create_dir_all(work_dir(&d)).unwrap();
        let now = crate::store::now_ms();
        std::fs::write(work_dir(&d).join("result.json"), json!({ "tag": "v0.1.0-build.226", "ok": false, "reason": "noHealth", "t": now }).to_string()).unwrap();
        let u = Updater::new(&d, "v0.1.0-build.225", Box::new(|| {}));
        assert!(!u.may_try(&Want::Tag("v0.1.0-build.226".into()), now + 1000));
        assert_eq!(u.status().last.unwrap()["reason"], "noHealth");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 真的去 GitHub：找 build.225、下 Windows x64 安装包、按 digest 校验（cargo test -- --ignored real_github）
    #[test]
    #[ignore]
    fn real_github_download_and_verify() {
        let v = fetch_json(&format!("https://api.github.com/repos/{}/releases/tags/v0.1.0-build.225", repo())).unwrap();
        let r = parse_release(&v).unwrap();
        let a = pick(&r, Target::WinX64).unwrap();
        assert!(a.sha256.is_some());
        let d = std::env::temp_dir().join(format!("ul-dl-{}", std::process::id()));
        let f = download(&d, &r.tag, &a).unwrap();
        assert_eq!(std::fs::metadata(&f).unwrap().len(), a.size);
        // 改一个字节：校验不过
        let mut b = std::fs::read(&f).unwrap();
        b[100] ^= 1;
        std::fs::write(&f, b).unwrap();
        assert_eq!(verify(&f, &a), Err("checksum".into()));
        assert_eq!(fetch_json(&format!("https://api.github.com/repos/{}/releases/tags/v0.1.0-build.1", repo())).unwrap_err(), "notFound");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn installer_starts_only_once_per_download() {
        let d = std::env::temp_dir().join(format!("ul-upd4-{}", std::process::id()));
        let u = Updater::new(&d, "v0.1.0-build.225", Box::new(|| {}));
        u.inner.lock().unwrap().ready = Some(Ready { tag: "v0.1.0-build.226".into(), file: d.join("x") });
        // 第一次拿走下好的包（这台测试机上起不了脚本也算拿走了）；同时来的第二次拿不到
        let _ = u.install();
        assert_eq!(u.install(), Err("notReady".to_string()));
        assert!(u.ready().is_none());
    }

    #[test]
    fn dev_build_does_not_update_itself() {
        let d = std::env::temp_dir().join(format!("ul-upd3-{}", std::process::id()));
        let u = Updater::new(&d, "dev", Box::new(|| {}));
        assert!(!u.can_auto());
        assert_eq!(u.check(Want::Latest, false), Err(if Target::here().is_some() { "skipped" } else { "unsupported" }));
    }
}
