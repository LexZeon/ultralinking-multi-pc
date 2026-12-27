//! 引擎里剪贴板和跨电脑截屏那一部分。
//!
//! 剪贴板跟着人走，规则两条：
//! 1. 键鼠（推边、热键、地图总览直接操控、总览大图上「操作」）交给哪台，本机剪贴板就在那一刻送过去。
//! 2. 控制方手里永远是最新的：一台电脑正被别的电脑操作（键鼠或只有键盘）时，它的剪贴板一变就送给操作它的那台；
//!    控制方收到后，键鼠此刻要是已经在第三台上，再接着送过去。所以不管从哪条路回来、跳到哪台，
//!    在哪台复制的都跟着。没人在操作的电脑自己复制，不送给谁。
//!
//! 现在除了纯文字，
//! 还带 HTML / RTF（带格式的文字）、图片、复制的文件。小的直接放在消息里；大的（大图、大段带格式文字）
//! 和复制的文件走拖放传文件那条加密数据连接，不和键鼠排队。对方取完再一次性放进它的剪贴板，
//! 这期间对方要是自己又复制了别的，就不覆盖。
//!
//! 截屏：请任意一台电脑截一块屏（全分辨率 PNG），取回来直接放进本机剪贴板（总览大图上的按钮、
//! `ultralinking shot`、MCP 的 copy_screenshot）。

use super::*;
use crate::clipboard::{self, Board, Content};
use crate::files::{self, State};
use crate::proto::{ClipData, ClipMsg, DragOffer, VERSION_CLIP};

/// 放在消息里的部分（HTML + RTF + 图片）合计不超过这么多，再大的走数据连接
const INLINE_MAX: usize = 256 * 1024;
/// 超过这么大的单项（总量超了时）挪到数据连接
const PART_MIN: usize = 32 * 1024;
/// 复制的文件最多自动取这么多（更大的请拖过去，或用 `ultralinking send`）
const FETCH_MAX: u64 = 2 << 30;
/// 超过这么大才在屏幕下方显示进度（小图一闪而过的提示只会打扰）
const HUD_MIN: u64 = 8 << 20;
/// 被操作时复制的文件，合计不超过这么多就马上送给控制方；更大的等人离开这台时再送
const EAGER_FILES_MAX: u64 = 64 << 20;
/// 请别的电脑截屏，多久没回音算失败
const SHOT_WAIT: Duration = Duration::from_secs(20);

pub(super) enum ClipReq {
    /// 读本机剪贴板，打包好发给 peer
    Read { peer: String },
    /// 每 0.25 秒：本机正被 peers 操作。剪贴板从上次看过之后变了（不是别的电脑写进来的）就发给它们。
    /// peers 为空 = 没人在操作，下次有人操作时从那一刻的内容算起（之前的旧内容不送）
    /// leaving = 人正离开本机（最后一次）：复制的大文件也送；平时大文件等人离开时再送，免得复制了只在本机用也传一遍
    Poll { peers: Vec<String>, leaving: bool },
    /// 只有文字（老版本的电脑发来的、AI 助手写的）
    Set(String),
    /// 读给 AI 助手（peer 为空 = 本机的助手要）
    Fetch { peer: String },
    /// 粘贴一段文字：临时换剪贴板、按粘贴键、再换回原来的
    Paste { text: String, mac: bool },
    /// 别的电脑送来一份要另外取的内容（编号、指纹）。手里已经是这一份 → 回 Ev::ClipHave{have:true}，不用取。
    /// 不是 → 记下现在的变化计数：取完写入时如果变了，说明这台的人自己又复制了别的，就不写；
    /// 取的这段时间手里那份是旧的，人走时不送出去（不然旧的反过来盖掉刚复制的）
    Coming { id: u64, sum: u64 },
    /// 那份不取了（失败、换成更新的了）
    Settled(u64),
    /// 写入：parts 里的文件按扩展名读进来（clip.png / clip.html / clip.rtf / 截图 .png）；
    /// guard = Mark 的编号；tag 非 0 时写完回 Ev::ClipWritten
    Write { content: Content, parts: Vec<PathBuf>, sum: u64, guard: Option<u64>, tag: u64 },
    /// `ultralinking clipboard`：本机剪贴板上现在有什么（诊断、测试）
    Info(tokio::sync::oneshot::Sender<serde_json::Value>),
}

/// 剪贴板内容的概况（不含内容本身，只有种类、大小、图片宽高、文件路径、指纹）
pub(super) fn describe(seq: u64, c: &Content) -> serde_json::Value {
    let png = c.png.as_ref().map(|p| {
        let (w, h) = clipboard::png_size(p).unwrap_or((0, 0));
        serde_json::json!({ "width": w, "height": h, "bytes": p.len(), "sha256": hex(&Sha256::digest(p)[..8]) })
    });
    serde_json::json!({
        "ok": true, "seq": seq, "kinds": c.kinds(), "sum": format!("{:016x}", c.sum()),
        // 只报大小，不报内容（剪贴板里可能是密码、私信）
        "text": c.text.as_ref().map(|t| serde_json::json!({ "chars": t.chars().count() })),
        "html": c.html.as_ref().map(String::len), "rtf": c.rtf.as_ref().map(String::len), "image": png, "files": c.files,
    })
}

