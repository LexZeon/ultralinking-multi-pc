//! 模拟各种 Wi-Fi / 蓝牙情况下，跨电脑鼠标的端到端延迟：只走 Wi-Fi，还是 Wi-Fi + 蓝牙两条路同时发、用先到的。
//!
//!   cargo run --release --example link_sim -- [秒数，默认 15] [场景名…] [--input 边移动边滚轮]
//!
//! 两台电脑（同一套核心库，虚拟键鼠）之间夹一个「模拟 Wi-Fi」转发器（TCP 和 UDP 都过它：基础延迟、抖动、
//! 丢包、整段卡住、断开），蓝牙热备用是一条「模拟 BLE」链路（连接间隔、每次能带几个包、被别的设备占掉的间隔、
//! 和 2.4G Wi-Fi 一起卡）。A 以 125Hz 推鼠标，B 记下每一步真正落到光标上的时间。每个场景先关双发跑一遍，再开双发跑一遍。
//! 输出 JSON 行（每个场景一行）和最后一张对比表。

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc::UnboundedSender;
use ultralinking_core::bluetooth::{self, SendFn};
use ultralinking_core::engine::{Config, Handle, Notice};
use ultralinking_core::geometry::Display;
use ultralinking_core::input::virt::{Injected, Virtual};

// —— 随机数（不引新依赖）——
struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1)
    }
    fn f(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn exp(&mut self, mean: f64) -> f64 {
        -mean * (1.0 - self.f()).ln()
    }
}

#[derive(Clone, Debug)]
struct Scenario {
    name: &'static str,
    /// 中文说明（表格里用）
    zh: &'static str,
    // Wi-Fi（单程）
    base_ms: f64,
    jitter_ms: f64,
    loss: f64,
    /// 每秒发生几次「整段卡住」，每次卡多久（毫秒，均匀分布）
    spike_hz: f64,
    spike_ms: (f64, f64),
    /// 第几秒起 Wi-Fi 完全断开多久（秒）：断网重连、睡眠唤醒、换 IP
    outage: Option<(f64, f64)>,
    // BLE
    ble_interval_ms: f64,
    ble_per_event: usize,
    /// 连接间隔被别的蓝牙设备 / 干扰占掉的比例
    ble_skip: f64,
    ble_extra_ms: f64,
    /// Wi-Fi 卡住时蓝牙也一起卡的概率（2.4G 同频、同一块无线芯片分时）
    ble_corr: f64,
}

/// 按 2026-12-11 真机（Mac↔两台 Windows，build.113）校准：蓝牙来回 p50 27~30ms、p95 41~50、最长 53~79
const BLE: (f64, usize, f64, f64) = (15.0, 2, 0.10, 5.0);

fn scenarios() -> Vec<Scenario> {
    let s = |name, zh, base_ms, jitter_ms, loss, spike_hz, spike_ms| Scenario {
        name,
        zh,
        base_ms,
        jitter_ms,
        loss,
        spike_hz,
        spike_ms,
        outage: None,
        ble_interval_ms: BLE.0,
        ble_per_event: BLE.1,
        ble_skip: BLE.2,
        ble_extra_ms: BLE.3,
        ble_corr: 0.0,
    };
    vec![
        s("idle-5g", "Wi-Fi 好（5G、同一房间，按真机校准：偶尔卡到 280ms）", 2.5, 1.5, 0.001, 0.3, (20.0, 280.0)),
        s("busy", "Wi-Fi 被下载 / 视频会议 / 游戏占满", 8.0, 10.0, 0.01, 0.5, (50.0, 200.0)),
        s("far", "距离远 / 隔墙 / 信号差", 6.0, 8.0, 0.05, 1.0, (100.0, 400.0)),
        Scenario { ble_corr: 0.7, ble_skip: 0.15, ..s("24g-coex", "2.4G Wi-Fi 拥挤，和蓝牙同频互相干扰", 6.0, 8.0, 0.05, 1.0, (100.0, 400.0)) },
        Scenario { ble_interval_ms: 45.0, ble_per_event: 1, ble_skip: 0.25, ..s("bt-busy", "Wi-Fi 好，但蓝牙耳机 / 键鼠同时在用", 2.5, 1.5, 0.001, 0.3, (20.0, 280.0)) },
        Scenario { outage: Some((4.0, 6.0)), ..s("drop", "Wi-Fi 断开重连 / 睡眠唤醒 / 换网络 IP 变（断 6 秒）", 3.0, 2.0, 0.002, 0.1, (30.0, 80.0)) },
    ]
}

