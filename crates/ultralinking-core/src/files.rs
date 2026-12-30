//! 拖放传文件：发出的一方登记「这次拖放里有哪些文件」，收的一方另开一条加密数据连接按编号去取。
//!
//! - 只给登记过的文件：对方拿到的只是编号，读不到别的路径；连上来的必须是配对过的电脑。
//! - 数据连接和键鼠那条连接分开（同样是 TCP + Noise），大文件不会让键鼠排队。
//! - 续传：没传完的部分按文件指纹（来源、路径、大小、修改时间）存在 transfers/ 里，
//!   断线会自动重连接着传；同一个文件以后再拖一次，也从上次断的地方接着传。
//! - 收到的文件先放在 drops/<编号>/ 里，系统拖放把它们交给松手处的程序（Finder、资源管理器、聊天窗口……），
//!   放了一天的自动清掉。

use crate::net::{self, Wire};
use crate::proto::{DragOffer, FileItem, Msg};
use crate::store::{device_id, hex};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

/// 一次最多拖多少项（文件夹展开后）
const MAX_ITEMS: usize = 20_000;
/// 每块数据多大
const CHUNK: usize = 256 * 1024;
/// 登记的拖放多久以后作废
const OFFER_TTL: Duration = Duration::from_secs(24 * 3600);
/// 断线后最多等多久还连不上就算失败
const RETRY_FOR: Duration = Duration::from_secs(60);
/// 发送方的系统在等人点「允许」读文件（macOS 桌面/文稿/下载文件夹）：多等一会儿
const PERMISSION_WAIT: Duration = Duration::from_secs(180);
/// 打开文件超过这么久还没回来，就当是系统在弹授权框
const OPEN_STALL: Duration = Duration::from_millis(1500);

/// 传输的状态（线上 XferState.state）
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum State {
    /// 正在取
    Receiving = 0,
    /// 断线了，正在重连
    Retrying = 1,
    /// 全部收到
    Done = 2,
    Failed = 3,
    Cancelled = 4,
    /// 放下去了（系统拖放已经交给松手处的程序）
    Dropped = 5,
}