/// 剪贴板线程打包时要用的：登记大文件给对方取
pub(super) struct ClipCtx {
    pub reg: Arc<files::Registry>,
    pub me: String,
    pub port: u16,
    pub dir: PathBuf,
    pub memory: Option<clipboard::Memory>,
}

pub(super) fn clipboard_thread(ev: UnboundedSender<Ev>, ctx: ClipCtx) -> std::sync::mpsc::Sender<ClipReq> {
    let (tx, rx) = std::sync::mpsc::channel::<ClipReq>();
    let _ = std::thread::Builder::new().name("ulpc-clipboard".into()).spawn(move || {
        let mut cb: Option<Box<dyn Board>> = None;
        // 上次打包的（按变化计数缓存：没变就不再读、不再压图）
        let mut cache: Option<(u64, ClipData)> = None;
        let mut seen = Seen::load(&ctx);
        // Poll 上次看到的变化计数（None = 没人在操作本机）
        let mut polled: Option<u64> = None;
        let mut cb_bad = false;
        while let Ok(req) = rx.recv() {
            if cb.is_none() {
                cb = fresh(&ctx);
            }
            let Some(c) = cb.as_mut() else { continue };
            let (peers, poll, leaving) = match req {
                ClipReq::Read { peer } => (vec![peer], false, false),
                ClipReq::Poll { peers, leaving } => (peers, true, leaving),
                ClipReq::Coming { id, sum } => {
                    let seq = c.seq();
                    let have = match &cache {
                        Some((s, d)) if *s == seq => d.sum == sum,
                        _ => c.read().is_ok_and(|v| !v.is_empty() && seen.sum(&ctx, seq, &v) == sum),
                    };
                    seen.coming = (!have).then_some((id, seq));
                    if ev.send(Ev::ClipHave { id, have }).is_err() {
                        break;
                    }
                    continue;
                }
                other => {
                    handle(c.as_mut(), other, &ctx, &ev, &mut cb_bad, &mut seen);
                    if cb_bad {
                        cb = None;
                        cb_bad = false;
                    }
                    continue;
                }
            };
            let seq = c.seq();
            let last_seen = polled;
            if poll {
                polled = (!peers.is_empty()).then_some(seq);
                // 刚开始被操作（从这一刻算起）、没变、或者是别的电脑刚写进来的：都不用送
                if peers.is_empty() || last_seen.is_none_or(|l| l == seq) || seen.written.is_some_and(|w| w.0 == seq) {
                    continue;
                }
            }
            if seen.coming.is_some_and(|c| c.1 == seq) {
                continue; // 更新的一份正在取，手里这份是旧的
            }
            if cache.as_ref().map(|x| x.0) != Some(seq) {
                // Windows 上剪贴板偶尔被别的程序占着：重建一次再读，读不到这次就算了（不能让对方一直拿不到）
                let mut got = c.read();
                if got.is_err() {
                    if let Some(n) = fresh(&ctx) {
                        cb = Some(n);
                        got = cb.as_mut().unwrap().read();
                    }
                }
                let content = match got {
                    Ok(v) => v,
                    Err(e) => {
                        log::info!("读剪贴板失败：{e}");
                        cb = None;
                        continue;
                    }
                };
                let sum = seen.sum(&ctx, seq, &content);
                cache = Some((seq, package(&ctx, content, sum)));
            }
            let data = &cache.as_ref().unwrap().1;
            if poll && !leaving && data.files && data.offer.as_ref().is_some_and(|o| o.total() > EAGER_FILES_MAX) {
                polled = last_seen; // 大文件：等人离开时那次再送
                continue;
            }
            if poll {
                log::info!("本机正被 {peers:?} 操作，剪贴板变了：送过去");
            }
            if peers.into_iter().any(|peer| ev.send(Ev::ClipData { peer, data: Box::new(data.clone()) }).is_err()) {
                break;
            }
        }
    });
    tx
}

fn fresh(ctx: &ClipCtx) -> Option<Box<dyn Board>> {
    match &ctx.memory {
        Some(m) => Some(Box::new(m.clone())),
        None => clipboard::native().ok(),
    }
}

/// 剪贴板线程记着的：手里这份是哪来的、有没有更新的在路上
struct Seen {
    /// 本机最后一次写入后的变化计数和那份内容的指纹：读回来时用原来的指纹，不会被当成新内容发回去
    written: Option<(u64, u64)>,
    /// 最后一次收到的复制文件：（本机这份的指纹，送来时的指纹）。存盘：软件重启过、别的程序把同样的内容
    /// 重新放了一次（变化计数变了），还认得是同一份，不会又整份传回去
    landed: Option<(u64, u64)>,
    /// 正在取的那份的编号，和开始取时的变化计数
    coming: Option<(u64, u64)>,
}

impl Seen {
    fn file(ctx: &ClipCtx) -> PathBuf {
        ctx.dir.join("clip-landed.json")
    }

    fn load(ctx: &ClipCtx) -> Seen {
        let landed = std::fs::read(Self::file(ctx)).ok().and_then(|b| serde_json::from_slice(&b).ok());
        Seen { written: None, landed, coming: None }
    }

    /// 剪贴板上这份内容的指纹。复制的文件看路径、大小、修改时间：改过再复制算新的
    fn sum(&self, ctx: &ClipCtx, seq: u64, c: &Content) -> u64 {
        if let Some((s, sum)) = self.written {
            if s == seq {
                return sum;
            }
        }
        let Some(here) = files::identity(&ctx.me, &c.files) else { return c.sum() };
        match self.landed {
            Some((l, sum)) if l == here => sum,
            _ => here,
        }
    }