/// 一台「无线电」此刻能不能发：卡住到什么时候、断网到什么时候
#[derive(Default)]
struct Air {
    stall_until: Option<Instant>,
    stall_bt: bool,
    outage: Option<(Instant, Instant)>,
}

impl Air {
    fn wifi_free_at(&self, now: Instant) -> Option<Instant> {
        if let Some((a, b)) = self.outage {
            if now >= a && now < b {
                return None;
            }
        }
        Some(self.stall_until.filter(|&t| t > now).unwrap_or(now))
    }
}

type AirRef = Arc<Mutex<Air>>;

/// 一个方向上的 Wi-Fi：返回这一包什么时候到（None = 丢了）。tcp：不丢、但丢包要等重传，而且不能超车
struct WifiDir {
    sc: Scenario,
    air: AirRef,
    rng: Rng,
    last: Instant,
}

impl WifiDir {
    fn arrive(&mut self, tcp: bool) -> Option<Instant> {
        let now = Instant::now();
        let free = self.air.lock().unwrap().wifi_free_at(now);
        let free = match free {
            Some(t) => t,
            None if tcp => self.air.lock().unwrap().outage.map(|o| o.1).unwrap_or(now),
            None => return None,
        };
        let mut d = self.sc.base_ms + self.rng.exp(self.sc.jitter_ms);
        if self.rng.f() < self.sc.loss {
            if !tcp {
                return None;
            }
            d += 200.0 + self.rng.f() * 100.0; // 重传
        }
        let mut t = free + Duration::from_micros((d * 1000.0) as u64);
        if tcp {
            t = t.max(self.last);
            self.last = t;
        }
        Some(t)
    }
}

async fn tcp_proxy(listen: TcpListener, target: Arc<Mutex<u16>>, sc: Scenario, air: AirRef, seed: u64) {
    let mut n = 0;
    while let Ok((c, _)) = listen.accept().await {
        n += 1;
        let port = *target.lock().unwrap();
        let Ok(s) = TcpStream::connect(("127.0.0.1", port)).await else { continue };
        let _ = c.set_nodelay(true);
        let _ = s.set_nodelay(true);
        let (cr, cw) = c.into_split();
        let (sr, sw) = s.into_split();
        tokio::spawn(pipe(cr, sw, WifiDir { sc: sc.clone(), air: air.clone(), rng: Rng::new(seed + n * 2), last: Instant::now() }));
        tokio::spawn(pipe(sr, cw, WifiDir { sc: sc.clone(), air: air.clone(), rng: Rng::new(seed + n * 2 + 1), last: Instant::now() }));
    }
}

async fn pipe(mut r: tokio::net::tcp::OwnedReadHalf, mut w: tokio::net::tcp::OwnedWriteHalf, mut dir: WifiDir) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    tokio::spawn(async move {
        while let Some((at, b)) = rx.recv().await {
            tokio::time::sleep_until(at.into()).await;
            if w.write_all(&b).await.is_err() {
                break;
            }
        }
    });
    let mut buf = vec![0u8; 65536];
    loop {
        let n = match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let at = dir.arrive(true).unwrap_or_else(Instant::now);
        if tx.send((at, buf[..n].to_vec())).is_err() {
            break;
        }
    }
}

/// UDP：发到 listen 的包转给 target（同机），按 Wi-Fi 模型延迟或丢掉
async fn udp_proxy(listen: Arc<UdpSocket>, target: Arc<Mutex<u16>>, mut dir: WifiDir) {
    let out = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let out = Arc::new(out);
    let mut buf = vec![0u8; 4096];
    while let Ok((n, _)) = listen.recv_from(&mut buf).await {
        let Some(at) = dir.arrive(false) else { continue };
        let pkt = buf[..n].to_vec();
        let port = *target.lock().unwrap();
        let out = out.clone();
        tokio::spawn(async move {
            tokio::time::sleep_until(at.into()).await;
            let _ = out.send_to(&pkt, ("127.0.0.1", port)).await;
        });
    }
}

type Queued = (Vec<u8>, tokio::sync::oneshot::Sender<bool>);