impl State {
    pub fn from_u8(v: u8) -> State {
        match v {
            1 => State::Retrying,
            2 => State::Done,
            3 => State::Failed,
            4 => State::Cancelled,
            5 => State::Dropped,
            _ => State::Receiving,
        }
    }
    pub fn finished(self) -> bool {
        matches!(self, State::Done | State::Failed | State::Cancelled | State::Dropped)
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Offered {
    paths: Vec<PathBuf>,
    items: Vec<FileItem>,
    /// 登记的时刻（Unix 毫秒）
    at: u64,
}

impl Offered {
    fn fresh(&self) -> bool {
        now_ms().saturating_sub(self.at) < OFFER_TTL.as_millis() as u64
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// 本机登记出去的拖放，和数据连接共用
pub struct Registry {
    offers: Mutex<HashMap<u64, Offered>>,
    /// 配对过的电脑（数据连接只接受它们）
    trusted: RwLock<HashSet<String>>,
    /// 本机发出去的字节（诊断）
    pub sent: AtomicU64,
    /// 正卡在系统授权框上的文件（不重复开线程去等）
    opening: Arc<Mutex<HashSet<PathBuf>>>,
    /// 登记的清单存在这里：传到一半软件重启了（更新、崩溃），对方重连后还能接着取
    file: Option<PathBuf>,
    /// 上次有电脑来取文件的时刻（Unix 毫秒）
    active: AtomicU64,
}

/// 清单里存盘的最多几份、一份最多几项（拖一个大文件夹时不值得每次写几 MB）
const KEEP_OFFERS: usize = 8;
const KEEP_ITEMS: usize = 2_000;

impl Registry {
    pub fn new() -> Arc<Registry> {
        Self::with(None)
    }

    /// 接着用上次运行登记的清单
    pub fn open(dir: &Path) -> Arc<Registry> {
        Self::with(Some(dir.join("offers.json")))
    }

    fn with(file: Option<PathBuf>) -> Arc<Registry> {
        let mut offers: HashMap<u64, Offered> = file.as_ref().and_then(|f| std::fs::read(f).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        offers.retain(|_, v| v.fresh());
        Arc::new(Registry {
            offers: Mutex::new(offers),
            trusted: RwLock::new(HashSet::new()),
            sent: AtomicU64::new(0),
            opening: Arc::new(Mutex::new(HashSet::new())),
            file,
            active: AtomicU64::new(0),
        })
    }

    /// 最近几秒有电脑正从本机取文件（这时别重启安装更新）
    pub fn sending(&self) -> bool {
        now_ms().saturating_sub(self.active.load(Ordering::Relaxed)) < 10_000
    }

    fn touch(&self) {
        self.active.store(now_ms(), Ordering::Relaxed);
    }

    fn save(&self, offers: &HashMap<u64, Offered>) {
        let Some(f) = &self.file else { return };
        let mut v: Vec<_> = offers.iter().filter(|(_, o)| o.items.len() <= KEEP_ITEMS).collect();
        v.sort_by_key(|(_, o)| std::cmp::Reverse(o.at));
        v.truncate(KEEP_OFFERS);
        let keep: HashMap<_, _> = v.into_iter().collect();
        let tmp = f.with_extension("tmp");
        let done = serde_json::to_vec(&keep).ok().and_then(|b| std::fs::write(&tmp, b).ok()).and_then(|_| std::fs::rename(&tmp, f).ok());
        if done.is_none() {
            log::warn!("拖放清单没存下来（软件重启后这次拖放接不上）");
        }
    }

    pub fn set_trusted(&self, ids: impl IntoIterator<Item = String>) {
        *self.trusted.write().unwrap() = ids.into_iter().collect();
    }

    fn trusts(&self, id: &str) -> bool {
        self.trusted.read().unwrap().contains(id)
    }

    /// 登记本机这几项（文件或文件夹），返回发给别人的清单
    pub fn offer(&self, me: &str, tops: &[PathBuf]) -> Result<DragOffer, String> {
        let mut paths = Vec::new();
        let mut items = Vec::new();
        for top in tops {
            let name = top.file_name().map(|n| n.to_string_lossy().to_string()).ok_or("noName")?;
            walk(me, top, &name, &mut paths, &mut items)?;
        }
        if items.is_empty() {
            return Err("empty".into());
        }
        preflight(&paths);
        let id = rand_u64();
        let mut o = self.offers.lock().unwrap();
        o.retain(|_, v| v.fresh());
        o.insert(id, Offered { paths, items: items.clone(), at: now_ms() });
        self.save(&o);
        Ok(DragOffer { id, src: me.to_string(), port: 0, items })
    }

    /// 本机自己登记的那几项的原路径（拖回本机时直接用原文件，不用传）
    pub fn local_tops(&self, offer: &DragOffer) -> Option<Vec<PathBuf>> {
        let o = self.offers.lock().unwrap();
        let v = o.get(&offer.id)?;
        Some(offer.tops().into_iter().filter_map(|i| v.paths.get(i).cloned()).collect())
    }

    fn lookup(&self, id: u64, idx: u32) -> Option<(PathBuf, FileItem)> {
        let o = self.offers.lock().unwrap();
        let v = o.get(&id)?;
        Some((v.paths.get(idx as usize)?.clone(), v.items.get(idx as usize)?.clone()))
    }
}

fn rand_u64() -> u64 {
    let mut b = [0u8; 8];
    let _ = getrandom::getrandom(&mut b);
    u64::from_le_bytes(b) & ((1 << 53) - 1) // 界面里用 JS 数字也不丢精度
}

fn mtime(m: &std::fs::Metadata) -> u64 {
    m.modified().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn fingerprint(me: &str, path: &Path, size: u64, mtime: u64) -> String {
    let mut h = Sha256::new();
    h.update(me.as_bytes());
    h.update(path.to_string_lossy().as_bytes());
    h.update(size.to_le_bytes());
    h.update(mtime.to_le_bytes());
    hex(&h.finalize()[..12])
}

/// 这几项此刻的指纹（路径、大小、修改时间，文件夹里的也算）；没有文件或读不到返回 None
pub fn identity(me: &str, tops: &[PathBuf]) -> Option<u64> {
    let (mut paths, mut items) = (Vec::new(), Vec::new());
    for top in tops {
        walk(me, top, &top.file_name()?.to_string_lossy(), &mut paths, &mut items).ok()?;
    }
    if items.is_empty() {
        return None;
    }
    let mut h = Sha256::new();
    for (p, it) in paths.iter().zip(&items) {
        h.update(p.to_string_lossy().as_bytes());
        h.update([0]);
        h.update(it.fid.as_bytes());
    }
    Some(u64::from_le_bytes(h.finalize()[..8].try_into().unwrap()))
}

fn walk(me: &str, path: &Path, rel: &str, paths: &mut Vec<PathBuf>, items: &mut Vec<FileItem>) -> Result<(), String> {
    if items.len() >= MAX_ITEMS {
        return Err("tooMany".into());
    }
    // 不跟随符号链接（指向别处的文件夹可能很大，也可能绕回来）
    let m = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    let m = if m.file_type().is_symlink() { std::fs::metadata(path).map_err(|e| e.to_string())? } else { m };
    if m.is_dir() {
        paths.push(path.to_path_buf());
        items.push(FileItem { rel: rel.to_string(), size: 0, dir: true, fid: String::new() });
        let mut kids: Vec<_> = std::fs::read_dir(path).map_err(|e| e.to_string())?.filter_map(|e| e.ok()).collect();
        kids.sort_by_key(|e| e.file_name());
        for k in kids {
            let name = k.file_name().to_string_lossy().to_string();
            if k.file_type().map(|t| t.is_symlink()).unwrap_or(false) && k.path().is_dir() {
                continue;
            }
            walk(me, &k.path(), &format!("{rel}/{name}"), paths, items)?;
        }
    } else if m.is_file() {
        let (size, t) = (m.len(), mtime(&m));
        paths.push(path.to_path_buf());
        items.push(FileItem { rel: rel.to_string(), size, dir: false, fid: fingerprint(me, path, size, t) });
    }
    Ok(())
}

/// 文件名里不能出现的东西（防止对方用 ../ 之类写到收件夹外面去）
fn safe_rel(rel: &str) -> Option<PathBuf> {
    let mut p = PathBuf::new();
    for part in rel.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.contains(['\\', ':', '\0']) {
            return None;
        }
        p.push(part);
    }
    Some(p)
}

// —— 发文件的一方：数据连接 ——

/// 数据连接上第一条消息是 FileGet：一直服务到对方关掉连接
/// macOS 读桌面、文稿、下载里的文件要先过系统授权框。拖起来那一刻就去打开一下，
/// 框在人还在这台电脑前时就弹出来，不用等对方来要的时候才卡住。
fn preflight(paths: &[PathBuf]) {
    if !cfg!(target_os = "macos") {
        return;
    }
    let first: Vec<PathBuf> = paths.iter().filter(|p| p.is_file()).take(1).cloned().collect();
    if first.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        for p in first {
            let _ = std::fs::File::open(&p);
        }
    });
}

pub async fn serve(reg: Arc<Registry>, peer: String, mut r: net::LinkReader, mut w: net::LinkWriter, first: Msg) {
    if !reg.trusts(&peer) {
        let _ = w.send(&Msg::FileErr { reason: "notPaired".into() }).await;
        return;
    }
    let mut next = Some(first);
    loop {
        let m = match next.take() {
            Some(m) => m,
            None => match r.recv().await {
                Ok(m) => m,
                Err(_) => return,
            },
        };
        let Msg::FileGet { id, idx, offset } = m else { return };
        reg.touch();
        let Some((path, item)) = reg.lookup(id, idx) else {
            let _ = w.send(&Msg::FileErr { reason: "notFound".into() }).await;
            return;
        };
        if let Err(e) = send_file(&reg, &mut w, &path, &item, offset).await {
            log::info!("发 {} 给 {peer} 停了：{e}", path.display());
            return;
        }
    }
}

async fn send_file(reg: &Registry, w: &mut net::LinkWriter, path: &Path, item: &FileItem, offset: u64) -> Result<(), String> {
    let p = path.to_path_buf();
    let meta = tokio::task::spawn_blocking(move || std::fs::metadata(&p)).await.map_err(|e| e.to_string())?;
    let changed = match &meta {
        Ok(m) => m.len() != item.size,
        Err(_) => true,
    };
    if changed || offset > item.size {
        w.send(&Msg::FileErr { reason: "changed".into() }).await?;
        return Err("changed".into());
    }
    // 先打开文件再回 FileHead：macOS 可能卡在「允许读取桌面文件」的系统框上，
    // 这时告诉对方在等授权（对方会一直重试，界面上提示去这台电脑点允许），而不是让它干等到超时
    if reg.opening.lock().unwrap().contains(path) {
        w.send(&Msg::FileErr { reason: "permission".into() }).await?;
        return Err("permission".into());
    }
    let (otx, orx) = tokio::sync::oneshot::channel::<std::io::Result<std::fs::File>>();
    let p = path.to_path_buf();
    let opening = reg.opening.clone();
    std::thread::spawn(move || {
        let f = std::fs::File::open(&p);
        opening.lock().unwrap().remove(&p);
        let _ = otx.send(f);
    });
    let mut orx = orx;
    let f = match tokio::time::timeout(OPEN_STALL, &mut orx).await {
        Ok(Ok(Ok(f))) => f,
        Ok(Ok(Err(e))) => {
            let reason = if e.kind() == std::io::ErrorKind::PermissionDenied { "permissionDenied" } else { "notFound" };
            w.send(&Msg::FileErr { reason: reason.into() }).await?;
            return Err(e.to_string());
        }
        Ok(Err(_)) => return Err("open".into()),
        Err(_) => {
            // 还卡着：记下来，后面的请求直接回「在等授权」；那个线程等人点完自己会走
            {
                let mut o = reg.opening.lock().unwrap();
                o.insert(path.to_path_buf());
            }
            // 刚好在这一瞬间打开了的话，别把它留在名单里
            if let Ok(Ok(_)) = orx.try_recv() {
                reg.opening.lock().unwrap().remove(path);
            }
            w.send(&Msg::FileErr { reason: "permission".into() }).await?;
            return Err("permission".into());
        }
    };
    w.send(&Msg::FileHead { size: item.size }).await?;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<std::io::Result<Vec<u8>>>(4);
    let size = item.size;
    // 读盘放在单独的线程里，不占网络线程
    std::thread::spawn(move || {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = f;
        if let Err(e) = f.seek(SeekFrom::Start(offset)) {
            return drop(tx.blocking_send(Err(e)));
        }
        let mut left = size - offset;
        while left > 0 {
            let mut buf = vec![0u8; CHUNK.min(left as usize)];
            match f.read_exact(&mut buf) {
                Ok(()) => {
                    left -= buf.len() as u64;
                    if tx.blocking_send(Ok(buf)).is_err() {
                        return;
                    }
                }
                Err(e) => return drop(tx.blocking_send(Err(e))),
            }
        }
    });
    while let Some(chunk) = rx.recv().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        let n = chunk.len() as u64;
        w.send(&Msg::FileData(chunk)).await?;
        reg.sent.fetch_add(n, Ordering::Relaxed);
        reg.touch();
    }
    Ok(())
}

// —— 收文件的一方 ——

/// 下载的进度，交给引擎
#[derive(Debug, Clone)]
pub struct Progress {
    pub id: u64,
    pub done: u64,
    pub total: u64,
    pub state: State,
    pub reason: String,
}

/// 正在下载的一次拖放。丢掉它不会停下载，要调 cancel
pub struct Download {
    pub id: u64,
    cancel: Arc<AtomicBool>,
    task: tokio::task::AbortHandle,
}

impl Download {
    /// 停下来。任务当场中止，不会再报进度：要不要收尾、通知界面由调用的一方负责
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
        self.task.abort();
    }
}

/// 收件夹：drops/<编号>/。在里面先把要拖的那几项建好（空文件、文件夹），系统拖放现在就能开始，
/// 文件到齐了才松手放下
pub fn stage(dir: &Path, offer: &DragOffer) -> Result<Vec<PathBuf>, String> {
    let root = dir.join("drops").join(offer.id.to_string());
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let mut tops = Vec::new();
    for (n, it) in offer.items.iter().enumerate() {
        let rel = safe_rel(&it.rel).ok_or("badName")?;
        let p = root.join(&rel);
        if it.dir {
            std::fs::create_dir_all(&p).map_err(|e| e.to_string())?;
        } else if !p.exists() {
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::File::create(&p).map_err(|e| e.to_string())?;
        }
        if offer.tops().contains(&n) {
            tops.push(p);
        }
    }
    Ok(tops)
}

/// 开始从 addrs（offer.src 那台）取文件
pub fn download(dir: &Path, private: Arc<Vec<u8>>, offer: DragOffer, addrs: Vec<SocketAddr>, progress: impl Fn(Progress) + Send + Sync + 'static) -> Download {
    let cancel = Arc::new(AtomicBool::new(false));
    let c2 = cancel.clone();
    let dir = dir.to_path_buf();
    let id = offer.id;
    let task = tokio::spawn(async move {
        let total = offer.total();
        let report = |done: u64, state: State, reason: &str| progress(Progress { id, done, total, state, reason: reason.into() });
        match fetch_all(&dir, &private, &offer, &addrs, &c2, &report).await {
            Ok(()) => report(total, State::Done, ""),
            Err(_) if c2.load(Ordering::Acquire) => report(0, State::Cancelled, ""),
            Err(e) => {
                log::warn!("取文件失败：{e}");
                report(0, State::Failed, &e)
            }
        }
    });
    Download { id, cancel, task: task.abort_handle() }
}

async fn fetch_all(dir: &Path, private: &[u8], offer: &DragOffer, addrs: &[SocketAddr], cancel: &AtomicBool, report: &(dyn Fn(u64, State, &str) + Send + Sync)) -> Result<(), String> {
    let root = dir.join("drops").join(offer.id.to_string());
    let cache = dir.join("transfers");
    std::fs::create_dir_all(&cache).map_err(|e| e.to_string())?;
    let mut done_before = 0u64;
    let mut conn: Option<(net::LinkReader, net::LinkWriter)> = None;
    let mut last_report = Instant::now();
    for (idx, it) in offer.items.iter().enumerate() {
        if it.dir {
            continue;
        }
        let rel = safe_rel(&it.rel).ok_or("badName")?;
        let dest = root.join(&rel);
        if it.size == 0 {
            // 空文件：占位的那个就是它
            if !dest.exists() {
                std::fs::File::create(&dest).map_err(|e| e.to_string())?;
            }
            continue;
        }
        let part = cache.join(format!("{}.part", it.fid));
        let mut stalled_since: Option<Instant> = None;
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err("cancelled".into());
            }
            let have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
            if have > it.size {
                let _ = std::fs::remove_file(&part);
                continue;
            }
            if have == it.size {
                break;
            }
            if conn.is_none() {
                match open(private, &offer.src, addrs).await {
                    Ok(c) => conn = Some(c),
                    Err(e) => {
                        let since = *stalled_since.get_or_insert_with(Instant::now);
                        if since.elapsed() > RETRY_FOR {
                            return Err(e);
                        }
                        report(done_before + have, State::Retrying, &e);
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                }
            }
            let (r, w) = conn.as_mut().unwrap();
            let res = fetch_one(r, w, offer.id, idx as u32, have, it.size, &part, cancel, &mut |n| {
                if last_report.elapsed() > Duration::from_millis(150) {
                    last_report = Instant::now();
                    report(done_before + n, State::Receiving, "");
                }
            })
            .await;
            match res {
                Ok(()) => {}
                Err(Fetch::Fatal(e)) => return Err(e),
                Err(Fetch::Wait(e)) => {
                    conn = None;
                    let since = *stalled_since.get_or_insert_with(Instant::now);
                    if since.elapsed() > PERMISSION_WAIT {
                        return Err(e);
                    }
                    report(done_before + have, State::Retrying, &e);
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
                Err(Fetch::Net(e)) => {
                    conn = None;
                    let since = *stalled_since.get_or_insert_with(Instant::now);
                    if since.elapsed() > RETRY_FOR {
                        return Err(e);
                    }
                    report(done_before + have, State::Retrying, &e);
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    continue;
                }
            }
            stalled_since = None;
        }
        // 收齐了：换掉收件夹里那个占位的空文件（同一个盘里改名，瞬间完成）
        if let Some(parent) = dest.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if std::fs::rename(&part, &dest).is_err() {
            std::fs::copy(&part, &dest).map_err(|e| e.to_string())?;
            let _ = std::fs::remove_file(&part);
        }
        done_before += it.size;
        report(done_before, State::Receiving, "");
    }
    Ok(())
}

enum Fetch {
    /// 连接断了：重连接着传
    Net(String),
    /// 对方在等人点系统授权：多等一会儿再要
    Wait(String),
    /// 对方说不行（文件变了、拖放过期）
    Fatal(String),
}

async fn open(private: &[u8], src: &str, addrs: &[SocketAddr]) -> Result<(net::LinkReader, net::LinkWriter), String> {
    let mut last = "unreachable".to_string();
    for a in addrs {
        let s = match tokio::time::timeout(Duration::from_millis(1500), tokio::net::TcpStream::connect(a)).await {
            Ok(Ok(s)) => s,
            _ => continue,
        };
        match net::handshake(Wire::Tcp(s), private, true).await {
            Ok(link) => {
                if device_id(&link.remote_static) != src {
                    last = "wrongPeer".into();
                    continue;
                }
                let (mut r, w) = (link.reader, link.writer);
                // 对方先发它的 Hello（和普通连接一样），这里不需要
                match tokio::time::timeout(Duration::from_secs(3), r.recv()).await {
                    Ok(Ok(Msg::Hello { .. })) => return Ok((r, w)),
                    _ => last = "noHello".into(),
                }
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

#[allow(clippy::too_many_arguments)]
async fn fetch_one(r: &mut net::LinkReader, w: &mut net::LinkWriter, id: u64, idx: u32, have: u64, size: u64, part: &Path, cancel: &AtomicBool, tick: &mut (dyn FnMut(u64) + Send)) -> Result<(), Fetch> {
    w.send(&Msg::FileGet { id, idx, offset: have }).await.map_err(Fetch::Net)?;
    match tokio::time::timeout(Duration::from_secs(10), r.recv()).await {
        Ok(Ok(Msg::FileHead { size: s })) if s == size => {}
        Ok(Ok(Msg::FileHead { .. })) => return Err(Fetch::Fatal("changed".into())),
        Ok(Ok(Msg::FileErr { reason })) if reason == "permission" => return Err(Fetch::Wait(reason)),
        Ok(Ok(Msg::FileErr { reason })) => return Err(Fetch::Fatal(reason)),
        Ok(Ok(_)) => return Err(Fetch::Fatal("protocol".into())),
        Ok(Err(e)) => return Err(Fetch::Net(e)),
        Err(_) => return Err(Fetch::Net("timeout".into())),
    }
    // 按位置写，不用追加：同一个文件可能刚被取消又重新取（两份下载短暂重叠），追加会把同一块写两遍、文件就坏了
    let mut f = tokio::fs::OpenOptions::new().create(true).write(true).truncate(false).open(part).await.map_err(|e| Fetch::Fatal(e.to_string()))?;
    f.seek(std::io::SeekFrom::Start(have)).await.map_err(|e| Fetch::Fatal(e.to_string()))?;
    let mut got = have;
    while got < size {
        if cancel.load(Ordering::Acquire) {
            let _ = f.flush().await;
            return Err(Fetch::Fatal("cancelled".into()));
        }
        let m = match tokio::time::timeout(Duration::from_secs(15), r.recv()).await {
            Ok(Ok(m)) => m,
            Ok(Err(e)) => {
                let _ = f.flush().await;
                return Err(Fetch::Net(e));
            }
            Err(_) => {
                let _ = f.flush().await;
                return Err(Fetch::Net("timeout".into()));
            }
        };
        match m {
            Msg::FileData(b) => {
                if got + b.len() as u64 > size {
                    return Err(Fetch::Fatal("tooLong".into()));
                }
                f.write_all(&b).await.map_err(|e| Fetch::Fatal(e.to_string()))?;
                got += b.len() as u64;
                tick(got);
            }
            Msg::FileErr { reason } => return Err(Fetch::Fatal(reason)),
            _ => return Err(Fetch::Fatal("protocol".into())),
        }
    }
    f.flush().await.map_err(|e| Fetch::Fatal(e.to_string()))?;
    Ok(())
}

/// 启动时清理：一天前的收件夹，七天没动过的半截文件
pub fn cleanup(dir: &Path) {
    let old = |p: &Path, age: Duration| {
        std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|e| e > age)
    };
    if let Ok(rd) = std::fs::read_dir(dir.join("drops")) {
        for e in rd.flatten() {
            if old(&e.path(), OFFER_TTL) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
    if let Ok(rd) = std::fs::read_dir(dir.join("transfers")) {
        for e in rd.flatten() {
            if old(&e.path(), Duration::from_secs(7 * 24 * 3600)) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_escape_the_drop_folder() {
        assert!(safe_rel("a/b.txt").is_some());
        assert!(safe_rel("../x").is_none());
        assert!(safe_rel("a/../../x").is_none());
        assert!(safe_rel("/etc/passwd").is_none());
        assert!(safe_rel("C:\\x").is_none());
        assert!(safe_rel("a\\..\\x").is_none());
    }

    #[test]
    fn offer_lists_folders_and_sizes() {
        let d = std::env::temp_dir().join(format!("ul-offer-{}", rand_u64()));
        std::fs::create_dir_all(d.join("Folder/sub")).unwrap();
        std::fs::write(d.join("Folder/a.txt"), b"hello").unwrap();
        std::fs::write(d.join("Folder/sub/b.bin"), vec![7u8; 1000]).unwrap();
        std::fs::write(d.join("one.txt"), b"x").unwrap();
        let reg = Registry::new();
        let o = reg.offer("me", &[d.join("Folder"), d.join("one.txt")]).unwrap();
        let rels: Vec<_> = o.items.iter().map(|i| (i.rel.as_str(), i.dir, i.size)).collect();
        assert_eq!(rels, vec![("Folder", true, 0), ("Folder/a.txt", false, 5), ("Folder/sub", true, 0), ("Folder/sub/b.bin", false, 1000), ("one.txt", false, 1)]);
        assert_eq!(o.total(), 1006);
        assert_eq!(o.tops(), vec![0, 4]);
        assert_eq!(reg.local_tops(&o).unwrap(), vec![d.join("Folder"), d.join("one.txt")]);
        let staged = stage(&d.join("recv"), &o).unwrap();
        assert!(staged[0].is_dir() && staged[1].is_file());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 真的走一遍：加密数据连接、按编号取、断点续传、取完换掉占位文件
    #[tokio::test]
    async fn download_over_an_encrypted_link_and_resume() {
        let d = std::env::temp_dir().join(format!("ul-dl-{}", rand_u64()));
        let src = d.join("src");
        std::fs::create_dir_all(src.join("Folder")).unwrap();
        let big: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
        std::fs::write(src.join("Folder/big.bin"), &big).unwrap();
        std::fs::write(src.join("Folder/empty.txt"), b"").unwrap();
        std::fs::write(src.join("note.txt"), b"hello").unwrap();
        let (spriv, spub) = net::generate_keypair();
        let (cpriv, cpub) = net::generate_keypair();
        let (sid, cid) = (device_id(&spub), device_id(&cpub));
        let reg = Registry::new();
        reg.set_trusted([cid.clone()]);
        let offer = reg.offer(&sid, &[src.join("Folder"), src.join("note.txt")]).unwrap();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let (reg2, spriv2) = (reg.clone(), spriv.clone());
        tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                let (reg, spriv) = (reg2.clone(), spriv2.clone());
                tokio::spawn(async move {
                    let link = net::handshake(Wire::Tcp(s), &spriv, false).await.unwrap();
                    let peer = device_id(&link.remote_static);
                    let (mut r, mut w) = (link.reader, link.writer);
                    w.send(&Msg::Hello { id: "x".into(), name: "x".into(), os: "x".into(), displays: vec![], version: 9, pair: false }).await.unwrap();
                    let first = r.recv().await.unwrap();
                    serve(reg, peer, r, w, first).await;
                });
            }
        });
        // 上次传了一半（续传）：先放好前 1 MB
        let recv = d.join("recv");
        let fid = &offer.items.iter().find(|i| i.rel == "Folder/big.bin").unwrap().fid;
        std::fs::create_dir_all(recv.join("transfers")).unwrap();
        std::fs::write(recv.join("transfers").join(format!("{fid}.part")), &big[..1_000_000]).unwrap();
        let tops = stage(&recv, &offer).unwrap();
        assert_eq!(std::fs::metadata(&tops[1]).unwrap().len(), 0, "占位文件");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let _dl = download(&recv, Arc::new(cpriv), offer.clone(), vec![addr], move |p| {
            let _ = tx.send(p);
        });
        let mut last = None;
        while let Some(p) = rx.recv().await {
            if p.state.finished() {
                last = Some(p);
                break;
            }
        }
        let p = last.unwrap();
        assert_eq!(p.state, State::Done, "{}", p.reason);
        let root = recv.join("drops").join(offer.id.to_string());
        assert_eq!(std::fs::read(root.join("Folder/big.bin")).unwrap(), big);
        assert_eq!(std::fs::read(root.join("note.txt")).unwrap(), b"hello");
        assert!(root.join("Folder/empty.txt").exists());
        // 续传：只发了后 2 MB
        assert_eq!(reg.sent.load(Ordering::Relaxed), 2_000_005);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 传到一半软件重启（更新、崩溃）：登记过的清单还在，对方接着取得到
    #[test]
    fn offers_survive_a_restart() {
        let d = std::env::temp_dir().join(format!("ul-keep-{}", rand_u64()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.txt"), b"hello").unwrap();
        let o = Registry::open(&d).offer("me", &[d.join("a.txt")]).unwrap();
        let again = Registry::open(&d);
        let (p, item) = again.lookup(o.id, 0).expect("重启后还认得");
        assert_eq!((p, item.size), (d.join("a.txt"), 5));
        assert!(!again.sending());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 没配对的电脑、不认识的编号都取不到
    #[tokio::test]
    async fn strangers_and_unknown_ids_get_nothing() {
        let reg = Registry::new();
        let d = std::env::temp_dir().join(format!("ul-x-{}", rand_u64()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.txt"), b"secret").unwrap();
        let o = reg.offer("me", &[d.join("a.txt")]).unwrap();
        assert!(reg.lookup(o.id, 0).is_some());
        assert!(reg.lookup(o.id + 1, 0).is_none());
        assert!(reg.lookup(o.id, 5).is_none());
        assert!(!reg.trusts("stranger"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