    fn wrote(&mut self, ctx: &ClipCtx, seq: u64, c: &Content, sum: u64) {
        self.written = Some((seq, sum));
        if let Some(here) = files::identity(&ctx.me, &c.files) {
            self.landed = Some((here, sum));
            if let Ok(b) = serde_json::to_vec(&self.landed) {
                let _ = std::fs::write(Self::file(ctx), b);
            }
        }
    }

    fn settled(&mut self, id: u64) -> Option<u64> {
        let (_, seq) = self.coming.filter(|c| c.0 == id)?;
        self.coming = None;
        Some(seq)
    }
}

/// 读、写以外的请求。bad=true：剪贴板对象坏了，下次重建
fn handle(c: &mut dyn Board, req: ClipReq, ctx: &ClipCtx, ev: &UnboundedSender<Ev>, bad: &mut bool, seen: &mut Seen) {
    match req {
        ClipReq::Read { .. } | ClipReq::Poll { .. } | ClipReq::Coming { .. } => {}
        ClipReq::Set(t) => {
            // 别的电脑 / AI 写进来的，不算本机复制（不会被 Poll 当成新内容送回去）
            match c.set_text(&t) {
                Ok(()) => seen.written = Some((c.seq(), Content { text: Some(t), ..Default::default() }.sum())),
                Err(_) => *bad = true, // 下次重建（Windows 上剪贴板偶尔被别的程序占着）
            }
        }
        ClipReq::Fetch { peer } => {
            let mut text = c.get_text().unwrap_or_default();
            if text.len() > net::MAX_MSG / 2 {
                let mut cut = net::MAX_MSG / 2;
                while !text.is_char_boundary(cut) {
                    cut -= 1;
                }
                text.truncate(cut);
            }
            if ev.send(Ev::Fetched { peer, text }).is_err() {
                return;
            }
        }
        ClipReq::Paste { text, mac } => {
            // 原来的内容整份留着（图片、文件也算），粘贴完放回去
            let old = c.read().ok().filter(|o| !o.is_empty());
            if c.set_text(&text).is_err() {
                *bad = true;
                return;
            }
            if ev.send(Ev::PasteKeys { mac }).is_err() {
                return;
            }
            // 等目标程序读完再换回原来的内容（有的程序粘贴时才异步去读）
            std::thread::sleep(Duration::from_millis(1500));
            if let Some(old) = old {
                if c.get_text().as_deref() == Some(text.as_str()) {
                    let _ = c.write(&old);
                }
            }
            // 临时换上又换回来的不算本机复制
            if let Ok(now) = c.read() {
                let seq = c.seq();
                seen.written = Some((seq, seen.sum(ctx, seq, &now)));
            }
        }
        ClipReq::Info(reply) => {
            let seq = c.seq();
            let _ = reply.send(match c.read() {
                Ok(content) => describe(seq, &content),
                Err(e) => serde_json::json!({ "ok": false, "error": e }),
            });
        }
        ClipReq::Settled(id) => {
            seen.settled(id);
        }
        ClipReq::Write { mut content, parts, sum, guard, tag } => {
            let res = (|| {
                if let Some(g) = guard {
                    if seen.settled(g) != Some(c.seq()) {
                        return Err("superseded".to_string());
                    }
                }
                for p in &parts {
                    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
                    let b = std::fs::read(p).map_err(|e| e.to_string())?;
                    match ext.as_str() {
                        "png" => content.png = Some(b),
                        "html" => content.html = Some(String::from_utf8_lossy(&b).to_string()),
                        "rtf" => content.rtf = Some(String::from_utf8_lossy(&b).to_string()),
                        _ => {}
                    }
                }
                c.write(&content)?;
                Ok(())
            })();
            match &res {
                Ok(()) => seen.wrote(ctx, c.seq(), &content, sum),
                Err(e) if e != "superseded" => {
                    log::info!("写剪贴板失败：{e}");
                    *bad = true;
                }
                Err(_) => {}
            }
            if tag != 0 && ev.send(Ev::ClipWritten { tag, res }).is_err() {
                return;
            }
        }
    }
}

/// 把本机剪贴板的内容打包成一条消息：小的放进去，大的写成文件登记给对方取
fn package(ctx: &ClipCtx, c: Content, sum: u64) -> ClipData {
    let mut d = ClipData { sum, text: c.text, ..Default::default() };
    if !c.files.is_empty() {
        match ctx.reg.offer(&ctx.me, &c.files) {
            Ok(mut o) => {
                o.port = ctx.port;
                d.offer = Some(o);
                d.files = true;
            }
            Err(e) => log::info!("复制的文件登记不了（{e}），只发文字"),
        }
        return d;
    }
    let (mut html, mut rtf, mut png) = (c.html, c.rtf, c.png);
    let size = |x: &Option<Vec<u8>>| x.as_ref().map_or(0, Vec::len);
    let total = html.as_ref().map_or(0, String::len) + rtf.as_ref().map_or(0, String::len) + size(&png);
    let mut parts = Vec::new();
    if total > INLINE_MAX {
        let dir = ctx.dir.join("clip-out").join(format!("{sum:016x}"));
        let _ = std::fs::create_dir_all(&dir);
        let mut out = |name: &str, b: &[u8]| {
            let p = dir.join(name);
            if std::fs::write(&p, b).is_ok() {
                parts.push(p);
                true
            } else {
                false
            }
        };
        if size(&png) > PART_MIN && out("clip.png", png.as_deref().unwrap()) {
            png = None;
        }
        if html.as_ref().is_some_and(|h| h.len() > PART_MIN) && out("clip.html", html.as_deref().unwrap().as_bytes()) {
            html = None;
        }
        if rtf.as_ref().is_some_and(|h| h.len() > PART_MIN) && out("clip.rtf", rtf.as_deref().unwrap().as_bytes()) {
            rtf = None;
        }
    }
    if !parts.is_empty() {
        match ctx.reg.offer(&ctx.me, &parts) {
            Ok(mut o) => {
                o.port = ctx.port;
                d.offer = Some(o);
            }
            Err(e) => log::info!("剪贴板大图登记不了：{e}"),
        }
    }
    d.html = html;
    d.rtf = rtf;
    d.png = png;
    d
}