/// BLE 一个方向：包排队，每个连接间隔最多带走 per_event 个；间隔可能被占掉，或和 Wi-Fi 一起卡
fn ble_radio(sc: Scenario, air: AirRef, seed: u64) -> impl FnOnce(UnboundedSender<Vec<u8>>) -> SendFn {
    move |to| {
        // 包和「发出去了」的回执：和真的蓝牙一样，上一包没上天，下一包不往下交
        let q: Arc<Mutex<VecDeque<Queued>>> = Arc::default();
        let q2 = q.clone();
        tokio::spawn(async move {
            let mut rng = Rng::new(seed);
            let mut iv = tokio::time::interval(Duration::from_micros((sc.ble_interval_ms * 1000.0) as u64));
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                iv.tick().await;
                let now = Instant::now();
                let blocked = {
                    let a = air.lock().unwrap();
                    a.stall_bt && a.stall_until.is_some_and(|t| t > now)
                };
                if blocked || rng.f() < sc.ble_skip {
                    continue;
                }
                let batch: Vec<Vec<u8>> = {
                    let mut q = q2.lock().unwrap();
                    let n = q.len().min(sc.ble_per_event);
                    q.drain(..n)
                        .map(|(p, done)| {
                            let _ = done.send(true);
                            p
                        })
                        .collect()
                };
                if batch.is_empty() {
                    if to.is_closed() {
                        break;
                    }
                    continue;
                }
                let to = to.clone();
                let extra = Duration::from_micros((sc.ble_extra_ms * 1000.0) as u64);
                tokio::spawn(async move {
                    tokio::time::sleep(extra).await;
                    for p in batch {
                        let _ = to.send(p);
                    }
                });
            }
        });
        Box::new(move |pkt| {
            let (done, wait) = tokio::sync::oneshot::channel();
            q.lock().unwrap().push_back((pkt, done));
            Box::pin(async move { wait.await.unwrap_or(false) })
        })
    }
}

/// 卡顿、断网的发生器
fn drive_air(sc: Scenario, air: AirRef, seed: u64, start: Instant) -> tokio::task::JoinHandle<()> {
    if let Some((a, d)) = sc.outage {
        air.lock().unwrap().outage = Some((start + Duration::from_secs_f64(a), start + Duration::from_secs_f64(a + d)));
    }
    tokio::spawn(async move {
        let mut rng = Rng::new(seed);
        loop {
            tokio::time::sleep(Duration::from_millis(10)).await;
            if rng.f() < sc.spike_hz * 0.01 {
                let ms = sc.spike_ms.0 + rng.f() * (sc.spike_ms.1 - sc.spike_ms.0);
                let mut a = air.lock().unwrap();
                a.stall_until = Some(Instant::now() + Duration::from_micros((ms * 1000.0) as u64));
                a.stall_bt = rng.f() < sc.ble_corr;
            }
        }
    })
}

struct Node {
    h: Handle,
    v: Arc<Virtual>,
    notes: Arc<Mutex<Vec<Notice>>>,
}

fn disp(id: &str, w: u32, h: u32, x: i32) -> Display {
    Display { id: id.into(), name: id.into(), width: w, height: h, x, y: 0, physical_mm: [600, 340], scale: 1.0 }
}

async fn node(name: &str, x: i32, announce: u16) -> Node {
    let dir = std::env::temp_dir().join(format!("ulpc-sim-{name}-{}-{}", std::process::id(), Instant::now().elapsed().as_nanos()));
    let _ = std::fs::remove_dir_all(&dir);
    let v = Arc::new(Virtual::with_os(vec![disp("1", 1920, 1080, x)], "windows"));
    let notes = Arc::new(Mutex::new(Vec::new()));
    let n2 = notes.clone();
    let mut cfg = Config::new(dir, name.into(), v.clone(), Box::new(move |n| n2.lock().unwrap().push(n)));
    cfg.port = 0;
    cfg.beacon_port = 0;
    cfg.mdns = false;
    cfg.clipboard = false;
    cfg.bluetooth = false;
    cfg.control = false;
    cfg.udp_announce = Some(announce);
    let h = ultralinking_core::start(cfg).await.unwrap();
    Node { h, v, notes }
}

async fn until<F: FnMut() -> bool>(what: &str, secs: u64, mut f: F) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(secs), "等不到：{what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn online(n: &Node, id: &str) -> bool {
    n.h.devices().iter().any(|d| d.id == id && d.online)
}