/// 走蓝牙时只发放得下的部分（蓝牙每秒只有几十 KB）
/// 返回（要发的，记在 clip_known 里的指纹）：删减过就用另一个指纹，换回局域网后同一份内容还会完整送一次
fn for_bluetooth(mut d: ClipData) -> Option<(ClipData, u64)> {
    let before = d.clone();
    d.offer = None;
    d.files = false;
    let rich = d.html.as_ref().map_or(0, String::len) + d.rtf.as_ref().map_or(0, String::len) + d.png.as_ref().map_or(0, Vec::len);
    let text = d.text.as_ref().map_or(0, String::len);
    if rich + text > BT_CLIP_MAX {
        d.html = None;
        d.rtf = None;
        d.png = None;
    }
    if text > BT_CLIP_MAX {
        d.text = None;
    }
    (d.text.is_some() || d.png.is_some() || d.html.is_some() || d.rtf.is_some()).then(|| {
        let mark = if d == before { d.sum } else { !d.sum };
        (d, mark)
    })
}

/// 正在取的剪贴板内容（同一时间只取最新的一份）
pub(super) struct ClipFetch {
    dl: files::Download,
    from: String,
    content: Content,
    sum: u64,
    files: bool,
    paths: Vec<PathBuf>,
    label: String,
    total: u64,
}

/// 等着别的电脑截屏的请求
pub(super) struct ShotWait {
    dev: String,
    at: Instant,
    reply: Option<tokio::sync::oneshot::Sender<serde_json::Value>>,
    /// 另存一份（命令行 --out）
    save: Option<PathBuf>,
    /// 截图在取回中（数据连接的编号）
    dl: Option<files::Download>,
    w: u32,
    h: u32,
    display: String,
    path: Option<PathBuf>,
}

#[derive(Default)]
pub(super) struct ClipState {
    pub fetch: Option<ClipFetch>,
    /// 送来了一份要另外取的，正在问剪贴板线程手里是不是已经有了
    pub asking: Option<(String, ClipData, DragOffer)>,
    pub shots: HashMap<u64, ShotWait>,
    /// 上个 tick 有电脑在操作本机（剪贴板线程在看变化）
    pub polling: bool,
}

fn rand_id() -> u64 {
    let mut b = [0u8; 8];
    let _ = getrandom::getrandom(&mut b);
    (u64::from_le_bytes(b) & ((1 << 53) - 1)) | (1 << 40)
}

impl Engine {
    pub(super) fn clip_ctx(&self) -> ClipCtx {
        ClipCtx { reg: self.files.reg.clone(), me: self.me.id.clone(), port: self.port, dir: self.cfg.dir.clone(), memory: self.cfg.clip_board.clone() }
    }

    /// 剪贴板线程打包好了：按对方的版本、走的路发过去
    pub(super) fn on_clip_data(&mut self, peer: String, d: ClipData) {
        if self.peer_version(&peer).is_none_or(|v| v < VERSION_CLIP) {
            // 老版本只认纯文字
            let Some(text) = d.text else { return };
            if text.len() > BT_CLIP_MAX && self.via(&peer).is_some_and(|v| v.is_bluetooth()) {
                return;
            }
            let h = text_hash(&text);
            if self.clip_known.get(&peer) != Some(&h) && self.send(&peer, Msg::Clipboard { text }) {
                self.clip_known.insert(peer, h);
            }
            return;
        }
        let full = d.sum;
        if self.clip_known.get(&peer) == Some(&full) {
            return;
        }
        let (d, sum) = if self.via(&peer).is_some_and(|v| v.is_bluetooth()) {
            match for_bluetooth(d) {
                Some(v) => v,
                None => return,
            }
        } else {
            (d, full)
        };
        // 走蓝牙时这份删减过的已经送过
        if self.clip_known.get(&peer) == Some(&sum) {
            return;
        }
        if d.text.is_none() && d.html.is_none() && d.rtf.is_none() && d.png.is_none() && d.offer.is_none() {
            return;
        }
        if self.send(&peer, Msg::Clip(ClipMsg::Data(d))) {
            self.clip_known.insert(peer, sum);
        }
    }

    pub(super) fn on_clip_msg(&mut self, peer: String, m: ClipMsg) {
        match m {
            ClipMsg::Data(d) => self.clip_in(peer, d),
            ClipMsg::Shot { req, display } => self.shot_for(peer, req, display),
            ClipMsg::ShotReady { req, offer, w, h, display } => self.shot_ready(&peer, req, offer, w, h, display),
            ClipMsg::ShotFailed { req, reason } => self.shot_done(req, Err(reason)),
        }
    }

    /// 别的电脑送来的剪贴板
    fn clip_in(&mut self, peer: String, d: ClipData) {
        // 协同关着时不让别的电脑改本机剪贴板
        if !self.collab {
            return;
        }
        self.clip_known.insert(peer.clone(), d.sum);
        if let (Some((_, _, o)), Some(c)) = (self.clipst.asking.take(), &self.clip) {
            let _ = c.send(ClipReq::Settled(o.id));
        }
        if let Some(f) = self.clipst.fetch.take() {
            f.dl.cancel();
            if let Some(c) = &self.clip {
                let _ = c.send(ClipReq::Settled(f.dl.id));
            }
            if f.total >= HUD_MIN {
                self.xfer_notice(f.dl.id, &f.from, f.label, 0, f.total, State::Cancelled, true, "gone");
            }
        }
        let Some(c) = self.clip.clone() else { return };
        let mut d = d;
        let Some(offer) = d.offer.take().filter(|o| o.total() <= FETCH_MAX) else {
            let content = Content { text: d.text, html: d.html, rtf: d.rtf, png: d.png, files: vec![] };
            if !content.is_empty() {
                let _ = c.send(ClipReq::Write { content, parts: vec![], sum: d.sum, guard: None, tag: 0 });
                self.clip_onward(&peer);
            }
            return;
        };
        let _ = c.send(ClipReq::Coming { id: offer.id, sum: d.sum });
        self.clipst.asking = Some((peer, d, offer));
    }

    /// 剪贴板线程答了：手里是不是已经有这一份。没有就去取
    pub(super) fn on_clip_have(&mut self, id: u64, have: bool) {
        if self.clipst.asking.as_ref().is_none_or(|a| a.2.id != id) {
            return; // 又来了更新的
        }
        let Some((peer, d, offer)) = self.clipst.asking.take() else { return };
        let Some(c) = self.clip.clone() else { return };
        let what = format!("{}（{} 字节）", if d.files { files_label(&offer) } else { "大图或大段文字".into() }, offer.total());
        if have {
            log::info!("剪贴板：{} 送来的 {what} 手里已经有了，不再取", self.name_of(&peer));
            self.clip_onward(&peer);
            return;
        }
        if !self.collab {
            let _ = c.send(ClipReq::Settled(id));
            return;
        }
        log::info!("剪贴板：从 {} 取 {what}", self.name_of(&peer));
        let content = Content { text: d.text, html: d.html, rtf: d.rtf, png: d.png, files: vec![] };
        let addrs = self.src_addrs(&offer.src, offer.port);
        let staged = files::stage(&self.cfg.dir, &offer);
        let (Ok(paths), false) = (staged, addrs.is_empty()) else {
            let _ = c.send(ClipReq::Settled(id));
            if !content.is_empty() && !d.files {
                let _ = c.send(ClipReq::Write { content, parts: vec![], sum: d.sum, guard: None, tag: 0 });
                self.clip_onward(&peer);
            }
            return;
        };
        let tx = self.ev_tx.clone();
        let dl = files::download(&self.cfg.dir, self.private.clone(), offer.clone(), addrs, move |p| {
            let _ = tx.send(Ev::Xfer(p));
        });
        let label = if d.files { files_label(&offer) } else { "clipboard".to_string() };
        let total = offer.total();
        self.clipst.fetch = Some(ClipFetch { dl, from: peer, content, sum: d.sum, files: d.files, paths, label, total });
    }

    /// 正在取剪贴板内容或截图
    pub(super) fn clip_fetching(&self) -> bool {
        self.clipst.fetch.is_some() || self.clipst.shots.values().any(|s| s.dl.is_some())
    }

    /// 取文件的进度：是剪贴板或截屏在取的就在这里处理（返回 true）
    pub(super) fn clip_xfer(&mut self, p: &files::Progress) -> bool {
        if self.clipst.fetch.as_ref().is_some_and(|f| f.dl.id == p.id) {
            let f = self.clipst.fetch.as_ref().unwrap();
            let (from, label, total) = (f.from.clone(), f.label.clone(), f.total);
            if total >= HUD_MIN {
                // 取完就进剪贴板了，没有「松手放下」这一步
                let state = if p.state == State::Done { State::Dropped } else { p.state };
                let reason = if p.reason.is_empty() { "clip" } else { &p.reason };
                self.xfer_notice(p.id, &from, label, p.done, total, state, true, reason);
            }
            match p.state {
                State::Done => {
                    let f = self.clipst.fetch.take().unwrap();
                    log::info!("剪贴板：{} 取完了", f.label);
                    let mut content = f.content;
                    let parts = if f.files {
                        content.files = f.paths;
                        vec![]
                    } else {
                        f.paths
                    };
                    if let Some(c) = &self.clip {
                        let _ = c.send(ClipReq::Write { content, parts, sum: f.sum, guard: Some(p.id), tag: 0 });
                    }
                    self.clip_onward(&f.from);
                }
                State::Failed | State::Cancelled => {
                    let f = self.clipst.fetch.take().unwrap();
                    log::info!("剪贴板：{} 没取到（{:?} {}）", f.label, p.state, p.reason);
                    // 大的部分没取到：至少把文字放上（复制的是文件时不放文件名，免得粘贴出一串名字）
                    if !f.files && !f.content.is_empty() {
                        if let Some(c) = &self.clip {
                            let _ = c.send(ClipReq::Write { content: f.content, parts: vec![], sum: f.sum, guard: Some(p.id), tag: 0 });
                        }
                        self.clip_onward(&f.from);
                    } else if let Some(c) = &self.clip {
                        let _ = c.send(ClipReq::Settled(p.id));
                    }
                }
                _ => {}
            }
            return true;
        }
        let Some((&req, _)) = self.clipst.shots.iter().find(|(_, s)| s.dl.as_ref().is_some_and(|d| d.id == p.id)) else { return false };
        match p.state {
            State::Done => {
                let s = self.clipst.shots.get_mut(&req).unwrap();
                s.dl = None;
                if let Some(path) = s.path.clone() {
                    self.shot_write(req, path);
                }
            }
            State::Failed | State::Cancelled => self.shot_done(req, Err(if p.reason.is_empty() { "transfer".into() } else { p.reason.clone() })),
            _ => {}
        }
        true
    }