async fn pair(a: &Node, b: &Node, b_addr: SocketAddr) {
    let s = b.h.status();
    let d = &b.h.devices()[0];
    a.h.add_peer_address(&s.id, &d.name, &d.os, b_addr);
    until("A 发现 B", 20, || a.h.found().iter().any(|f| f.id == s.id)).await;
    a.h.pair(&s.id);
    let mut code = None;
    until("B 显示配对码", 20, || {
        code = b.notes.lock().unwrap().iter().find_map(|n| match n {
            Notice::PairCode { code, .. } => Some(code.clone()),
            _ => None,
        });
        code.is_some()
    })
    .await;
    until("A 等输入", 20, || a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::PairWaiting { .. }))).await;
    a.h.pair_code(&code.unwrap());
    for n in [a, b] {
        until("配对完成", 20, || n.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::PairDone { ok: true, .. }))).await;
    }
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[((v.len() - 1) as f64 * p).round() as usize]
}

/// 一个场景、双发关或开：A 推鼠标 secs 秒，返回 B 上每一步的端到端延迟统计
async fn run(sc: &Scenario, race: bool, secs: f64, seed: u64) -> serde_json::Value {
    let air: AirRef = Arc::default();
    // 转发器先开好端口，节点启动时告诉对方往转发器发 UDP
    let (a_port, b_port) = (Arc::new(Mutex::new(0u16)), Arc::new(Mutex::new(0u16)));
    let to_b = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let to_a = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let to_b_addr = to_b.local_addr().unwrap();
    let to_a_addr = to_a.local_addr().unwrap();
    let ua = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let ub = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let a = node("A", 0, ua.local_addr().unwrap().port()).await;
    let b = node("B", 1920, ub.local_addr().unwrap().port()).await;
    *a_port.lock().unwrap() = a.h.status().port;
    *b_port.lock().unwrap() = b.h.status().port;
    let wd = |s: u64| WifiDir { sc: sc.clone(), air: air.clone(), rng: Rng::new(seed + s), last: Instant::now() };
    let mut tasks = vec![
        tokio::spawn(tcp_proxy(to_b, b_port.clone(), sc.clone(), air.clone(), seed + 100)),
        tokio::spawn(tcp_proxy(to_a, a_port.clone(), sc.clone(), air.clone(), seed + 200)),
        tokio::spawn(udp_proxy(ua, a_port.clone(), wd(300))),
        tokio::spawn(udp_proxy(ub, b_port.clone(), wd(400))),
    ];
    let (aid, bid) = (a.h.status().id, b.h.status().id);
    // 配对和连上时 Wi-Fi 先别卡
    pair(&a, &b, to_b_addr).await;
    let d = &a.h.devices()[0];
    b.h.add_peer_address(&aid, &d.name, &d.os, to_a_addr);
    until("互相连上", 20, || online(&a, &bid) && online(&b, &aid)).await;
    a.h.test_bluetooth_streams(&b.h, bluetooth::fake_link_with(185, ble_radio(sc.clone(), air.clone(), seed + 500), ble_radio(sc.clone(), air.clone(), seed + 600)));
    until("蓝牙热备用", 20, || a.h.devices().iter().any(|d| d.id == bid && d.backup) && b.h.devices().iter().any(|d| d.id == aid && d.backup)).await;
    a.h.set_bt_race(race);
    until("bt-race", 5, || a.h.status().bt_race == race).await;
    let ha = a.v.hub().unwrap();
    a.v.set_cursor(1919, 500);
    until("A 推到 B", 10, || {
        ha.on_motion(1919, 500, 4.0, 0.0);
        ha.grabbed()
    })
    .await;
    until("B 收到进入", 10, || b.v.log().iter().any(|e| matches!(e, Injected::Move { .. }))).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let last = b.v.log().iter().rev().find_map(|e| if let Injected::Move { x, y } = e { Some((*x, *y)) } else { None }).unwrap();
    b.v.clear_log();

    // 弓字形走：第 k 步在 (x0 + 列, y0 + 行)，偶数行往右、奇数行往左，每个位置只出现一次。
    // 离进来的那条边留 20 像素，往回走时不会从屏边交回去
    const ROW: i64 = 1500;
    let (x0, y0) = (last.0 as i64 + 20, last.1 as i64);
    let pos = |k: i64| -> (i64, i64) {
        let (r, c) = (k / (ROW + 1), k % (ROW + 1));
        if c == ROW {
            return (x0 + if r % 2 == 0 { ROW - 1 } else { 0 }, y0 + r + 1);
        }
        (x0 + if r % 2 == 0 { c } else { ROW - 1 - c }, y0 + r)
    };
    let step_of = |x: i64, y: i64| -> Option<i64> {
        let r = y - y0;
        if r < 0 {
            return None;
        }
        let c = if r % 2 == 0 { x - x0 } else { ROW - 1 - (x - x0) };
        // 每行开头那一步其实是上一行末尾的「下移一格」
        if c == 0 && r > 0 && pos(r * (ROW + 1) - 1) == (x, y) {
            return Some(r * (ROW + 1) - 1);
        }
        (0..ROW).contains(&c).then_some(r * (ROW + 1) + c)
    };

    let start = Instant::now();
    let drv = drive_air(sc.clone(), air.clone(), seed + 700, start);
    let probe = std::env::var("SIM_PROBE").is_ok().then(|| a.h.probe("B", (secs * 1000.0) as u64, false));
    let input = std::env::args().any(|a| a == "--input");
    let mut wheels: Vec<Instant> = Vec::new();
    let mut sent: Vec<Instant> = Vec::new();
    let mut iv = tokio::time::interval(Duration::from_millis(8));
    let mut prev = (-20i64, 0i64);
    let mut k = 0i64;
    while start.elapsed().as_secs_f64() < secs {
        iv.tick().await;
        let p = pos(k);
        let rel = (p.0 - x0, p.1 - y0);
        let (dx, dy) = (rel.0 - prev.0, rel.1 - prev.1);
        prev = rel;
        sent.push(Instant::now());
        ha.on_motion(0, 0, dx as f64, dy as f64);
        k += 1;
        // --input：边移动边滚轮（每 0.3 秒一格），看点击、滚轮、按键会不会把后面的移动拖住
        if input && k % 37 == 0 {
            wheels.push(Instant::now());
            ha.on_wheel(0, 120);
        }
    }
    drv.abort();
    if let Some(p) = probe {
        if let Ok(v) = p.await {
            let paths: Vec<_> = v["paths"].as_array().map(|a| a.iter().map(|p| format!("{} p50={} p99={} max={} loss={}", p["via"], p["p50"], p["p99"], p["max"], p["lossPct"])).collect()).unwrap_or_default();
            eprintln!("probe paths: {paths:#?}\nrace: {}\ntimeline: {}", v["race"], v["timeline"]);
        }
    }
    // 断网场景结束后再等一会儿，让迟到的都到
    tokio::time::sleep(Duration::from_millis(if sc.outage.is_some() { 6000 } else { 1500 })).await;
    if std::env::var("SIM_DEBUG").is_ok() {
        let st = serde_json::to_value(a.h.status()).unwrap();
        let devs: Vec<_> = a.h.devices().iter().map(|d| serde_json::json!({ "name": d.name, "online": d.online, "link": d.link, "backup": d.backup })).collect();
        eprintln!("A focus={} edge={} devices={}", st["focus"], st["edge"], serde_json::json!(devs));
        let bs = serde_json::to_value(b.h.status()).unwrap();
        eprintln!("B controlledBy={} loop={}", bs["controlledBy"], bs["loop"]);
        let moves: Vec<_> = b.v.timed_log().iter().filter_map(|(t, e)| matches!(e, Injected::Move { .. }).then(|| t.duration_since(start).as_secs_f64())).collect();
        eprintln!("B moves: {} last at {:.2}s", moves.len(), moves.last().copied().unwrap_or(0.0));
        for (n, o) in [(&a, "B"), (&b, "A")] {
            let v = n.h.probe(o, 1000, false).await.unwrap();
            let p: Vec<_> = v["paths"].as_array().map(|a| a.iter().map(|p| format!("{}#{} main={} p50={}", p["via"], p["conn"], p["main"], p["p50"])).collect()).unwrap_or_default();
            eprintln!("probe → {o}: {p:?}");
        }
    }
    let log = b.v.timed_log();
    let mut lat: Vec<f64> = Vec::new();
    let mut done = 0i64; // 已经到了的步数
    let mut freeze = 0f64; // 鼠标停住最久的一次（毫秒）
    let mut last_t = start;
    for (t, e) in &log {
        let Injected::Move { x, y } = e else { continue };
        let Some(s) = step_of(*x as i64, *y as i64) else { continue };
        if s < done || s as usize >= sent.len() {
            continue;
        }
        for j in done..=s {
            lat.push(t.saturating_duration_since(sent[j as usize]).as_secs_f64() * 1000.0);
        }
        if *t > start && done > 0 {
            freeze = freeze.max(t.saturating_duration_since(last_t).as_secs_f64() * 1000.0);
        }
        last_t = *t;
        done = s + 1;
    }
    if std::env::var("SIM_DEBUG").is_ok() {
        // 每 5 秒一段的中位延迟
        let mut seg: Vec<Vec<f64>> = vec![Vec::new(); (secs / 5.0).ceil() as usize + 1];
        for (j, l) in lat.iter().enumerate() {
            let w = (sent[j].duration_since(start).as_secs_f64() / 5.0) as usize;
            let k = w.min(seg.len() - 1);
            seg[k].push(*l);
        }
        let med: Vec<String> = seg.iter_mut().map(|v| format!("{:.0}", pct(v, 0.5))).collect();
        eprintln!("p50 per 5 s: {}", med.join(" "));
    }
    // 第 i 格滚轮发出 → 到
    let got: Vec<Instant> = log.iter().filter_map(|(t, e)| matches!(e, Injected::Wheel { .. }).then_some(*t)).collect();
    let mut wl: Vec<f64> = wheels.iter().zip(&got).map(|(s, t)| t.saturating_duration_since(*s).as_secs_f64() * 1000.0).collect();
    let n = sent.len() as i64;
    let lp = serde_json::to_value(b.h.status()).unwrap()["loop"].clone();
    let r = |x: f64| (x * 10.0).round() / 10.0;
    let mean = if lat.is_empty() { f64::NAN } else { lat.iter().sum::<f64>() / lat.len() as f64 };
    let over100 = lat.iter().filter(|&&x| x > 100.0).count();
    let v = serde_json::json!({
        "scenario": sc.name, "race": race, "steps": n, "arrived": done,
        "mean": r(mean), "p50": r(pct(&mut lat, 0.5)), "p95": r(pct(&mut lat, 0.95)), "p99": r(pct(&mut lat, 0.99)), "max": r(pct(&mut lat, 1.0)),
        "over100ms": over100, "longestFreezeMs": r(freeze),
        "wheels": wheels.len(), "wheelsArrived": got.len(), "wheelP99": r(pct(&mut wl, 0.99)), "wheelMax": r(pct(&mut wl, 1.0)),
        "btFirst": lp["btFirst"], "btHeld": lp["btHeld"], "udpHeld": lp["udpHeld"], "tcpFirst": lp["tcpFirst"], "udpFirst": lp["udpFirst"],
    });
    a.h.shutdown();
    b.h.shutdown();
    for t in tasks.drain(..) {
        t.abort();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    v
}

struct Log(Instant);
impl log::Log for Log {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Info
    }
    fn log(&self, r: &log::Record) {
        eprintln!("{:8.3} {} {}", self.0.elapsed().as_secs_f64(), r.target(), r.args());
    }
    fn flush(&self) {}
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    if std::env::var("SIM_DEBUG").is_ok() {
        let _ = log::set_logger(Box::leak(Box::new(Log(Instant::now()))));
        log::set_max_level(log::LevelFilter::Info);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let secs = args.iter().find_map(|a| a.parse::<f64>().ok()).unwrap_or(15.0);
    let pick: Vec<&String> = args.iter().filter(|a| a.parse::<f64>().is_err() && *a != "--input").collect();
    let mut rows = Vec::new();
    for (i, sc) in scenarios().into_iter().enumerate() {
        if !pick.is_empty() && !pick.iter().any(|p| *p == sc.name) {
            continue;
        }
        let seed = 1000 + i as u64 * 10_000;
        let off = run(&sc, false, secs, seed).await;
        println!("{off}");
        let on = run(&sc, true, secs, seed).await;
        println!("{on}");
        rows.push((sc, off, on));
    }
    println!();
    println!("| 情况 | 只走 Wi-Fi p50 / p99 / 最长 ms | Wi-Fi+蓝牙同时发 p50 / p99 / 最长 ms | 最长停顿 只Wi-Fi → 双发 | 蓝牙先到 |");
    println!("|---|---|---|---|---|");
    for (sc, a, b) in rows {
        let f = |v: &serde_json::Value| format!("{} / {} / {}", v["p50"], v["p99"], v["max"]);
        println!("| {} | {} | {} | {} → {} | {} |", sc.zh, f(&a), f(&b), a["longestFreezeMs"], b["longestFreezeMs"], b["btFirst"]);
    }
}