    // —— 截屏 ——

    /// `ultralinking shot` / 总览按钮 / MCP：截 dev 的一块屏放进本机剪贴板
    /// agent：AI 助手要的（经本机控制接口）：要先有「看」的授权
    pub(super) fn shot_clip(&mut self, dev: String, display: Option<String>, save: Option<PathBuf>, agent: bool, reply: Option<tokio::sync::oneshot::Sender<serde_json::Value>>) {
        if agent {
            let begin = self.agent_begin(&dev, display.as_deref(), "copyScreenshot", serde_json::Value::Null, crate::agent::Level::View, None);
            if begin["ok"] != true {
                if let Some(r) = reply {
                    let _ = r.send(begin);
                }
                return;
            }
        }
        let fail = |reply: Option<tokio::sync::oneshot::Sender<serde_json::Value>>, e: &str| {
            if let Some(r) = reply {
                let _ = r.send(serde_json::json!({ "ok": false, "error": e }));
            }
        };
        let Some(dev) = self.agent_resolve(&dev) else { return fail(reply, "unknownComputer") };
        if self.clip.is_none() {
            return fail(reply, "noClipboard");
        }
        let req = rand_id();
        self.clipst.shots.insert(req, ShotWait { dev: dev.clone(), at: Instant::now(), reply, save, dl: None, w: 0, h: 0, display: String::new(), path: None });
        if dev == self.me.id {
            if !self.cfg.screen.permitted(false) {
                self.cfg.screen.permitted(true);
                return self.shot_done(req, Err("permission".into()));
            }
            self.shot_capture(req, display, None);
            return;
        }
        match self.peer_version(&dev) {
            None => self.shot_done(req, Err("offline".into())),
            Some(v) if v < VERSION_CLIP => self.shot_done(req, Err("oldVersion".into())),
            Some(_) if self.via(&dev).is_some_and(|v| v.is_bluetooth()) => self.shot_done(req, Err("bluetooth".into())),
            Some(_) => {
                if !self.send(&dev, Msg::Clip(ClipMsg::Shot { req, display })) {
                    self.shot_done(req, Err("offline".into()));
                }
            }
        }
    }

    /// 别的电脑请本机截屏
    fn shot_for(&mut self, peer: String, req: u64, display: Option<String>) {
        let no = |e: &mut Engine, r: &str| {
            e.send(&peer, Msg::Clip(ClipMsg::ShotFailed { req, reason: r.into() }));
        };
        if !self.collab {
            return no(self, "collabOff");
        }
        if !self.cfg.screen.permitted(false) {
            // 和看屏一样：替这台的人弹一次系统授权框
            if !self.screen_asked {
                self.screen_asked = true;
                self.cfg.screen.permitted(true);
                let by = self.name_of(&peer);
                self.notify(Notice::ScreenPermissionNeeded { by });
            }
            return no(self, "permission");
        }
        self.shot_capture(req, display, Some(peer));
    }

    /// 在本机截一块屏：全分辨率 PNG，写成文件（线程里做，不卡键鼠）
    fn shot_capture(&mut self, req: u64, display: Option<String>, for_peer: Option<String>) {
        let ds = self.hub.usable_displays();
        let (cx, cy) = self.cfg.platform.cursor();
        let d = match &display {
            Some(id) => ds.iter().find(|d| &d.id == id).cloned(),
            None => ds.iter().find(|d| d.contains(cx, cy)).or(ds.first()).cloned(),
        };
        let Some(d) = d else {
            match for_peer {
                Some(p) => {
                    self.send(&p, Msg::Clip(ClipMsg::ShotFailed { req, reason: "noDisplay".into() }));
                }
                None => self.shot_done(req, Err("noDisplay".into())),
            }
            return;
        };
        let (screen, ev, dir) = (self.cfg.screen.clone(), self.ev_tx.clone(), self.cfg.dir.clone());
        std::thread::spawn(move || {
            let res = (|| {
                let s = screen.capture(&d, None, 16384, 16384)?;
                if s.w == 0 || s.h == 0 {
                    return Err("capture".to_string());
                }
                let png = clipboard::encode_png(&s.px, s.w, s.h, s.bgra, true)?;
                let out = dir.join("clip-out").join(format!("shot-{req}"));
                std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
                let stamp = shot_name(&d.name);
                let p = out.join(stamp);
                std::fs::write(&p, &png).map_err(|e| e.to_string())?;
                Ok((p, s.w, s.h, d.id.clone()))
            })();
            let _ = ev.send(Ev::ShotFile { req, for_peer, res });
        });
    }

    pub(super) fn on_shot_file(&mut self, req: u64, for_peer: Option<String>, res: Result<(PathBuf, u32, u32, String), String>) {
        match (for_peer, res) {
            (Some(peer), Ok((p, w, h, display))) => match self.files.reg.offer(&self.me.id, &[p]) {
                Ok(mut offer) => {
                    offer.port = self.port;
                    self.send(&peer, Msg::Clip(ClipMsg::ShotReady { req, offer, w, h, display }));
                }
                Err(e) => {
                    self.send(&peer, Msg::Clip(ClipMsg::ShotFailed { req, reason: e }));
                }
            },
            (Some(peer), Err(e)) => {
                self.send(&peer, Msg::Clip(ClipMsg::ShotFailed { req, reason: e }));
            }
            (None, Ok((p, w, h, display))) => {
                if let Some(s) = self.clipst.shots.get_mut(&req) {
                    (s.w, s.h, s.display) = (w, h, display);
                }
                self.shot_write(req, p);
            }
            (None, Err(e)) => self.shot_done(req, Err(e)),
        }
    }

    fn shot_ready(&mut self, peer: &str, req: u64, offer: DragOffer, w: u32, h: u32, display: String) {
        let Some(s) = self.clipst.shots.get(&req) else { return };
        if s.dev != peer || offer.src != peer {
            return;
        }
        let addrs = self.src_addrs(&offer.src, offer.port);
        if addrs.is_empty() {
            return self.shot_done(req, Err("noNetwork".into()));
        }
        let path = match files::stage(&self.cfg.dir, &offer) {
            Ok(p) if !p.is_empty() => p[0].clone(),
            Ok(_) => return self.shot_done(req, Err("empty".into())),
            Err(e) => return self.shot_done(req, Err(e)),
        };
        let tx = self.ev_tx.clone();
        let dl = files::download(&self.cfg.dir, self.private.clone(), offer, addrs, move |p| {
            let _ = tx.send(Ev::Xfer(p));
        });
        let s = self.clipst.shots.get_mut(&req).unwrap();
        (s.w, s.h, s.display, s.path, s.dl) = (w, h, display, Some(path), Some(dl));
        s.at = Instant::now();
    }

    fn shot_write(&mut self, req: u64, path: PathBuf) {
        if let Some(s) = self.clipst.shots.get_mut(&req) {
            s.path = Some(path.clone());
        }
        let Some(c) = &self.clip else { return self.shot_done(req, Err("noClipboard".into())) };
        let sum = rand_id();
        let _ = c.send(ClipReq::Write { content: Content::default(), parts: vec![path], sum, guard: None, tag: req });
    }

    pub(super) fn on_clip_written(&mut self, tag: u64, res: Result<(), String>) {
        if self.clipst.shots.contains_key(&tag) {
            self.shot_done(tag, res);
        }
    }

    fn shot_done(&mut self, req: u64, res: Result<(), String>) {
        let Some(mut s) = self.clipst.shots.remove(&req) else { return };
        if let Some(d) = s.dl.take() {
            d.cancel();
        }
        let name = self.name_of(&s.dev);
        let v = match &res {
            Ok(()) => {
                let mut saved = None;
                if let (Some(to), Some(p)) = (&s.save, &s.path) {
                    saved = Some(std::fs::copy(p, to).map(|_| to.clone()).map_err(|e| e.to_string()));
                }
                let mut v = serde_json::json!({ "ok": true, "id": s.dev, "name": name, "display": s.display, "width": s.w, "height": s.h, "file": s.path });
                match saved {
                    Some(Ok(p)) => v["saved"] = serde_json::json!(p),
                    Some(Err(e)) => v["saveError"] = serde_json::json!(e),
                    None => {}
                }
                v
            }
            Err(e) => serde_json::json!({ "ok": false, "error": e, "id": s.dev, "name": name }),
        };
        log::info!("截 {name} 的屏放进剪贴板：{v}");
        self.notify(Notice::Shot { dev: s.dev.clone(), name, ok: res.is_ok(), reason: res.err().unwrap_or_default(), w: s.w, h: s.h });
        if let Some(r) = s.reply.take() {
            let _ = r.send(v);
        }
    }

    /// 正在操作本机的电脑（键鼠过来的、只有键盘过来的）：本机剪贴板一变就送给它们
    fn clip_drivers(&self) -> Vec<String> {
        if !self.collab {
            return vec![];
        }
        let mut v: Vec<String> = self.kb_from.keys().cloned().collect();
        v.extend(self.controlled_by.clone());
        v.sort();
        v.dedup();
        v
    }

    /// 别的电脑送来的内容写进本机后：键鼠此刻在另一台上（推边经过本机到了下一台、热键跳走、总览里在操作），
    /// 接着送过去，让人在哪台都拿到最新复制的。from = 送来的那台，不送回去
    pub(super) fn clip_onward(&self, from: &str) {
        let Some(c) = &self.clip else { return };
        let mut to: Vec<&str> = Vec::new();
        if let Focus::Remote { peer, .. } = &self.focus {
            to.push(peer);
        }
        to.extend(self.view_ctl.as_deref());
        for p in to {
            if p != from {
                let _ = c.send(ClipReq::Read { peer: p.to_string() });
            }
        }
    }

    /// 本机正被操作时看剪贴板变没变（每个 tick；刚开始被操作时马上一次，记下从哪一刻算起）
    pub(super) fn clip_poll(&mut self) {
        self.clip_poll_as(false);
    }

    /// 人正离开本机：最后看一眼，复制的大文件也送
    pub(super) fn clip_poll_leaving(&mut self) {
        self.clip_poll_as(true);
    }

    fn clip_poll_as(&mut self, leaving: bool) {
        if let Some(c) = &self.clip {
            let peers = self.clip_drivers();
            // 没人操作时只在刚停下那一次说一声（清掉起点），不用每 0.25 秒问
            if !peers.is_empty() || self.clipst.polling {
                self.clipst.polling = !peers.is_empty();
                let _ = c.send(ClipReq::Poll { peers, leaving });
            }
        }
    }

    /// 每个 tick：看剪贴板；等太久的截屏算失败
    pub(super) fn clip_tick(&mut self) {
        self.clip_poll();
        let late: Vec<u64> = self.clipst.shots.iter().filter(|(_, s)| s.dl.is_none() && s.at.elapsed() > SHOT_WAIT).map(|(k, _)| *k).collect();
        for k in late {
            self.shot_done(k, Err("timeout".into()));
        }
    }
}

fn files_label(offer: &DragOffer) -> String {
    let tops = offer.tops();
    let first = tops.first().and_then(|&i| offer.items.get(i)).map(|i| i.rel.clone()).unwrap_or_default();
    if tops.len() > 1 {
        format!("{first} +{}", tops.len() - 1)
    } else {
        first
    }
}

/// 截图文件名：屏名 + 时间（另存、拖出去时好认）
fn shot_name(display: &str) -> String {
    let clean: String = display.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == ' ' { c } else { '_' }).collect();
    let t = now_ms() / 1000;
    format!("Screenshot {} {}.png", clean.trim(), t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> ClipCtx {
        let dir = std::env::temp_dir().join(format!("ul-clip-{}", rand_id()));
        ClipCtx { reg: files::Registry::new(), me: "me".into(), port: 7, dir, memory: None }
    }

    #[test]
    fn small_parts_ride_in_the_message() {
        let c = ctx();
        let content = Content { text: Some("hi".into()), html: Some("<b>hi</b>".into()), rtf: Some("{\\rtf1 hi}".into()), png: Some(vec![1; 1000]), files: vec![] };
        let d = package(&c, content.clone(), 5);
        assert_eq!((d.sum, d.text.as_deref(), d.html.as_deref(), d.png.as_ref().map(Vec::len)), (5, Some("hi"), Some("<b>hi</b>"), Some(1000)));
        assert!(d.offer.is_none());
    }

    #[test]
    fn big_image_goes_through_the_data_connection() {
        let c = ctx();
        let content = Content { text: Some("t".into()), html: Some("<img>".into()), png: Some(vec![9; 600_000]), ..Default::default() };
        let d = package(&c, content, 9);
        assert!(d.png.is_none(), "大图不放在消息里");
        assert_eq!(d.html.as_deref(), Some("<img>"), "小的 HTML 还在消息里");
        let o = d.offer.expect("offer");
        assert!(!d.files);
        assert_eq!(o.port, 7);
        assert_eq!(o.items.len(), 1);
        assert_eq!(o.items[0].rel, "clip.png");
        assert_eq!(o.items[0].size, 600_000);
        let _ = std::fs::remove_dir_all(&c.dir);
    }

    #[test]
    fn copied_files_are_offered() {
        let c = ctx();
        std::fs::create_dir_all(&c.dir).unwrap();
        let f = c.dir.join("a.txt");
        std::fs::write(&f, b"abc").unwrap();
        let d = package(&c, Content { text: Some("a.txt".into()), files: vec![f], png: Some(vec![1; 10]), ..Default::default() }, 1);
        assert!(d.files);
        assert!(d.png.is_none(), "复制文件时的图标不发");
        assert_eq!(d.offer.unwrap().total(), 3);
        let _ = std::fs::remove_dir_all(&c.dir);
    }

    #[test]
    fn bluetooth_gets_only_what_fits() {
        let d = ClipData { sum: 1, text: Some("x".into()), png: Some(vec![0; 100_000]), offer: Some(DragOffer { id: 1, src: "a".into(), port: 1, items: vec![] }), files: true, ..Default::default() };
        let (b, mark) = for_bluetooth(d).unwrap();
        assert_ne!(mark, 1, "删减过的不能记成整份送过了");
        let whole = ClipData { sum: 5, text: Some("x".into()), ..Default::default() };
        assert_eq!(for_bluetooth(whole.clone()), Some((whole, 5)));
        assert!(b.png.is_none() && b.offer.is_none() && !b.files);
        assert_eq!(b.text.as_deref(), Some("x"));
        let only_files = ClipData { sum: 1, offer: Some(DragOffer { id: 1, src: "a".into(), port: 1, items: vec![] }), files: true, ..Default::default() };
        assert!(for_bluetooth(only_files).is_none());
    }
}
