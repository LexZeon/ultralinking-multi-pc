//! 端到端：同一进程里起两台（三台）「电脑」，走真实的 TCP + Noise，键鼠用虚拟平台。
//! 覆盖：配对（对的码、错的码）、自动摆放和排列同步、推边交接、键鼠转发、推回来、急停、断线回收、重连。

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ultralinking_core::engine::{Config, Handle, Notice};
use ultralinking_core::geometry::Display;
use ultralinking_core::input::virt::{Injected, Virtual};
use ultralinking_core::input::Platform;

struct Node {
    h: Handle,
    v: Arc<Virtual>,
    notes: Arc<Mutex<Vec<Notice>>>,
    dir: std::path::PathBuf,
}

fn disp(id: &str, w: u32, h: u32, x: i32, y: i32, scale: f64) -> Display {
    Display { id: id.into(), name: id.into(), width: w, height: h, x, y, physical_mm: [600, 340], scale }
}

async fn node(name: &str, dir: std::path::PathBuf, displays: Vec<Display>) -> Node {
    node_os(name, dir, displays, "windows").await
}

async fn node_os(name: &str, dir: std::path::PathBuf, displays: Vec<Display>, os: &'static str) -> Node {
    node_extra(name, dir, displays, os, Arc::new(ultralinking_core::perms::NoExtra)).await
}

async fn node_extra(name: &str, dir: std::path::PathBuf, displays: Vec<Display>, os: &'static str, extra: Arc<dyn ultralinking_core::perms::Extra>) -> Node {
    let v = Arc::new(Virtual::with_os(displays, os));
    let notes = Arc::new(Mutex::new(Vec::new()));
    let n2 = notes.clone();
    let mut cfg = Config::new(dir.clone(), name.into(), v.clone(), Box::new(move |n| n2.lock().unwrap().push(n)));
    cfg.port = 0;
    cfg.beacon_port = 0;
    cfg.mdns = false;
    cfg.clipboard = false;
    cfg.extra_perms = extra;
    let h = ultralinking_core::start(cfg).await.unwrap();
    Node { h, v, notes, dir }
}

/// 启动前就有一块接着但没启用的显示器
async fn node_idle(name: &str, dir: std::path::PathBuf, displays: Vec<Display>, idle: &str) -> Node {
    let v = Arc::new(Virtual::with_os(displays, "windows"));
    v.idle.lock().unwrap().push(Display { id: "X".into(), name: idle.into(), width: 2560, height: 1440, x: 0, y: 0, physical_mm: [600, 340], scale: 1.0 });
    let notes = Arc::new(Mutex::new(Vec::new()));
    let n2 = notes.clone();
    let mut cfg = Config::new(dir.clone(), name.into(), v.clone(), Box::new(move |n| n2.lock().unwrap().push(n)));
    cfg.port = 0;
    cfg.beacon_port = 0;
    cfg.mdns = false;
    cfg.clipboard = false;
    let h = ultralinking_core::start(cfg).await.unwrap();
    Node { h, v, notes, dir }
}

fn tmpdir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("ulpc-test-{tag}-{}-{}", std::process::id(), Instant::now().elapsed().as_nanos()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// 读电脑数据文件夹里的一个文件（写盘是排队的，先等写完）
fn saved(p: std::path::PathBuf) -> std::io::Result<String> {
    ultralinking_core::disk::flush(Duration::from_secs(5));
    std::fs::read_to_string(p)
}

fn saved_there(p: std::path::PathBuf) -> bool {
    ultralinking_core::disk::flush(Duration::from_secs(5));
    p.exists()
}

async fn until<F: FnMut() -> bool>(what: &str, mut f: F) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(8), "等不到：{what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// 用户按完显示器的按钮（这期间没碰键鼠），手回到这台的键鼠上。平时不勤问显示器（一问它的菜单就关），
/// 人回来时各台才看一眼显示器
async fn user_back(n: &Node) {
    use std::sync::atomic::Ordering::Relaxed;
    n.v.idle_time.store(5_000, Relaxed);
    tokio::time::sleep(Duration::from_millis(700)).await;
    n.v.idle_time.store(0, Relaxed);
}

fn addr(n: &Node) -> SocketAddr {
    format!("127.0.0.1:{}", n.h.status().port).parse().unwrap()
}

fn introduce(a: &Node, b: &Node) {
    let s = b.h.status();
    let d = &b.h.devices()[0];
    a.h.add_peer_address(&s.id, &d.name, &d.os, addr(b));
}

async fn pair(a: &Node, b: &Node) {
    introduce(a, b);
    let bid = b.h.status().id;
    until("A 发现 B", || a.h.found().iter().any(|f| f.id == bid)).await;
    a.h.pair(&bid);
    let code = {
        let mut code = None;
        until("B 显示配对码", || {
            code = b.notes.lock().unwrap().iter().find_map(|n| match n {
                Notice::PairCode { code, .. } => Some(code.clone()),
                _ => None,
            });
            code.is_some()
        })
        .await;
        code.unwrap()
    };
    until("A 等输入", || a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::PairWaiting { .. }))).await;
    a.h.pair_code(&code);
    for n in [a, b] {
        until("配对完成", || n.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::PairDone { ok: true, .. }))).await;
    }
    n_clear(a);
    n_clear(b);
}

fn n_clear(n: &Node) {
    n.notes.lock().unwrap().clear();
}

fn online(n: &Node, id: &str) -> bool {
    n.h.devices().iter().any(|d| d.id == id && d.online)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pair_cross_and_return() {
    let _ = env_logger_init();
    // A：Windows 风格，150% 缩放；B：Mac 风格
    let a = node("A", tmpdir("a"), vec![disp("1", 2880, 1800, 0, 0, 1.5)]).await;
    let b = node_os("B", tmpdir("b"), vec![disp("1", 1512, 982, 0, 0, 1.0)], "macos").await;
    let (aid, bid) = (a.h.status().id, b.h.status().id);

    // —— 错的码：失败，不记住对方 ——
    introduce(&a, &b);
    until("A 发现 B", || a.h.found().iter().any(|f| f.id == bid)).await;
    a.h.pair(&bid);
    until("B 显示码", || b.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::PairCode { .. }))).await;
    until("A 等输入", || a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::PairWaiting { .. }))).await;
    let real = b.notes.lock().unwrap().iter().find_map(|n| if let Notice::PairCode { code, .. } = n { Some(code.clone()) } else { None }).unwrap();
    let wrong = format!("{:06}", (real.parse::<u32>().unwrap() + 1) % 1_000_000);
    a.h.pair_code(&wrong);
    for n in [&a, &b] {
        until("错码失败", || n.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::PairDone { ok: false, .. }))).await;
    }
    assert_eq!(a.h.devices().len(), 1);
    assert_eq!(b.h.devices().len(), 1);
    n_clear(&a);
    n_clear(&b);

    // —— 对的码 ——
    let t = Instant::now();
    pair(&a, &b).await;
    until("A 连上 B", || online(&a, &bid)).await;
    until("B 连上 A", || online(&b, &aid)).await;
    println!("配对到连上：{:?}", t.elapsed());
    // 发起方自动把 B 摆在右边，并同步给 B
    until("排列同步到 B", || b.h.layout().is_some_and(|l| l["devices"].as_array().is_some_and(|d| d.len() == 2))).await;
    let la = a.h.layout().unwrap();
    let pb = la["devices"].as_array().unwrap().iter().find(|d| d["id"] == bid.as_str()).unwrap().clone();
    // v3：按实际物理大小摆，A 的屏 600 毫米宽 = 2400 单位
    assert_eq!((pb["x"].as_i64(), pb["y"].as_i64()), (Some(2400), Some(0)));
    assert!(a.h.status().collab && b.h.status().collab, "配对成功后自动打开协同");

    // —— 推右边 → 到 B ——
    let hub = a.v.hub().expect("A 的钩子");
    until("A 的边生效", || {
        hub.on_motion(2879, 900, 4.0, 0.0);
        hub.grabbed()
    })
    .await;
    until("B 收到进入", || b.v.log().iter().any(|e| matches!(e, Injected::Move { x: 0, .. }))).await;
    // 排列按实际物理大小（两块屏都约 600 毫米宽）：A 的 y=900（1800 高的一半）→ B 的一半附近（982 高）
    let entry_y = b.v.log().iter().find_map(|e| if let Injected::Move { x: 0, y } = e { Some(*y) } else { None }).unwrap();
    assert!((entry_y - 472).abs() <= 2, "落点 {entry_y}");
    until("A 显示焦点在 B", || a.h.status().focus.as_deref() == Some(bid.as_str())).await;
    until("B 知道被 A 控制", || b.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;

    // 位移：A 的 1.5 原生像素 = 1 逻辑点 = B 的 1 点
    b.v.clear_log();
    hub.on_motion(0, 0, 15.0, -30.0);
    until("B 移动", || b.v.log().contains(&Injected::Move { x: 10, y: entry_y - 20 })).await;

    // 键盘：Windows 的 Ctrl 到 Mac 变成 ⌘（HID 0xE3）
    hub.on_key(0xE0, true);
    hub.on_key(0x06, true);
    hub.on_key(0x06, false);
    hub.on_key(0xE0, false);
    until("B 收到 ⌘C", || {
        let l = b.v.log();
        l.contains(&Injected::Key { hid: 0xE3, down: true }) && l.contains(&Injected::Key { hid: 0x06, down: false }) && l.contains(&Injected::Key { hid: 0xE3, down: false })
    })
    .await;
    hub.on_button(0, true);
    hub.on_button(0, false);
    hub.on_wheel(0, -120);
    until("B 收到点击和滚轮", || b.v.log().contains(&Injected::Wheel { dx: 0, dy: -120 })).await;

    // —— 延迟：1000 次移动，从钩子到对方注入 ——
    b.v.clear_log();
    let mut sent = Vec::new();
    for _ in 0..1000 {
        sent.push(Instant::now());
        hub.on_motion(0, 0, 1.5, 0.0); // 对方正好走 1 点
        tokio::time::sleep(Duration::from_micros(500)).await;
    }
    // 忙的时候积着的移动会合成一次注入：看光标走到了哪，不数注入了几次
    let at = |e: &Injected| if let Injected::Move { x, .. } = e { *x } else { i32::MIN };
    until("1000 次都走到了", || b.v.timed_log().last().is_some_and(|g| at(&g.1) == 1010)).await;
    let got = b.v.timed_log();
    let mut next = got.iter().peekable();
    let mut lat: Vec<f64> = Vec::new();
    for (i, s) in sent.iter().enumerate() {
        while next.peek().is_some_and(|g| at(&g.1) < 11 + i as i32) {
            next.next();
        }
        lat.push((next.peek().expect("走到了").0 - *s).as_secs_f64() * 1000.0);
    }
    lat.sort_by(|x, y| x.total_cmp(y));
    let p50 = lat[lat.len() / 2];
    let p99 = lat[lat.len() * 99 / 100];
    println!("本机回环延迟：p50 {p50:.3} ms，p99 {p99:.3} ms，最大 {:.3} ms", lat.last().unwrap());
    assert!(p99 < 8.0, "p99 {p99} ms 超过 8 ms");
    // 每次位移 TCP、UDP 各一份，用先到的；另一份丢掉，不会重复移动
    let ls = b.h.status().loop_stats;
    println!("位移先到：UDP {} 次，TCP {} 次，等点击 {} 次", ls.udp_first, ls.tcp_first, ls.udp_held);
    assert!(ls.udp_first > 0, "{ls:?}");

    // —— 推回左边 → 回到 A ——
    hub.on_motion(0, 0, -3000.0, 0.0);
    until("回到 A", || !hub.grabbed()).await;
    let (cx, cy) = a.v.cursor();
    let want = ((entry_y - 20) as f64 + 0.5) * 1559.0 / 982.0 * 1800.0 / 1500.0;
    assert!(cx == 2879 && (cy as f64 - want).abs() <= 3.0, "从 B 回到 A 的右边缘同一高度：{cx},{cy}（应约 {want:.0}）");
    until("B 不再被控", || b.h.status().controlled_by.is_none()).await;
    assert!(a.h.status().focus.is_none());

    // —— 急停 ——
    until("再过去", || {
        hub.on_motion(2879, 500, 4.0, 0.0);
        hub.grabbed()
    })
    .await;
    until("B 被控", || b.h.status().controlled_by.is_some()).await;
    hub.on_key(0xE0, true);
    hub.on_key(0xE2, true);
    hub.on_key(0xE2 - 0xE2 + 0x29, true); // Esc
    until("急停回到本机", || !hub.grabbed()).await;
    until("B 松开所有键", || b.h.status().controlled_by.is_none()).await;
    let l = b.v.log();
    assert!(l.contains(&Injected::Key { hid: 0xE3, down: false }), "Ctrl→⌘ 被松开");
    assert!(l.contains(&Injected::Key { hid: 0xE2, down: false }), "Alt 被松开");
    hub.on_key(0x29, false);
    hub.on_key(0xE2, false);
    hub.on_key(0xE0, false);

    // —— 关掉协同：边失效 ——
    a.h.set_collab(false);
    until("关掉", || !a.h.status().collab).await;
    assert!(!hub.on_motion(2879, 500, 4.0, 0.0));
    a.h.set_collab(true);
    until("打开", || a.h.status().collab).await;

    // —— 控制中 B 断线：A 立刻收回 ——
    until("再过去", || {
        hub.on_motion(2879, 500, 4.0, 0.0);
        hub.grabbed()
    })
    .await;
    b.h.shutdown();
    let t = Instant::now();
    until("B 掉线后收回控制", || !hub.grabbed()).await;
    println!("断线到收回：{:?}", t.elapsed());
    until("A 看到 B 离线", || !online(&a, &bid)).await;

    // —— B 重启（端口变了），被重新发现后自动重连 ——
    let b2 = node_os("B", b.dir.clone(), vec![disp("1", 1512, 982, 0, 0, 1.0)], "macos").await;
    assert_eq!(b2.h.status().id, bid, "身份保留");
    let t = Instant::now();
    introduce(&a, &b2);
    introduce(&b2, &a);
    until("重连", || online(&a, &bid) && online(&b2, &aid)).await;
    println!("重新发现到重连：{:?}", t.elapsed());
    assert!(t.elapsed() < Duration::from_secs(2), "重连超过 2 秒");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_brush_right_after_crossing_does_not_bounce() {
    // 12-30 真机：路上卡一下，刚到对面就擦到来的那条边，33 秒里来回弹了 8 次
    let a = node("A", tmpdir("bra"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("brb"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let aid = a.h.status().id;
    pair(&a, &b).await;
    let hub = a.v.hub().unwrap();
    until("到 B", || {
        hub.on_motion(1919, 500, 5.0, 0.0);
        hub.grabbed()
    })
    .await;
    until("B 被控", || b.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    // 手抖一下、或积着的位移一次到齐
    hub.on_motion(0, 0, -3.0, 0.0);
    hub.on_motion(0, 0, -300.0, 0.0);
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(hub.grabbed(), "擦一下就弹回来了");
    // 真想回来：接着推就回
    let t = Instant::now();
    until("回到 A", || {
        if hub.grabbed() {
            hub.on_motion(0, 0, -3.0, 0.0);
        }
        !hub.grabbed()
    })
    .await;
    assert!(t.elapsed() < Duration::from_millis(500), "回来太慢：{:?}", t.elapsed());
    // 刚回来，往外擦一下也不再过去
    assert!(!hub.on_motion(1919, 500, 5.0, 0.0), "刚回来又弹过去");
    assert!(!hub.grabbed());
    a.h.shutdown();
    b.h.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_in_a_row_hands_over() {
    // A | B | C 一字排开：A 的键鼠穿过 B 到 C，再一路回来；A 和 C 不挨着，光标不能直接跳
    let a = node("A", tmpdir("3a"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("3b"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let c = node("C", tmpdir("3c"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let (aid, bid, cid) = (a.h.status().id, b.h.status().id, c.h.status().id);
    pair(&a, &b).await;
    pair(&a, &c).await;
    // B 和 C 不用再配对：A 会把它们互相介绍（Peers），之后自己连上
    introduce(&b, &c);
    for (n, ids) in [(&a, [&bid, &cid]), (&b, [&aid, &cid]), (&c, [&aid, &bid])] {
        until("全部连上", || ids.iter().all(|id| online(n, id))).await;
    }
    a.h.set_layout(serde_json::json!({"version":2,"devices":[{"id":aid,"x":0,"y":0},{"id":bid,"x":1920,"y":0},{"id":cid,"x":3840,"y":0}],"links":{"disabled":[]}}));
    for n in [&b, &c] {
        until("排列同步", || n.h.layout().is_some_and(|l| l["devices"][2]["x"] == 3840)).await;
    }
    let hub = a.v.hub().unwrap();
    until("到 B", || {
        hub.on_motion(1919, 300, 5.0, 0.0);
        hub.grabbed()
    })
    .await;
    until("B 被控", || b.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    hub.on_motion(0, 0, 5000.0, 0.0);
    until("交给 C", || c.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    until("B 释放", || b.h.status().controlled_by.is_none()).await;
    assert!(c.v.log().contains(&Injected::Move { x: 0, y: 300 }));
    assert_eq!(a.h.status().focus.as_deref(), Some(cid.as_str()));
    hub.on_key(0x04, true);
    hub.on_key(0x04, false);
    until("C 收到按键", || c.v.log().contains(&Injected::Key { hid: 0x04, down: false })).await;
    // C 的右边没有电脑：推不出去
    hub.on_motion(0, 0, 5000.0, 0.0);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(a.h.status().focus.as_deref(), Some(cid.as_str()));
    // 一路回来
    // 每次刚过来就往回：要连着推一小会儿（真鼠标本来就是一串小位移）
    until("回到 B", || {
        if b.h.status().controlled_by.is_none() {
            hub.on_motion(0, 0, -5000.0, 0.0);
        }
        b.h.status().controlled_by.is_some()
    })
    .await;
    until("回到 A", || {
        if hub.grabbed() {
            hub.on_motion(0, 0, -5000.0, 0.0);
        }
        !hub.grabbed()
    })
    .await;
    assert_eq!(a.v.cursor(), (1919, 300));

    // 断开 A|B 那条连接：A 推不过去了
    let k = if format!("{aid}/1") < format!("{bid}/1") { format!("{aid}/1|{bid}/1") } else { format!("{bid}/1|{aid}/1") };
    a.h.set_layout(serde_json::json!({"version":2,"devices":[{"id":aid,"x":0,"y":0},{"id":bid,"x":1920,"y":0},{"id":cid,"x":3840,"y":0}],"links":{"disabled":[k]}}));
    // 等新排列生效（机器忙时可能要多几毫秒）
    until("断开生效", || !hub.on_motion(1919, 300, 5.0, 0.0) && !hub.grabbed() || {
        hub.release(None);
        false
    })
    .await;

    // 地图总览：直接操控不挨着的 C
    a.h.take_control(&cid);
    until("直接到 C", || c.h.status().controlled_by.is_some()).await;
    assert!(c.v.log().contains(&Injected::Move { x: 960, y: 540 }));
    let _ = a.v.displays();
}

fn env_logger_init() {}

/// 命令行走的路：本机控制接口 + 对方事先放好的配对码，一条命令配对，再用测试推边交接、急停
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn control_pair_preset_and_push() {
    use serde_json::json;
    use ultralinking_core::control::{preset_pair_code, request};
    let a = node_os("A", tmpdir("ca"), vec![disp("1", 1920, 1080, 0, 0, 1.0)], "macos").await;
    let b = node_os("B", tmpdir("cb"), vec![disp("1", 1920, 1080, 0, 0, 1.0)], "windows").await;
    let (ad, bd) = (a.dir.clone(), b.dir.clone());
    let bid = b.h.status().id;
    let req = |d: std::path::PathBuf, c: &'static str, v: serde_json::Value| tokio::task::spawn_blocking(move || request(&d, c, v));
    // 令牌不对被拒
    let info: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(ad.join("control.json")).unwrap()).unwrap();
    assert!(info["port"].as_u64().unwrap() > 0);
    preset_pair_code(&bd, "318642", 10).unwrap();
    let r = req(ad.clone(), "pair", json!({ "id": bid, "code": "318642", "addr": addr(&b).to_string(), "name": "B", "os": "windows" })).await.unwrap().unwrap();
    assert_eq!(r["ok"], true);
    until("一条命令配对完成", || a.h.devices().iter().any(|d| d.id == bid && d.online)).await;
    assert!(!bd.join("pair-preset.json").exists(), "预设码用过即删");
    assert!(b.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::PairCode { code, .. } if code == "318642")));
    let s = req(ad.clone(), "status", json!({})).await.unwrap().unwrap();
    assert_eq!(s["status"]["collab"], true);
    until("A 有通往 B 的边", || {
        let ad = ad.clone();
        std::thread::spawn(move || request(&ad, "testPush", json!({ "side": "right" }))).join().unwrap().unwrap();
        std::thread::sleep(Duration::from_millis(20));
        a.h.status().focus.as_deref() == Some(bid.as_str())
    })
    .await;
    req(ad.clone(), "testMove", json!({ "dx": 10, "dy": 0 })).await.unwrap().unwrap();
    until("B 收到移动", || b.v.log().iter().any(|e| matches!(e, Injected::Move { .. }))).await;
    req(ad.clone(), "release", json!({})).await.unwrap().unwrap();
    until("急停回本机", || a.h.status().focus.is_none()).await;
    let bad = std::net::TcpStream::connect(("127.0.0.1", info["port"].as_u64().unwrap() as u16)).unwrap();
    {
        use std::io::{BufRead, Write};
        let mut w = &bad;
        w.write_all(b"{\"token\":\"x\",\"cmd\":\"status\"}\n").unwrap();
        let mut l = String::new();
        std::io::BufReader::new(&bad).read_line(&mut l).unwrap();
        assert!(l.contains("badToken"));
    }
    a.h.shutdown();
    b.h.shutdown();
}

/// 看屏 + 在画面上直接操作：A 看 B 的屏（B 是不挨着的电脑也可以），收到画面、按节奏确认；
/// 在画面上点一下 → B 的光标跳到对应位置并按下；B 关掉协同 → 画面停、操作结束。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn watch_and_operate_on_picture() {
    use ultralinking_core::engine::ViewInput;
    use ultralinking_core::screen::Want;
    let a = node("A", tmpdir("wa"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node_os("B", tmpdir("wb"), vec![disp("7", 1600, 1000, 0, 0, 1.0)], "macos").await;
    let bid = b.h.status().id;
    pair(&a, &b).await;
    until("A 连上 B", || online(&a, &bid)).await;

    // 界面收画面：记下来，收到就确认（模拟界面画完）
    let frames = Arc::new(Mutex::new(Vec::<(String, String, u32, u32, usize, Option<[f32; 2]>)>::new()));
    let f2 = frames.clone();
    let h2 = a.h.clone();
    a.h.set_frame_sink(Some(Arc::new(move |f: ultralinking_core::engine::FrameOut| {
        f2.lock().unwrap().push((f.dev.to_string(), f.display.to_string(), f.frame.w, f.frame.h, f.frame.jpeg.len(), f.frame.cursor));
        h2.frame_ack(f.dev, f.display);
    })));
    let t = Instant::now();
    a.h.watch(&bid, "7", Want { max_w: 400, max_h: 400, fps: 30, region: None });
    until("收到 B 的画面", || frames.lock().unwrap().len() >= 5).await;
    println!("首帧到 5 帧：{:?}", t.elapsed());
    {
        let f = frames.lock().unwrap();
        assert!(f.iter().all(|x| x.0 == bid && x.1 == "7" && (x.2, x.3) == (400, 250) && x.4 > 100));
    }
    until("B 知道自己被看着", || b.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::Watched { names } if names == &["A".to_string()]))).await;

    // 放大：只要左上角四分之一，清晰度更高
    a.h.watch(&bid, "7", Want { max_w: 800, max_h: 800, fps: 30, region: Some([0.0, 0.0, 0.5, 0.5]) });
    until("区域画面", || frames.lock().unwrap().last().is_some_and(|x| (x.2, x.3) == (800, 500))).await;

    // 在画面上点 (0.25, 0.5) → B 的 (400, 500)
    b.v.clear_log();
    a.h.view_input(&bid, ViewInput::Point { display: "7".into(), nx: 0.25, ny: 0.5 });
    a.h.view_input(&bid, ViewInput::Point { display: "7".into(), nx: 0.5, ny: 0.5 });
    a.h.view_input(&bid, ViewInput::Button { b: 0, down: true });
    a.h.view_input(&bid, ViewInput::Button { b: 0, down: false });
    a.h.view_input(&bid, ViewInput::Key { hid: 0x04, down: true });
    until("B 收到操作", || b.v.log().iter().any(|e| matches!(e, Injected::Key { hid: 0x04, down: true }))).await;
    let log = b.v.log();
    assert!(log.contains(&Injected::Move { x: 400, y: 500 }), "{log:?}");
    assert!(log.contains(&Injected::Move { x: 800, y: 500 }), "{log:?}");
    assert!(log.contains(&Injected::Button { b: 0, down: true }));
    until("B 显示被操控", || b.h.status().controlled_by.is_some()).await;

    // 结束操作：按着的键松开，B 收回
    a.h.view_input(&bid, ViewInput::End);
    until("B 松开按键", || b.v.log().iter().any(|e| matches!(e, Injected::Key { hid: 0x04, down: false }))).await;
    until("B 不再被操控", || b.h.status().controlled_by.is_none()).await;

    // B 关协同：不再发画面，A 被告知
    a.h.view_input(&bid, ViewInput::Point { display: "7".into(), nx: 0.1, ny: 0.1 });
    until("又接管", || b.h.status().controlled_by.is_some()).await;
    b.h.set_collab(false);
    until("A 的操作结束", || a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::ViewEnded { .. }))).await;
    until("B 不再被看", || b.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::Watched { names } if names.is_empty()))).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let n = frames.lock().unwrap().len();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(frames.lock().unwrap().len(), n, "关了协同还在发画面");

    // 再看：被拒绝，原因是没开协同
    a.h.watch(&bid, "7", Want { max_w: 400, max_h: 400, fps: 5, region: None });
    until("被拒绝", || a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::WatchError { reason, .. } if reason == "collabOff"))).await;

    // 看本机自己的屏也行（总览里本机那块）
    let aid = a.h.status().id;
    a.h.watch(&aid, "1", Want { max_w: 192, max_h: 192, fps: 10, region: None });
    until("本机画面", || frames.lock().unwrap().iter().any(|x| x.0 == aid && x.2 == 192)).await;
    a.h.unwatch(&aid, "1");
}

/// 旧原型留下的示例排列（里面没有任何真电脑）不能挡住配对后的自动摆放
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_sample_layout_is_replaced_on_pair() {
    let da = tmpdir("sa");
    std::fs::create_dir_all(&da).unwrap();
    std::fs::write(
        da.join("layout.json"),
        r#"{"version":2,"devices":[{"id":"studio-pc","x":0,"y":0,"pose":null},{"id":"macbook","x":2560,"y":1440,"pose":null}],"groups":[{"id":"g","name":"测试组","members":["studio-pc","macbook"]}],"links":{"disabled":["imac/builtin|travel/builtin"]}}"#,
    )
    .unwrap();
    let a = node("A", da, vec![disp("1", 3840, 2400, 0, 0, 2.5)]).await;
    let b = node_os("B", tmpdir("sb"), vec![disp("2", 1280, 720, 0, 0, 1.0)], "macos").await;
    pair(&a, &b).await;
    let (aid, bid) = (a.h.status().id, b.h.status().id);
    until("排列里有两台真电脑", || {
        let l = a.h.layout().unwrap_or_default();
        let ids: Vec<String> = l["devices"].as_array().map(|v| v.iter().map(|d| d["id"].as_str().unwrap_or("").to_string()).collect()).unwrap_or_default();
        ids.contains(&aid) && ids.contains(&bid) && ids.len() == 2
    })
    .await;
    until("B 也收到", || b.h.layout().is_some_and(|l| l["devices"].as_array().is_some_and(|v| v.len() == 2))).await;
    until("A 有通往 B 的边", || {
        a.h.test_push(ultralinking_core::geometry::Side::Right);
        std::thread::sleep(Duration::from_millis(20));
        a.h.status().focus.as_deref() == Some(bid.as_str())
    })
    .await;
    a.h.shutdown();
    b.h.shutdown();
}

/// 第三台只和中间那台配对：它发来的排列里没有第一台，中间那台要把第一台留住
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn third_computer_keeps_existing_neighbours() {
    use ultralinking_core::geometry::Side;
    let a = node("A", tmpdir("ka"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node_os("B", tmpdir("kb"), vec![disp("1", 1280, 720, 0, 0, 1.0)], "macos").await;
    let c = node("C", tmpdir("kc"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    pair(&a, &b).await; // B 放在 A 右边
    let (aid, bid, cid) = (a.h.status().id, b.h.status().id, c.h.status().id);
    pair(&c, &a).await; // C 发起：它的排列里只有 C 和 A
    let ids = |n: &Node| -> Vec<String> {
        n.h.layout().unwrap_or_default()["devices"].as_array().map(|v| v.iter().map(|d| d["id"].as_str().unwrap_or("").to_string()).collect()).unwrap_or_default()
    };
    until("A 的排列有三台", || { let v = ids(&a); v.contains(&aid) && v.contains(&bid) && v.contains(&cid) }).await;
    until("B、C 也同步到三台", || ids(&b).len() == 3 && ids(&c).len() == 3).await;
    // A 右边仍通 B，左边通 C
    for (side, want) in [(Side::Right, bid.clone()), (Side::Left, cid.clone())] {
        until("A 推边交接", || {
            a.h.test_push(side);
            std::thread::sleep(Duration::from_millis(20));
            a.h.status().focus.as_deref() == Some(want.as_str())
        })
        .await;
        a.h.release();
        until("回本机", || a.h.status().focus.is_none()).await;
    }
    for n in [&a, &b, &c] {
        n.h.shutdown();
    }
}

/// 一台保存排列，另一台收到通知的那一刻读到的就得是新排列（面板收到通知马上去读）
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn saved_layout_visible_on_other_computer_at_notice() {
    let a = node("A", tmpdir("la"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    // B 自己搭：通知回调里立刻读 layout()，和面板一样
    let v = Arc::new(Virtual::with_os(vec![disp("1", 1280, 720, 0, 0, 1.0)], "macos"));
    let cell: Arc<std::sync::OnceLock<Handle>> = Arc::new(std::sync::OnceLock::new());
    let seen: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let notes = Arc::new(Mutex::new(Vec::new()));
    let (c2, s2, n2) = (cell.clone(), seen.clone(), notes.clone());
    let dir = tmpdir("lb");
    let mut cfg = Config::new(dir.clone(), "B".into(), v.clone(), Box::new(move |n| {
        if n == Notice::Layout {
            if let Some(h) = c2.get() {
                s2.lock().unwrap().push(h.layout().unwrap_or_default());
            }
        }
        n2.lock().unwrap().push(n);
    }));
    cfg.port = 0;
    cfg.beacon_port = 0;
    cfg.mdns = false;
    cfg.clipboard = false;
    let h = ultralinking_core::start(cfg).await.unwrap();
    cell.set(h.clone()).ok();
    let b = Node { h, v, notes, dir };
    pair(&a, &b).await;
    let bid = b.h.status().id;
    until("B 有排列", || b.h.layout().is_some_and(|l| l["devices"].as_array().is_some_and(|d| d.len() == 2))).await;
    let mut l = a.h.layout().unwrap();
    for d in l["devices"].as_array_mut().unwrap() {
        if d["id"] == bid.as_str() {
            d["y"] = 777.into();
        }
    }
    seen.lock().unwrap().clear();
    a.h.set_layout(l);
    until("B 收到通知时读到的就是新的", || {
        seen.lock().unwrap().iter().any(|l| l["devices"].as_array().unwrap().iter().any(|d| d["id"] == bid.as_str() && d["y"] == 777))
    })
    .await;
    a.h.shutdown();
    b.h.shutdown();
}

/// 用户运行中关掉了权限：要通知界面、收回键鼠、不再往外推；重新打开后恢复。断开后记下上次在线时间
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn permission_revoked_while_running_and_last_seen() {
    use std::sync::atomic::Ordering;
    use ultralinking_core::geometry::Side;
    let a = node_os("A", tmpdir("pa"), vec![disp("1", 1920, 1080, 0, 0, 1.0)], "macos").await;
    let b = node("B", tmpdir("pb"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    pair(&a, &b).await;
    let bid = b.h.status().id;
    until("A 推到 B", || {
        a.h.test_push(Side::Right);
        std::thread::sleep(Duration::from_millis(20));
        a.h.status().focus.as_deref() == Some(bid.as_str())
    })
    .await;
    a.v.trusted.store(false, Ordering::Relaxed);
    until("通知权限没了", || a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::Permission { ok: false }))).await;
    until("键鼠收回、状态显示没权限", || { let s = a.h.status(); s.focus.is_none() && !s.permission }).await;
    a.h.test_push(Side::Right);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(a.h.status().focus.is_none(), "没权限时不能往外推");
    a.v.trusted.store(true, Ordering::Relaxed);
    until("权限回来", || a.h.status().permission).await;
    until("又能推", || {
        a.h.test_push(Side::Right);
        std::thread::sleep(Duration::from_millis(20));
        a.h.status().focus.as_deref() == Some(bid.as_str())
    })
    .await;
    a.h.release();
    b.h.shutdown();
    until("B 离线且有上次在线时间", || a.h.devices().iter().any(|d| d.id == bid && !d.online && d.last_seen.is_some())).await;
    a.h.shutdown();
}


/// 假的防火墙：缺，被请求后变成放行
struct FakeFw(std::sync::atomic::AtomicBool, std::sync::atomic::AtomicU32);
impl ultralinking_core::perms::Extra for FakeFw {
    fn list(&self) -> Vec<ultralinking_core::perms::PermState> {
        vec![ultralinking_core::perms::PermState::new("firewall", self.0.load(std::sync::atomic::Ordering::Relaxed), true)]
    }
    fn request(&self, _kind: &str) {
        self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// 权限状态同步给配对的电脑；在一台上点「请求」，缺权限的那台弹授权（并告诉它的界面是谁请求的）
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn permissions_sync_and_remote_request() {
    use std::sync::atomic::Ordering;
    let a = node_os("Mac", tmpdir("ma"), vec![disp("1", 1440, 900, 0, 0, 1.0)], "macos").await;
    let fw = Arc::new(FakeFw(false.into(), 0.into()));
    let b = node_extra("Win", tmpdir("mb"), vec![disp("1", 1920, 1080, 0, 0, 1.0)], "windows", fw.clone()).await;
    a.v.trusted.store(false, Ordering::Relaxed);
    pair(&a, &b).await;
    let (aid, bid) = (a.h.status().id, b.h.status().id);
    let perm = |n: &Node, dev: &str, kind: &str| -> Option<String> {
        n.h.devices().into_iter().find(|d| d.id == dev)?.perms.into_iter().find(|p| p.kind == kind).map(|p| p.state)
    };
    until("B 看到 Mac 缺辅助功能", || perm(&b, &aid, "accessibility").as_deref() == Some("missing")).await;
    until("A 看到 Win 缺防火墙", || perm(&a, &bid, "firewall").as_deref() == Some("missing")).await;
    assert_eq!(perm(&b, &aid, "screenRecording").as_deref(), Some("ok"));
    // 在 Win 上点「在那台电脑上请求」
    b.h.request_perm(&aid, "accessibility");
    until("Mac 界面收到是谁请求的", || {
        a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::PermRequested { by, kind } if by == "Win" && kind == "accessibility"))
    })
    .await;
    // Mac 前的人打开了开关
    a.v.trusted.store(true, Ordering::Relaxed);
    until("Win 上显示已允许", || perm(&b, &aid, "accessibility").as_deref() == Some("ok")).await;
    // 反过来：在 Mac 上请 Win 放行防火墙
    a.h.request_perm(&bid, "firewall");
    until("Win 弹了一次", || fw.1.load(Ordering::Relaxed) == 1).await;
    until("Mac 上显示放行", || perm(&a, &bid, "firewall").as_deref() == Some("ok")).await;
    // 10 秒内重复请求不再弹
    a.h.request_perm(&bid, "firewall");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fw.1.load(Ordering::Relaxed), 1);
    // 本机自己点
    b.h.request_perm(&bid, "firewall");
    a.h.shutdown();
    b.h.shutdown();
}

/// 协同模式关着：不挂键鼠钩子；打开才挂，再关掉就停用
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hooks_only_while_collab_on() {
    use std::sync::atomic::Ordering;
    let a = node("A", tmpdir("ha"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!a.h.status().collab);
    assert!(!a.v.hooks_active.load(Ordering::Relaxed), "协同关着不应挂钩子");
    a.h.set_collab(true);
    until("打开协同后挂上钩子", || a.v.hooks_active.load(Ordering::Relaxed) && a.h.status().input).await;
    a.h.set_collab(false);
    until("关掉后停用", || !a.v.hooks_active.load(Ordering::Relaxed)).await;
    a.h.set_collab(true);
    until("再打开又启用", || a.v.hooks_active.load(Ordering::Relaxed)).await;
    a.h.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn away_display_is_detached_and_restored() {
    // 外接屏切到了别的电脑：在排列里标「给别的电脑用」，本机把它从桌面上摘掉；取消标记就恢复
    let a = node("A", tmpdir("away"), vec![disp("1", 1920, 1080, 0, 0, 1.0), disp("2", 2560, 1440, 1920, 0, 1.0)]).await;
    let id = a.h.status().id;
    let layout = |away: Vec<String>| serde_json::json!({"version":3,"devices":[{"id":id,"x":0,"y":0}],"away":away});
    a.h.set_layout(layout(vec![format!("{id}/2")]));
    until("外接屏被摘掉", || a.v.displays().len() == 1).await;
    // 排列里照常看得到它（别的电脑也一样）
    until("排列里还在", || a.h.devices()[0].displays.len() == 2).await;
    assert!(saved_there(a.dir.join("parked.json")));
    a.h.set_layout(layout(vec![]));
    until("恢复", || a.v.displays().len() == 2).await;
    until("记录清掉", || !saved_there(a.dir.join("parked.json"))).await;
    // 两块都标：系统不让全停，留一块开着（光标不进），其余照摘，并告诉用户
    a.h.set_layout(layout(vec![format!("{id}/1"), format!("{id}/2")]));
    until("提示留了一块", || a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::ParkFailed))).await;
    until("留一块开着", || a.v.displays().len() == 1).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(a.v.displays().len(), 1, "最后一块不能也摘掉");
    a.h.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn away_display_renumbered_by_windows_stays_away() {
    // 摘掉的外接屏被 Windows 换了编号又接回来（显示器唤醒）：认出是同一块，再摘掉，排列里不多出一块屏
    let pa = |id: &str| Display { name: "ASUS PA279".into(), ..disp(id, 3840, 2160, 1920, 0, 1.5) };
    let a = node("A", tmpdir("renum"), vec![disp("1", 1920, 1200, 0, 0, 1.0), pa("DISPLAY5")]).await;
    let id = a.h.status().id;
    a.h.set_layout(serde_json::json!({"version":3,"devices":[{"id":id,"x":0,"y":0}],"away":[format!("{id}/DISPLAY5")]}));
    until("摘掉", || a.v.displays().len() == 1).await;
    // 系统里又出现了同型号的屏，编号变成 DISPLAY7
    let mut now = a.v.displays();
    now.push(pa("DISPLAY7"));
    a.v.set_displays(now);
    until("新编号也被摘掉", || a.v.displays().len() == 1).await;
    let ids = |a: &Node| a.h.devices()[0].displays.iter().map(|d| d.id.clone()).collect::<Vec<_>>();
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    assert_eq!(ids(&a), vec!["1".to_string(), "DISPLAY5".to_string()]);
    let parked = saved(a.dir.join("parked.json")).unwrap();
    assert!(parked.contains("DISPLAY5") && !parked.contains("DISPLAY7"), "{parked}");
    a.h.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn away_display_switches_monitor_input() {
    // 外接屏（DDC/CI）：本机是 HDMI1（0x11），另一台是 DP1（0x0F）
    let a = node("A", tmpdir("ddc"), vec![disp("1", 1920, 1080, 0, 0, 1.0), disp("2", 2560, 1440, 1920, 0, 1.0)]).await;
    // 有配对的电脑才会读显示器（只有一台时没有共享屏可言）
    let b = node("B", tmpdir("ddc-b"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    pair(&a, &b).await;
    let id = a.h.status().id;
    a.h.set_collab(true);
    let input = |v: u16| a.v.inputs.lock().unwrap().insert("2".into(), v);
    let now = || a.v.inputs.lock().unwrap().get("2").copied();
    let layout = |away: Vec<String>| serde_json::json!({"version":3,"devices":[{"id":id,"x":0,"y":0}],"away":away});
    // 1. 用户先在显示器上按按钮切到另一台，再在排列里标「给别的电脑用」：记住那一路
    input(0x0F);
    a.h.set_layout(layout(vec![format!("{id}/2")]));
    until("摘掉", || a.v.displays().len() == 1).await;
    // 2. 给回本机：还不知道本机这一路，不切（也不反复读显示器去学）；用户按按钮切回本机后，读到了就记住
    a.h.set_layout(layout(vec![]));
    until("恢复", || a.v.displays().len() == 2).await;
    input(0x11);
    user_back(&a).await;
    until("记住本机这一路", || saved(a.dir.join("monitor-inputs.json")).is_ok_and(|s| s.contains("\"here\":17"))).await;
    // 3. 以后一键：标走就切到另一台，给回来就切回本机
    a.h.set_layout(layout(vec![format!("{id}/2")]));
    until("切到另一台并摘掉", || a.v.displays().len() == 1).await;
    assert_eq!(now(), Some(0x0F), "{}", saved(a.dir.join("monitor-inputs.json")).unwrap_or_default());
    a.h.set_layout(layout(vec![]));
    until("恢复", || a.v.displays().len() == 2).await;
    until("切回本机", || now() == Some(0x11)).await;
    // 软件把显示器切到了本机：读数判断不了黑屏，重新协商一次（12-17 LexZeon 读出在显示本机，画面却是黑的）
    let relinks = || a.v.relinks.load(std::sync::atomic::Ordering::Relaxed);
    until("切到本机后重新协商一次", || relinks() == 1).await;
    // 4. 刚接回的屏头几次读不到（12-17 LexZeon）：等它能读了照样切回本机
    a.h.set_layout(layout(vec![format!("{id}/2")]));
    until("又切走摘掉", || a.v.displays().len() == 1 && now() == Some(0x0F)).await;
    a.v.ddc_mute.store(3, std::sync::atomic::Ordering::Relaxed);
    a.h.set_layout(layout(vec![]));
    until("恢复", || a.v.displays().len() == 2).await;
    until("读到了再切回本机", || now() == Some(0x11)).await;
    until("又重新协商一次", || relinks() == 2).await;
    // 5. 只读：只看不动。标走不摘、不切输入、不重新协商
    a.h.set_pref("monitorControl", serde_json::json!("read"));
    a.h.set_layout(layout(vec![format!("{id}/2")]));
    tokio::time::sleep(Duration::from_millis(3000)).await;
    assert_eq!(a.v.displays().len(), 2, "只读时不摘屏");
    assert_eq!(now(), Some(0x11), "只读时不切输入");
    assert_eq!(a.h.status().monitors.unwrap()["monitorControl"], serde_json::json!("read"));
    // 用户按按键切走再切回：只读，照样不重新协商
    input(0x0F);
    user_back(&a).await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    input(0x11);
    user_back(&a).await;
    tokio::time::sleep(Duration::from_millis(3500)).await;
    assert_eq!(relinks(), 2, "只读时不改分辨率");
    // 改回读写：照标记摘掉、切走
    a.h.set_pref("monitorControl", serde_json::json!("write"));
    until("读写：照标记摘掉", || a.v.displays().len() == 1 && now() == Some(0x0F)).await;
    let saved = saved(a.dir.join("monitor-inputs.json")).unwrap();
    assert!(saved.contains("\"here\":17") && saved.contains("\"away\":15"), "{saved}");
    a.h.shutdown();
    b.h.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn collab_switch_is_shared() {
    // 一台开 / 关协同，所有配对的电脑一起变；离线时错过的改动连上后补上
    let a = node("A", tmpdir("ca"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("cb"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    pair(&a, &b).await;
    until("连上", || a.h.devices().iter().all(|d| d.online) && b.h.devices().iter().all(|d| d.online)).await;
    a.h.set_collab(false);
    until("B 跟着关掉", || !b.h.status().collab).await;
    a.h.set_collab(true);
    until("B 跟着打开", || b.h.status().collab).await;
    b.h.set_collab(false);
    until("A 跟着关掉", || !a.h.status().collab).await;
    until("A 收到通知", || a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::Collab { on: false }))).await;
    a.h.shutdown();
    b.h.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn computers_introduce_each_other_and_share_prefs() {
    // A 和 B 配对、A 和 C 配对：B 和 C 不用再配对就互相认识；改语言、边框，所有电脑一起变；忘掉一台，大家一起忘
    let a = node("A", tmpdir("ia"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("ib"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let c = node("C", tmpdir("ic"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    pair(&a, &b).await;
    a.notes.lock().unwrap().clear();
    pair(&a, &c).await;
    let (bid, cid) = (b.h.status().id, c.h.status().id);
    until("B 认识 C 并连上", || b.h.devices().iter().any(|d| d.id == cid && d.online)).await;
    until("C 认识 B 并连上", || c.h.devices().iter().any(|d| d.id == bid && d.online)).await;
    b.h.set_pref("lang", serde_json::json!("ja"));
    until("C 的语言跟着变", || c.h.prefs().get("lang").and_then(|v| v.as_str()) == Some("ja")).await;
    until("C 收到通知", || c.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::Prefs))).await;
    until("A 的语言跟着变", || a.h.prefs().get("lang").and_then(|v| v.as_str()) == Some("ja")).await;
    a.h.forget(&cid);
    until("B 也忘掉 C", || !b.h.devices().iter().any(|d| d.id == cid)).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(!a.h.devices().iter().any(|d| d.id == cid), "不会被介绍回来");
    for n in [a, b, c] {
        n.h.shutdown();
    }
}

/// 大图切到「操作」后（还没动鼠标），Ctrl+Alt+Esc 被钩子拦下，界面收到 ViewEnded released
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn emergency_stop_armed_in_operate_mode() {
    use ultralinking_core::engine::ViewInput;
    use ultralinking_core::keymap;
    let a = node("A", tmpdir("ea"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("eb"), vec![disp("7", 1600, 1000, 0, 0, 1.0)]).await;
    let bid = b.h.status().id;
    pair(&a, &b).await;
    until("A 连上 B", || online(&a, &bid)).await;
    let hub = a.v.hub().expect("A 的钩子");
    // 没进「操作」：不拦
    hub.on_key(keymap::L_CTRL, true);
    hub.on_key(keymap::L_ALT, true);
    assert!(!hub.on_key(keymap::ESC, true));
    hub.on_key(keymap::ESC, false);
    a.h.view_input(&bid, ViewInput::Arm { on: true });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(hub.on_key(keymap::ESC, true), "进了「操作」应该拦下");
    until("界面收到急停", || a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::ViewEnded { reason, .. } if reason == "released"))).await;
}

/// 局域网里有人一遍遍猜码：错 5 次后暂停弹码，不能无限次地试
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_codes_pause_pairing() {
    let a = node("A", tmpdir("wa"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("wb"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let bid = b.h.status().id;
    introduce(&a, &b);
    until("A 发现 B", || a.h.found().iter().any(|f| f.id == bid)).await;
    for _ in 0..5 {
        a.h.pair(&bid);
        until("A 等输入", || a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::PairWaiting { .. }))).await;
        let real = b.notes.lock().unwrap().iter().find_map(|n| if let Notice::PairCode { code, .. } = n { Some(code.clone()) } else { None }).unwrap();
        a.h.pair_code(&format!("{:06}", (real.parse::<u32>().unwrap() + 1) % 1_000_000));
        for n in [&a, &b] {
            until("错码失败", || n.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::PairDone { ok: false, .. }))).await;
        }
        n_clear(&a);
        n_clear(&b);
    }
    a.h.pair(&bid);
    until("A 失败", || a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::PairDone { ok: false, .. }))).await;
    assert!(!b.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::PairCode { .. })), "第 6 次不该再弹码");
}

/// AI 助手经由 A 看、操作 B：授权分级、截屏、点按、按键（⌘/Ctrl 按实际键）、粘贴文字、读剪贴板提示、急停收回授权
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agent_sees_and_operates_another_computer() {
    use serde_json::json;
    use ultralinking_core::agent::Level;
    use ultralinking_core::engine::{AgentCmd, AgentOp};
    use ultralinking_core::keymap;
    let a = node("A", tmpdir("aa"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node_os("B", tmpdir("ab"), vec![disp("7", 2800, 1750, 0, 0, 1.0)], "macos").await;
    let bid = b.h.status().id;
    pair(&a, &b).await;
    until("A 连上 B", || online(&a, &bid)).await;
    let ask = |c: AgentCmd| {
        let rx = a.h.agent(c);
        async move { tokio::time::timeout(Duration::from_secs(10), rx).await.unwrap().unwrap() }
    };

    // 默认什么都不让
    let r = ask(AgentCmd::Shot { dev: "B".into(), display: None, zoom: None }).await;
    assert_eq!(r["error"], "notAllowed", "{r}");
    // 只看：能截屏（按名字找电脑），不能点
    let r = ask(AgentCmd::Allow { dev: "all".into(), level: Level::View, hours: None, by: "test".into() }).await;
    assert_eq!(r["all"], "view");
    let r = ask(AgentCmd::Shot { dev: "b".into(), display: None, zoom: None }).await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!((r["width"].as_u64(), r["height"].as_u64()), (Some(1400), Some(875)));
    assert!(r["data"].as_str().unwrap().starts_with("/9j/"), "JPEG 的 Base64");
    let r = ask(AgentCmd::Begin { dev: bid.clone(), display: None, what: "click".into(), detail: json!({}), need: Level::Control, at: Some((10.0, 10.0)) }).await;
    assert_eq!(r["error"], "notAllowed");
    // 放大看一块：坐标空间不变
    let r = ask(AgentCmd::Shot { dev: bid.clone(), display: Some("7".into()), zoom: Some([700.0, 437.5, 350.0, 218.75]) }).await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["space"], json!([1400, 875]));
    assert_eq!(r["width"], 480, "只截那一块，不放大");

    // 逐台给「操作」
    ask(AgentCmd::Allow { dev: bid.clone(), level: Level::Control, hours: Some(1.0), by: "test".into() }).await;
    b.v.clear_log();
    let r = ask(AgentCmd::Begin { dev: bid.clone(), display: None, what: "click".into(), detail: json!({}), need: Level::Control, at: Some((700.0, 437.5)) }).await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["os"], "macos");
    let op = |o: AgentOp| AgentCmd::Op { dev: bid.clone(), op: o };
    assert_eq!(ask(op(AgentOp::Point { display: "7".into(), x: 700.0, y: 437.5 })).await["ok"], true);
    ask(op(AgentOp::Button { b: 0, down: true })).await;
    ask(op(AgentOp::Button { b: 0, down: false })).await;
    // ⌘ 就是 ⌘：A 是 Windows，B 是 Mac，对方本来会对调，这里要抵消
    ask(op(AgentOp::Key { hid: keymap::L_GUI, down: true })).await;
    ask(op(AgentOp::Key { hid: 0x04, down: true })).await;
    until("B 收到操作", || b.v.log().iter().any(|e| matches!(e, Injected::Key { hid: 0x04, down: true }))).await;
    let log = b.v.log();
    assert!(log.contains(&Injected::Move { x: 1400, y: 875 }), "截图 (700,437.5) = B 的 (1400,875)：{log:?}");
    assert!(log.contains(&Injected::Button { b: 0, down: true }));
    assert!(log.contains(&Injected::Key { hid: keymap::L_GUI, down: true }), "{log:?}");
    ask(op(AgentOp::Key { hid: 0x04, down: false })).await;
    ask(op(AgentOp::Key { hid: keymap::L_GUI, down: false })).await;

    // 打字 = 真按键：输入法先切英文，逐键按下抬起（大写带 Shift），打完切回；键盘上没有的字拒绝
    assert_eq!(ask(op(AgentOp::Ascii(true))).await["ok"], true);
    assert_eq!(ask(op(AgentOp::Text("Hi".into()))).await["ok"], true);
    assert_eq!(ask(op(AgentOp::Ascii(false))).await["ok"], true);
    until("B 切回输入法", || b.v.log().contains(&Injected::Ascii(false))).await;
    let log = b.v.log();
    let from = log.iter().position(|e| *e == Injected::Ascii(true)).expect("先切英文");
    let typed: Vec<_> = log[from..].iter().filter(|e| matches!(e, Injected::Key { .. } | Injected::Ascii(_))).cloned().collect();
    assert_eq!(
        typed,
        vec![
            Injected::Ascii(true),
            Injected::Key { hid: keymap::L_SHIFT, down: true },
            Injected::Key { hid: 0x0B, down: true },
            Injected::Key { hid: 0x0B, down: false },
            Injected::Key { hid: keymap::L_SHIFT, down: false },
            Injected::Key { hid: 0x0C, down: true },
            Injected::Key { hid: 0x0C, down: false },
            Injected::Ascii(false),
        ]
    );
    assert_eq!(ask(op(AgentOp::Text("你好".into()))).await["error"], "notOnKeyboard");
    // 相对移动和真鼠标一样走 Motion
    let before = b.v.log().len();
    assert_eq!(ask(op(AgentOp::Motion { dx: 30.0, dy: 0.0 })).await["ok"], true);
    until("B 收到相对移动", || b.v.log()[before..].iter().any(|e| matches!(e, Injected::Move { .. }))).await;
    until("B 知道是 AI 在操作", || b.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::AgentHere { by: Some(by) } if by == "A"))).await;
    assert!(a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::AgentDriving { name: Some(nm), local: false, .. } if nm == "B")));
    // 别的电脑不让操作（逐台）
    let aid = a.h.status().id;
    let r = ask(AgentCmd::Begin { dev: aid.clone(), display: None, what: "click".into(), detail: json!({}), need: Level::Control, at: None }).await;
    assert_eq!(r["error"], "notAllowed");

    // B 前的人按急停：B 收回键鼠，A 的「操作」授权降为「只看」
    let hub = b.v.hub().expect("B 的钩子");
    hub.on_key(keymap::L_CTRL, true);
    hub.on_key(keymap::L_ALT, true);
    assert!(hub.on_key(keymap::ESC, true), "AI 在操作时 B 要认急停");
    until("A 收回授权", || a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::AgentStopped))).await;
    until("B 不再被操控", || b.h.status().controlled_by.is_none()).await;
    let r = ask(AgentCmd::Access).await;
    let lb = r["devices"].as_array().unwrap().iter().find(|d| d["id"] == bid.as_str()).unwrap()["level"].clone();
    assert_eq!(lb, "view", "{r}");
    let r = ask(op(AgentOp::Button { b: 0, down: true })).await;
    assert_eq!(r["ok"], false);
    // 日志里有截屏、点按和急停，不记打的字
    let r = ask(AgentCmd::Log { n: 50 }).await;
    let acts: Vec<String> = r["log"].as_array().unwrap().iter().map(|e| e["act"].as_str().unwrap_or("").to_string()).collect();
    assert!(acts.contains(&"screenshot".into()) && acts.contains(&"click".into()) && acts.contains(&"emergencyStop".into()), "{acts:?}");
    // 被拒的也记下来，带原因
    assert!(r["log"].as_array().unwrap().iter().any(|e| e["ok"] == false && e["error"] == "notAllowed"), "{r}");
    // 助手只能请求授权：面板被叫出来，授权不变
    let r = ask(AgentCmd::RequestAccess { dev: Some("B".into()), level: Level::Control, why: "test".into() }).await;
    assert_eq!(r["ok"], true);
    assert!(a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::AgentAccessRequested { name: Some(nm), .. } if nm == "B")));
    // 协同关掉：截屏直接说原因
    a.h.set_collab(false);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(ask(AgentCmd::Shot { dev: bid.clone(), display: None, zoom: None }).await["error"], "collabOff");
    // 授权写在本机，重启后还在
    assert!(saved_there(a.dir.join("agent-access.json")));
}

/// 总览正开着那块屏的小画面时，助手要一张大图：拿到大图，总览的画面随后回到原来的大小；本机自己的屏也能截
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agent_screenshot_while_overview_watches() {
    use ultralinking_core::agent::Level;
    use ultralinking_core::engine::AgentCmd;
    use ultralinking_core::screen::Want;
    let a = node("A", tmpdir("ow"), vec![disp("1", 1920, 1200, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("ob"), vec![disp("7", 1920, 1200, 0, 0, 1.0)]).await;
    let (aid, bid) = (a.h.status().id, b.h.status().id);
    pair(&a, &b).await;
    until("A 连上 B", || online(&a, &bid)).await;
    let frames = Arc::new(Mutex::new(Vec::<(u32, u32)>::new()));
    let (f2, h2) = (frames.clone(), a.h.clone());
    a.h.set_frame_sink(Some(Arc::new(move |f: ultralinking_core::engine::FrameOut| {
        f2.lock().unwrap().push((f.frame.w, f.frame.h));
        h2.frame_ack(f.dev, f.display);
    })));
    a.h.watch(&bid, "7", Want { max_w: 400, max_h: 400, fps: 30, region: None });
    until("总览小画面", || frames.lock().unwrap().len() >= 3).await;
    let ask = |c: AgentCmd| {
        let rx = a.h.agent(c);
        async move { tokio::time::timeout(Duration::from_secs(10), rx).await.unwrap().unwrap() }
    };
    ask(AgentCmd::Allow { dev: "all".into(), level: Level::View, hours: None, by: "test".into() }).await;
    for _ in 0..3 {
        let r = ask(AgentCmd::Shot { dev: bid.clone(), display: None, zoom: None }).await;
        assert_eq!((r["width"].as_u64(), r["height"].as_u64()), (Some(1400), Some(875)), "{}", r["error"]);
    }
    let n = frames.lock().unwrap().len();
    until("总览回到小画面", || frames.lock().unwrap()[n..].iter().any(|d| *d == (400, 250))).await;
    let r = ask(AgentCmd::Shot { dev: aid, display: None, zoom: None }).await;
    assert_eq!(r["width"], 1400, "{r}");
}

/// `ultralinking probe`：每条路的往返时间、抖动、丢包
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn probe_measures_each_path() {
    let a = node("A", tmpdir("pa"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("pb"), vec![disp("2", 1920, 1080, 0, 0, 1.0)]).await;
    pair(&a, &b).await;
    let bid = b.h.status().id;
    until("连上", || online(&a, &bid)).await;
    let v = a.h.probe("B", 1000, false).await.unwrap();
    assert_eq!(v["ok"], true, "{v}");
    let paths = v["paths"].as_array().unwrap();
    let p = paths.iter().find(|p| p["via"] == "lan").unwrap();
    // 局域网上还有一条 UDP 快速通道
    let u = paths.iter().find(|p| p["via"] == "udp").expect("应该有 UDP 快速通道");
    assert!(u["received"].as_u64().unwrap() >= 40, "{v}");
    assert!(p["sent"].as_u64().unwrap() >= 40, "{v}");
    assert_eq!(p["lossPct"], 0.0, "{v}");
    assert!(p["p50"].as_f64().unwrap() < 20.0, "{v}");
    assert_eq!(a.h.probe("nobody", 100, false).await.unwrap()["error"], "notConnected");
    a.h.shutdown();
    b.h.shutdown();
}

/// 鼠标在 A（Windows）上、键盘接在 B（Mac）上：用 A 的鼠标点一下，B 的键盘就打到 A 上；
/// B 自己的鼠标点一下，键盘回到 B。反过来同理。B 的鼠标全程留在 B
#[tokio::test(flavor = "multi_thread")]
async fn keyboard_follows_the_mouse_that_clicked() {
    use ultralinking_core::keymap;
    let a = node("A", tmpdir("kfa"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node_os("B", tmpdir("kfb"), vec![disp("1", 1512, 982, 0, 0, 1.0)], "macos").await;
    let (aid, bid) = (a.h.status().id, b.h.status().id);
    introduce(&a, &b);
    pair(&a, &b).await;
    until("互相连上", || online(&a, &bid) && online(&b, &aid)).await;
    let (ha, hb) = (a.v.hub().expect("A 的钩子"), b.v.hub().expect("B 的钩子"));
    until("两边的边生效", || !ha.zones().is_empty() && !hb.zones().is_empty()).await;

    // B 上按住 Shift 时 A 被点：Shift 的松开还给 B，不会卡住
    hb.on_key(0xE1, true);
    // A 的人用 A 的鼠标点了一下（本机点击照常给本机）
    assert!(!ha.on_button(0, true), "本机点击不能被吞");
    ha.on_button(0, false);
    until("B 的键盘跟到 A", || b.h.status().keyboard.as_deref() == Some(aid.as_str())).await;
    assert!(a.h.status().controlled_by.is_none(), "只交键盘：A 不算被 B 控制");
    assert!(!hb.on_key(0xE1, false), "跟过去之前按着的键，松开还给 B");
    assert!(b.h.status().focus.is_none(), "B 的鼠标还在 B");
    a.v.clear_log();
    // B 的键盘打 Cmd+V：到 Windows 变成 Ctrl+V
    assert!(hb.on_key(0xE3, true), "跟过去后 B 的键要被吞掉、送到 A");
    hb.on_key(0x19, true);
    hb.on_key(0x19, false);
    hb.on_key(0xE3, false);
    until("A 收到 Ctrl+V", || {
        let l = a.v.log();
        l.contains(&Injected::Key { hid: 0xE0, down: true }) && l.contains(&Injected::Key { hid: 0x19, down: true }) && l.contains(&Injected::Key { hid: 0xE0, down: false })
    })
    .await;
    assert!(!a.v.log().iter().any(|e| matches!(e, Injected::Move { .. })), "只交键盘，A 的光标不能被挪");
    // B 的鼠标在 B 上能用：不会被吞
    assert!(!hb.on_motion(100, 100, 3.0, 0.0));

    // B 的人用 B 的鼠标点一下：键盘回 B，A 也不再被 B 控制
    assert!(!hb.on_button(0, true));
    hb.on_button(0, false);
    until("键盘回到 B", || b.h.status().keyboard.is_none()).await;
    assert!(!hb.on_key(0x04, true), "回来后 B 的键给 B 自己");
    hb.on_key(0x04, false);

    // 反过来：键盘在 A、鼠标在 B
    until("A 的键盘跟到 B", || a.h.status().keyboard.as_deref() == Some(bid.as_str())).await;
    b.v.clear_log();
    assert!(ha.on_key(0x05, true));
    ha.on_key(0x05, false);
    until("B 收到 A 的键", || b.v.log().contains(&Injected::Key { hid: 0x05, down: true })).await;

    // 急停：A 上 Ctrl+Alt+Esc，键盘回 A
    ha.on_key(keymap::L_CTRL, true);
    ha.on_key(keymap::L_ALT, true);
    assert!(ha.on_key(keymap::ESC, true));
    until("急停后键盘回 A", || a.h.status().keyboard.is_none()).await;
    ha.on_key(keymap::ESC, false);
    ha.on_key(keymap::L_ALT, false);
    ha.on_key(keymap::L_CTRL, false);
    assert!(!ha.on_key(0x04, true));
}

/// 键鼠交给了 B，但 A 的光标在 A 上被别的鼠标（或别的程序）挪动了：冻结已经失效，
/// A 要自己收回来，A 的状态、B 的「被控制」一起回到正确的样子，键盘也回 A
#[tokio::test(flavor = "multi_thread")]
async fn handoff_heals_when_the_local_cursor_moves() {
    let a = node("A", tmpdir("hla"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("hlb"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let (aid, bid) = (a.h.status().id, b.h.status().id);
    introduce(&a, &b);
    pair(&a, &b).await;
    until("互相连上", || online(&a, &bid) && online(&b, &aid)).await;
    let ha = a.v.hub().expect("A 的钩子");
    a.v.set_cursor(1919, 500);
    until("A 推到 B", || {
        ha.on_motion(1919, 500, 4.0, 0.0);
        ha.grabbed()
    })
    .await;
    until("B 被 A 控制", || b.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    // 交出后停一会儿，光标不动：不能误收回
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(a.h.status().focus.as_deref(), Some(bid.as_str()), "光标没动就不该收回");
    // A 的光标在 A 上动了 300 像素
    a.v.set_cursor(1600, 300);
    until("A 收回键鼠", || a.h.status().focus.is_none() && !ha.grabbed()).await;
    until("B 不再被控制", || b.h.status().controlled_by.is_none()).await;
    assert!(!ha.on_key(0x04, true), "A 的键盘回到 A");
    ha.on_key(0x04, false);
    assert_eq!(a.h.status().edge.unwrap()["last"], "localMouseTookBack");
    // 每次键鼠归属变化都记下了原因：推边交出 → 本机鼠标动了收回；B 那边：被控制 → 放开
    let why = |n: &Node| n.h.status().handoffs.as_array().unwrap().iter().map(|h| format!("{}:{}", h["what"].as_str().unwrap(), h["why"].as_str().unwrap())).collect::<Vec<_>>();
    assert_eq!(why(&a), vec!["mouse:edge", "mouse:localMouseMoved"]);
    assert_eq!(why(&b), vec!["controlledBy:enter", "controlledBy:release"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_monitor_showing_is_detected() {
    // 同一块 ASUS 接在 A（DP）和 B 上。A 读显示器输入源：HDMI1 = 在显示别人，DP1 = 在显示 A
    let named = |id: &str, name: &str, x: i32| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let a = node("A", tmpdir("show-a"), vec![named("1", "Display 1", 0), named("2", "ASUS PA279", 2560)]).await;
    let b = node("B", tmpdir("show-b"), vec![named("5", "ASUS PA279", 0)]).await;
    a.v.links.lock().unwrap().insert("2".into(), ultralinking_core::monitor::Link::Dp);
    a.v.inputs.lock().unwrap().insert("2".into(), 0x11);
    pair(&a, &b).await;
    let (aid, bid) = (a.h.status().id, b.h.status().id);
    let elsewhere = |n: &Node, dev: &str| n.h.devices().into_iter().find(|d| d.id == dev).map(|d| d.elsewhere).unwrap_or_default();
    until("A 知道自己的 ASUS 在显示别人", || elsewhere(&a, &aid) == vec!["2".to_string()]).await;
    until("B 也知道", || elsewhere(&b, &aid) == vec!["2".to_string()]).await;
    assert!(elsewhere(&b, &bid).is_empty());
    // 用户把 ASUS 切回 A：B 那边的同一块显示器就是在显示别人
    a.v.inputs.lock().unwrap().insert("2".into(), 0x0F);
    until("B 的 ASUS 在显示别人", || elsewhere(&b, &bid) == vec!["5".to_string()] && elsewhere(&b, &aid).is_empty()).await;
    until("A 也知道", || elsewhere(&a, &bid) == vec!["5".to_string()]).await;
    // 用户在面板里设成「仅 B」：听用户的，不再按读到的输入源算
    a.h.set_layout(serde_json::json!({"version":3,"devices":[{"id":aid,"x":0,"y":0},{"id":bid,"x":5120,"y":0}],"away":[format!("{aid}/2")],"pinned":{"asuspa279":bid}}));
    until("B 不再被当成显示别人", || elsewhere(&b, &bid).is_empty() && elsewhere(&a, &bid).is_empty()).await;
    a.h.shutdown();
    b.h.shutdown();
}

/// 用户报的：W 的鼠标越边到 M 上、M 的键盘之前跟去了 W。用 W 的鼠标在 M 上点一下，M 的键盘必须打在 M 上；
/// 第三台 L 的键盘也跟到 M。只交键盘时不能把正在 M 上的 W 的鼠标挤走
#[tokio::test(flavor = "multi_thread")]
async fn keyboard_goes_where_the_last_click_was_from_any_mouse() {
    let w = node("W", tmpdir("kcw"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let m = node_os("M", tmpdir("kcm"), vec![disp("1", 1920, 1080, 0, 0, 1.0)], "macos").await;
    let l = node("L", tmpdir("kcl"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let (wid, mid, lid) = (w.h.status().id, m.h.status().id, l.h.status().id);
    pair(&w, &m).await;
    pair(&w, &l).await;
    introduce(&m, &l);
    for (n, ids) in [(&w, [&mid, &lid]), (&m, [&wid, &lid]), (&l, [&wid, &mid])] {
        until("全部连上", || ids.iter().all(|id| online(n, id))).await;
    }
    // W | M | L
    w.h.set_layout(serde_json::json!({"version":2,"devices":[{"id":wid,"x":0,"y":0},{"id":mid,"x":1920,"y":0},{"id":lid,"x":3840,"y":0}],"links":{"disabled":[]}}));
    for n in [&m, &l] {
        until("排列同步", || n.h.layout().is_some_and(|x| x["devices"][2]["x"] == 3840)).await;
    }
    let (hw, hm, hl) = (w.v.hub().unwrap(), m.v.hub().unwrap(), l.v.hub().unwrap());
    // 1. W 的鼠标在 W 上点：M、L 的键盘都跟到 W（L 和 W 不挨着也跟）
    hw.on_button(0, true);
    hw.on_button(0, false);
    until("M 的键盘跟到 W", || m.h.status().keyboard.as_deref() == Some(wid.as_str())).await;
    until("L 的键盘跟到 W", || l.h.status().keyboard.as_deref() == Some(wid.as_str())).await;
    // 2. W 的鼠标越边到 M：指针到了 M，M 的键盘回 M
    until("W 推到 M", || {
        hw.on_motion(1919, 500, 5.0, 0.0);
        hw.grabbed()
    })
    .await;
    until("M 被 W 控制", || m.h.status().controlled_by.as_deref() == Some(wid.as_str())).await;
    until("M 的键盘回 M", || m.h.status().keyboard.is_none()).await;
    // 3. 用 W 的鼠标在 M 的界面上点一下：M 的键盘打在 M；L 的键盘跟到 M
    hw.on_button(0, true);
    hw.on_button(0, false);
    until("L 的键盘跟到 M", || l.h.status().keyboard.as_deref() == Some(mid.as_str())).await;
    assert!(!hm.on_key(0x04, true), "M 的键盘打在 M 上");
    hm.on_key(0x04, false);
    assert!(m.h.status().keyboard.is_none());
    // L 的键打进 M，W 的鼠标还在 M 上（没被挤走）
    m.v.clear_log();
    assert!(hl.on_key(0x05, true));
    hl.on_key(0x05, false);
    until("M 收到 L 的键", || m.v.log().contains(&Injected::Key { hid: 0x05, down: true })).await;
    assert_eq!(m.h.status().controlled_by.as_deref(), Some(wid.as_str()), "W 的鼠标还在 M 上");
    assert_eq!(w.h.status().focus.as_deref(), Some(mid.as_str()));
    // W 自己的键盘跟着 W 的鼠标在 M 上
    hw.on_key(0x06, true);
    hw.on_key(0x06, false);
    until("M 收到 W 的键", || m.v.log().contains(&Injected::Key { hid: 0x06, down: true })).await;
    // 4. L 的鼠标在 L 上点：M 的键盘跟到 L；W 的键盘跟着 W 的鼠标，不动
    hl.on_button(0, true);
    hl.on_button(0, false);
    until("L 的键盘回 L", || l.h.status().keyboard.is_none()).await;
    until("M 的键盘跟到 L", || m.h.status().keyboard.as_deref() == Some(lid.as_str())).await;
    assert_eq!(w.h.status().focus.as_deref(), Some(mid.as_str()));
    assert!(w.h.status().keyboard.is_none());
    assert!(!hl.on_key(0x07, true), "L 的键盘打在 L 上");
}

/// 局域网为主、蓝牙热备用连着：鼠标位移两条路各发一份，收方只用一次（不会走双倍），
/// 关掉 bt-race 后蓝牙上不再有副本；probe 分别测三条路并算出「两条路同时发」的效果
#[tokio::test(flavor = "multi_thread")]
async fn mouse_races_over_bluetooth_standby_without_doubling() {
    let a = node("A", tmpdir("rca"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("rcb"), vec![disp("1", 1920, 1080, 1920, 0, 1.0)]).await;
    let (aid, bid) = (a.h.status().id, b.h.status().id);
    introduce(&a, &b);
    pair(&a, &b).await;
    until("互相连上", || online(&a, &bid) && online(&b, &aid)).await;
    a.h.test_bluetooth_link(&b.h, 2);
    until("蓝牙热备用连上", || a.h.devices().iter().any(|d| d.id == bid && d.backup) && b.h.devices().iter().any(|d| d.id == aid && d.backup)).await;
    let ha = a.v.hub().expect("A 的钩子");
    a.v.set_cursor(1919, 500);
    until("A 推到 B", || {
        ha.on_motion(1919, 500, 4.0, 0.0);
        ha.grabbed()
    })
    .await;
    until("B 收到进入", || b.v.log().iter().any(|e| matches!(e, Injected::Move { .. }))).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let last = |n: &Node| n.v.log().iter().rev().find_map(|e| if let Injected::Move { x, y } = e { Some((*x, *y)) } else { None }).unwrap();
    let alt = |n: &Node| {
        let l = serde_json::to_value(n.h.status()).unwrap()["loop"].clone();
        l["btFirst"].as_u64().unwrap() + l["btLate"].as_u64().unwrap()
    };
    let start = last(&b);
    for _ in 0..150 {
        ha.on_motion(0, 0, 1.0, 1.0);
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    until("B 走了 150", || last(&b) == (start.0 + 150, start.1 + 150)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(last(&b), (start.0 + 150, start.1 + 150), "不能走双倍");
    let before = alt(&b);
    assert!(before > 0, "蓝牙上应该有副本");

    // 关掉：蓝牙上不再发副本
    a.h.set_bt_race(false);
    until("bt-race 关了", || !a.h.status().bt_race).await;
    for _ in 0..50 {
        ha.on_motion(0, 0, 1.0, 0.0);
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    until("B 又走了 50", || last(&b) == (start.0 + 200, start.1 + 150)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(alt(&b), before, "关了以后不该再有副本");

    let v = a.h.probe("B", 1000, false).await.unwrap();
    assert!(v["paths"].as_array().unwrap().iter().any(|p| p["via"] == "bluetooth" && p["received"].as_u64().unwrap() > 5), "{v}");
    assert!(v["race"]["lanPlusBluetooth"]["received"].as_u64().unwrap() > 5, "{v}");
    a.h.shutdown();
    b.h.shutdown();
}

/// 系统里右键一直按着（共用的鼠标/接收器丢了松开）：协同关着也看得出来，只提示一次、不自己松；
/// 人按「松开」才补发松开。替别的电脑按着的键不算卡住；左键长按要更久才算
#[tokio::test(flavor = "multi_thread")]
async fn stuck_button_is_reported_and_released_on_request() {
    ultralinking_core::engine::STUCK_TEST_MS.store(1500, std::sync::atomic::Ordering::Relaxed);
    let a = node("A", tmpdir("stuck-a"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    assert!(!a.h.status().collab);
    let told = |n: &Node| n.notes.lock().unwrap().iter().filter_map(|x| if let Notice::ButtonStuck { buttons } = x { Some(buttons.clone()) } else { None }).collect::<Vec<_>>();
    // 短按不算
    *a.v.sys_buttons.lock().unwrap() = Some(0b010);
    tokio::time::sleep(Duration::from_millis(700)).await;
    *a.v.sys_buttons.lock().unwrap() = Some(0);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(told(&a).is_empty(), "短按不该提示：{:?}", told(&a));
    // 一直按着：提示一次
    *a.v.sys_buttons.lock().unwrap() = Some(0b010);
    until("提示右键卡住", || told(&a) == vec![vec![1u8]]).await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(told(&a), vec![vec![1u8]], "同一次只提示一次");
    assert_eq!(a.h.status().stuck_buttons, vec![1]);
    assert!(!a.v.log().iter().any(|e| matches!(e, Injected::Button { .. })), "不能自己松开");
    // 提示出来后键鼠去了别的电脑又回来：提示不能当成已经松开而消失
    let b = node("B", tmpdir("stuck-b"), vec![disp("1", 1920, 1080, 1920, 0, 1.0)]).await;
    let bid = b.h.status().id;
    introduce(&a, &b);
    pair(&a, &b).await;
    until("连上", || online(&a, &bid)).await;
    a.h.set_collab(true);
    until("A 开了协同", || a.h.status().collab && a.v.hub().is_some()).await;
    let ha = a.v.hub().unwrap();
    a.v.set_cursor(1919, 500);
    until("A 推到 B", || {
        ha.on_motion(1919, 500, 4.0, 0.0);
        ha.grabbed()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    a.h.release();
    until("回到 A", || a.h.status().focus.is_none()).await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(!told(&a).contains(&vec![]), "过一下别的电脑不能让提示消失：{:?}", told(&a));
    assert_eq!(a.h.status().stuck_buttons, vec![1]);
    b.h.shutdown();
    // 人按「松开」
    let r = a.h.release_stuck_buttons().await;
    assert_eq!(r, vec![1]);
    assert!(a.v.log().contains(&Injected::Button { b: 1, down: false }));
    *a.v.sys_buttons.lock().unwrap() = Some(0); // 系统收到松开
    until("提示收起", || told(&a).last() == Some(&vec![])).await;
    assert_eq!(told(&a).iter().filter(|t| t.is_empty()).count(), 1);
    assert!(a.h.status().stuck_buttons.is_empty());
    a.h.shutdown();
}

/// 按着右键时主连接断了、换到蓝牙备用：松开可能丢在断掉的那条上。控制方换线路时补发没按着的键的松开，
/// 被控方不会一直以为右键按着（12-24 两台都点不动就是右键卡着）；也不会多松一次
#[tokio::test(flavor = "multi_thread")]
async fn button_up_lost_on_failover_is_resent() {
    let a = node("A", tmpdir("fo-a"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("fo-b"), vec![disp("1", 1920, 1080, 1920, 0, 1.0)]).await;
    let (aid, bid) = (a.h.status().id, b.h.status().id);
    introduce(&a, &b);
    pair(&a, &b).await;
    until("互相连上", || online(&a, &bid) && online(&b, &aid)).await;
    a.h.test_bluetooth_link(&b.h, 2);
    until("蓝牙热备用连上", || a.h.devices().iter().any(|d| d.id == bid && d.backup) && b.h.devices().iter().any(|d| d.id == aid && d.backup)).await;
    let ha = a.v.hub().expect("A 的钩子");
    a.v.set_cursor(1919, 500);
    until("A 推到 B", || {
        ha.on_motion(1919, 500, 4.0, 0.0);
        ha.grabbed()
    })
    .await;
    until("B 收到进入", || b.v.log().iter().any(|e| matches!(e, Injected::Move { .. }))).await;
    ha.on_button(1, true);
    ha.on_key(0xE0, true);
    until("B 按下右键和 Ctrl", || b.v.log().contains(&Injected::Button { b: 1, down: true }) && b.v.log().contains(&Injected::Key { hid: 0xE0, down: true })).await;
    // B 那头先发现 Wi-Fi 断了；A 这时松开右键和 Ctrl，松开写进已经断掉的那条
    b.h.test_drop_main(&aid);
    ha.on_button(1, false);
    ha.on_key(0xE0, false);
    until("A 也换到蓝牙", || a.h.devices().iter().any(|d| d.id == bid && d.link == Some("bluetooth"))).await;
    let ups = |n: &Node| n.v.log().iter().filter(|e| **e == Injected::Button { b: 1, down: false }).count();
    until("B 松开右键", || ups(&b) == 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(ups(&b), 1, "只松一次：{:?}", b.v.log().iter().filter(|e| matches!(e, Injected::Button { .. })).collect::<Vec<_>>());
    assert!(!b.v.log().contains(&Injected::Button { b: 0, down: false }), "没按着的键不该注入松开");
    let kups = b.v.log().iter().filter(|e| matches!(e, Injected::Key { down: false, .. })).cloned().collect::<Vec<_>>();
    assert_eq!(kups, vec![Injected::Key { hid: 0xE0, down: false }], "Ctrl 松一次，别的修饰键不注入");
    a.h.shutdown();
    b.h.shutdown();
}

/// 一台忙到引擎停了 5 秒（12-26 现场：LexZeon 停了十几秒，别的电脑 3.5 秒就当它断线，鼠标在那条边上过不去）：
/// 网络是好的，两边都不能断开；它缓过来以后光标照常过边、照常动
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_busy_computer_is_not_a_lost_one() {
    let a = node("A", tmpdir("busy-a"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("busy-b"), vec![disp("1", 1920, 1080, 1920, 0, 1.0)]).await;
    let (aid, bid) = (a.h.status().id, b.h.status().id);
    introduce(&a, &b);
    pair(&a, &b).await;
    until("互相连上", || online(&a, &bid) && online(&b, &aid)).await;
    // 先是被控方忙，再是控制方忙
    for busy in [&b, &a] {
        busy.h.test_stall(Duration::from_secs(5));
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(6500) {
            assert!(online(&a, &bid), "{:?} 后 A 把 B 当成断线了", t.elapsed());
            assert!(online(&b, &aid), "{:?} 后 B 把 A 当成断线了", t.elapsed());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    let ha = a.v.hub().expect("A 的钩子");
    a.v.set_cursor(1919, 500);
    until("A 推到 B", || {
        ha.on_motion(1919, 500, 4.0, 0.0);
        ha.grabbed()
    })
    .await;
    until("B 收到进入", || b.v.log().iter().any(|e| matches!(e, Injected::Move { .. }))).await;
    a.h.shutdown();
    b.h.shutdown();
}

/// 交过去的那台一直没反应：先提示，3 秒后键鼠还给本机、连接不断；它缓过来后再推照常过去，旧的操作不补放
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_feedback_gives_the_pointer_back() {
    let a = node("A", tmpdir("fb-a"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("fb-b"), vec![disp("1", 1920, 1080, 1920, 0, 1.0)]).await;
    let (aid, bid) = (a.h.status().id, b.h.status().id);
    introduce(&a, &b);
    pair(&a, &b).await;
    until("互相连上", || online(&a, &bid) && online(&b, &aid)).await;
    let ha = a.v.hub().expect("A 的钩子");
    a.v.set_cursor(1919, 500);
    let push = || {
        ha.on_motion(1919, 500, 4.0, 0.0);
        ha.grabbed()
    };
    until("A 推到 B", push).await;
    until("B 收到进入", || b.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    let slow = |back: bool| a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::PeerSlow { dev: Some(_), back: x, .. } if *x == back));
    // 手不动，一直没有新的移动：不算没反应
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(!slow(false) && ha.grabbed(), "没在动就不该说它没跟上");
    b.v.clear_log();
    b.h.test_stall(Duration::from_secs(6));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let t = Instant::now();
    ha.on_motion(0, 0, 40.0, 0.0);
    until("先提示", || slow(false)).await;
    assert!(ha.grabbed() && t.elapsed() < Duration::from_secs(2));
    until("再还给本机", || !ha.grabbed()).await;
    assert!(t.elapsed() > Duration::from_millis(2900) && t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
    until("说已经还了", || slow(true)).await;
    assert_eq!(a.h.status().focus, None);
    assert_eq!(a.v.cursor(), (1919, 500), "回到出去的地方");
    assert!(online(&a, &bid) && online(&b, &aid), "连接不断");
    // 它缓过来：先放开控制，再推照常过去，提示也收掉
    until("B 不再被控", || b.h.status().controlled_by.is_none()).await;
    until("再推过去", push).await;
    until("B 又被 A 控制", || b.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert!(ha.grabbed(), "缓过来了就不该再还回来");
    until("提示收掉", || matches!(a.notes.lock().unwrap().iter().rfind(|n| matches!(n, Notice::PeerSlow { .. })), Some(Notice::PeerSlow { dev: None, .. }))).await;
    a.h.shutdown();
    b.h.shutdown();
}

/// 显示器一变（插拔、改分辨率）：系统通知一到马上更新，另一台电脑也马上知道，不等轮询
#[tokio::test(flavor = "multi_thread")]
async fn display_change_shows_up_at_once() {
    let a = node("A", tmpdir("dchg-a"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("dchg-b"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    pair(&a, &b).await;
    let aid = a.h.status().id;
    assert_eq!(a.h.status().monitors.unwrap()["watch"], "events");
    let screens = |n: &Node| n.h.devices().into_iter().find(|d| d.id == aid).map(|d| d.displays.len()).unwrap_or(0);
    until("B 看到 A 的一块屏", || screens(&b) == 1).await;
    // 插上第二块屏，系统发通知
    let t = Instant::now();
    a.v.set_displays(vec![disp("1", 1920, 1080, 0, 0, 1.0), disp("2", 1920, 1080, 1920, 0, 1.0)]);
    until("A 自己马上更新", || screens(&a) == 2).await;
    until("B 也马上知道", || screens(&b) == 2).await;
    assert!(t.elapsed() < Duration::from_millis(600), "通知到了却慢了：{:?}", t.elapsed());
    let m = a.h.status().monitors.unwrap();
    assert_eq!(m["events"], 1);
    assert_eq!(m["lastChange"]["by"], "event");
    // 系统分几步改完（先出现、过一会儿才挪到位置）：不再发通知也要被复查到
    a.v.set_displays_quietly(vec![disp("1", 1920, 1080, 0, 0, 1.0), disp("2", 1920, 1080, 0, 1080, 1.0)]);
    until("复查看到新位置", || a.h.devices().into_iter().find(|d| d.id == aid).is_some_and(|d| d.displays.iter().any(|s| s.id == "2" && s.y == 1080))).await;
    a.h.shutdown();
    b.h.shutdown();
}

/// 共享屏切了输入：一秒左右就反映出来，但平时不勤问显示器（DDC 一问很多显示器就把自己的菜单关掉，用户没法用显示器按钮）。
/// 真机 12-15：ASUS 接 Mac（HDMI，读不到显示器）和 LexZeon（HDMI）。LexZeon 的旧版本在拿不准时把 0x11（其实是 Mac 那一路）
/// 记成了「本机这一路」。ASUS 显示 Mac 时 LexZeon 读到 0x11：两台都走 HDMI，没证据记下的编码不作数，不能判成在显示自己；
/// 用户按按钮教过（有证据）的编码照用
#[tokio::test(flavor = "multi_thread")]
async fn unproven_learned_code_does_not_claim_shared_monitor() {
    use ultralinking_core::monitor::Link;
    let named = |id: &str, name: &str, x: i32| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let dir = tmpdir("unproven-l");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("monitor-inputs.json"), r#"{"DISPLAY2":{"here":17,"away":null}}"#).unwrap();
    let l = node("L", dir, vec![named("DISPLAY1", "Display 1", 0), named("DISPLAY2", "ASUS PA279", 2560)]).await;
    let m = node_os("M", tmpdir("unproven-m"), vec![named("5", "ASUS PA279", 0)], "macos").await;
    l.v.links.lock().unwrap().insert("DISPLAY2".into(), Link::Hdmi);
    m.v.links.lock().unwrap().insert("5".into(), Link::Hdmi);
    l.v.inputs.lock().unwrap().insert("DISPLAY2".into(), 0x11);
    pair(&l, &m).await;
    l.h.set_collab(true);
    let lid = l.h.status().id;
    let reading = |n: &Node| n.h.status().monitors.unwrap()["reading"]["DISPLAY2"].clone();
    until("L 读到 0x11", || reading(&l)["code"] == "0x11").await;
    // 等 M 的接口类型传过来、L 重读一遍（人回到键鼠前看一眼）
    tokio::time::sleep(Duration::from_millis(800)).await;
    user_back(&l).await;
    tokio::time::sleep(Duration::from_millis(4000)).await;
    assert!(reading(&l)["showingHere"].is_null(), "没证据记下的编码不能确证：{}", reading(&l));
    let owner = l.h.status().monitors.unwrap()["shared"]["monitors"][0]["owner"].as_str().unwrap_or("").to_string();
    assert!(!owner.contains(&lid), "不能判成在显示 L：{owner}");
    // M 那边也不能把 L 当成正在显示它的那台
    assert!(m.h.devices().into_iter().find(|d| d.id == lid).is_some_and(|d| d.owners.get("DISPLAY2").is_none_or(|o| o != &lid)));
    l.h.shutdown();
    m.h.shutdown();
}

/// 切输入时总有一台电脑看到屏变了（信号来了 / 断了）：那台的屏单变化让所有电脑马上读
#[tokio::test(flavor = "multi_thread")]
async fn shared_monitor_switch_is_quick() {
    let named = |id: &str, name: &str, x: i32| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let a = node("A", tmpdir("swq-a"), vec![named("1", "Display 1", 0), named("2", "ASUS PA279", 2560)]).await;
    let b = node("B", tmpdir("swq-b"), vec![named("1", "Display 1", 0), named("5", "ASUS PA279", 2560)]).await;
    a.v.links.lock().unwrap().insert("2".into(), ultralinking_core::monitor::Link::Dp);
    a.v.inputs.lock().unwrap().insert("2".into(), 0x0F);
    pair(&a, &b).await;
    a.h.set_collab(true);
    let (aid, bid) = (a.h.status().id, b.h.status().id);
    let elsewhere = |n: &Node, dev: &str| n.h.devices().into_iter().find(|d| d.id == dev).map(|d| d.elsewhere).unwrap_or_default();
    until("B 的 ASUS 在显示别人", || elsewhere(&b, &bid) == vec!["5".to_string()]).await;
    // 平时（几秒没动静）：不定时读，不打断显示器菜单
    let calm = |n: &Node| n.h.status().monitors.unwrap()["ddcEveryMs"].as_u64();
    until("A 平时不读", || calm(&a).is_none()).await;
    // A 读出在显示自己是一次操作：把「仅 A」写进排列（之后才算平时）
    until("A 认出操作写进排列", || a.h.layout().is_some_and(|v| v["pinned"]["asuspa279"] == serde_json::json!(aid))).await;
    tokio::time::sleep(Duration::from_millis(4500)).await;
    let reads = |n: &Node| n.v.ddc_reads();
    let r0 = reads(&a);
    tokio::time::sleep(Duration::from_millis(3000)).await;
    assert!(reads(&a) - r0 <= 1, "平时三秒里不该反复读显示器：{} 次", reads(&a) - r0);
    // 用户把 ASUS 切到 B：B 那边信号来了、系统重排屏幕（这里让 B 的屏挪一下位置）
    a.v.inputs.lock().unwrap().insert("2".into(), 0x11);
    let t = Instant::now();
    b.v.set_displays(vec![named("1", "Display 1", 0), named("5", "ASUS PA279", -2560)]);
    until("B 马上知道 ASUS 切给了自己", || elsewhere(&b, &aid) == vec!["2".to_string()] && elsewhere(&b, &bid).is_empty()).await;
    assert!(t.elapsed() < Duration::from_millis(1500), "切输入反映得太慢：{:?}", t.elapsed());
    // 显示器切走是一次操作（两台共用：切到的就是 B）：A 那份摘掉，B 把「仅 B」写进排列
    until("A 摘掉自己那份", || a.v.displays().len() == 1).await;
    until("排列改成仅 B", || a.h.layout().is_some_and(|v| v["pinned"]["asuspa279"] == serde_json::json!(bid))).await;
    a.h.shutdown();
    b.h.shutdown();
}

/// 热键直达、锁住光标、找光标、在边上停一下 / 连推两下才过（A | B | C 一字排开）
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hotkeys_lock_find_and_edge_guard() {
    let a = node("A", tmpdir("ha"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("hb"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let c = node("C", tmpdir("hc"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let (aid, bid, cid) = (a.h.status().id, b.h.status().id, c.h.status().id);
    pair(&a, &b).await;
    pair(&a, &c).await;
    introduce(&b, &c);
    for (n, ids) in [(&a, [&bid, &cid]), (&b, [&aid, &cid]), (&c, [&aid, &bid])] {
        until("全部连上", || ids.iter().all(|id| online(n, id))).await;
    }
    a.h.set_layout(serde_json::json!({"version":2,"devices":[{"id":aid,"x":0,"y":0},{"id":bid,"x":1920,"y":0},{"id":cid,"x":3840,"y":0}],"links":{"disabled":[]}}));
    for n in [&b, &c] {
        until("排列同步", || n.h.layout().is_some_and(|l| l["devices"][2]["x"] == 3840)).await;
    }
    // 编号按排列从左到右，每台算出来一样
    for n in [&a, &b, &c] {
        until("编号", || { n.h.hotkeys() == vec![(1, aid.clone()), (2, bid.clone()), (3, cid.clone())] }).await;
    }
    let hub = a.v.hub().unwrap();
    let press = |keys: &[u16]| {
        for k in keys {
            hub.on_key(*k, true);
        }
        let mut eaten = false;
        for k in keys.iter().rev() {
            eaten |= hub.on_key(*k, false);
        }
        eaten
    };
    let rings = |n: &Node| n.notes.lock().unwrap().iter().filter(|x| matches!(x, Notice::Ring { .. })).count();

    // —— Ctrl+Alt+3：直接到不挨着的 C，C 上亮一圈 ——
    hub.on_key(0xE0, true);
    hub.on_key(0xE2, true);
    assert!(hub.on_key(0x20, true), "热键要吞掉");
    assert!(hub.on_key(0x20, false));
    hub.on_key(0xE2, false);
    hub.on_key(0xE0, false);
    until("热键到 C", || c.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    until("C 亮一圈", || rings(&c) >= 1).await;
    // —— Ctrl+Alt+1：回到 A ——
    press(&[0xE0, 0xE2, 0x1E]);
    until("回到 A", || !hub.grabbed() && c.h.status().controlled_by.is_none()).await;
    // —— Ctrl+Alt+2 到 B；连按两下 Ctrl：B 上亮一圈 ——
    press(&[0xE0, 0xE2, 0x1F]);
    until("到 B", || b.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    n_clear(&a);
    n_clear(&b);
    press(&[0xE0]);
    press(&[0xE0]);
    until("找光标在 B 亮", || rings(&b) >= 1).await;
    assert_eq!(rings(&a), 0, "光标不在 A，A 不亮");

    // —— Ctrl+Alt+L 锁住：B 推右边不去 C ——
    press(&[0xE0, 0xE2, 0x0F]);
    until("A 锁住", || a.h.status().locked).await;
    until("B 收到锁", || b.notes.lock().unwrap().iter().any(|x| matches!(x, Notice::Ring { kind, .. } if kind == "lock"))).await;
    hub.on_motion(0, 0, 5000.0, 0.0);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(a.h.status().focus.as_deref(), Some(bid.as_str()), "锁着不过边");
    assert!(c.h.status().controlled_by.is_none());
    // 放开后照常过
    press(&[0xE0, 0xE2, 0x0F]);
    until("放开", || !a.h.status().locked).await;
    hub.on_motion(0, 0, -20.0, 0.0);
    hub.on_motion(0, 0, 5000.0, 0.0);
    until("交给 C", || c.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    press(&[0xE0, 0xE2, 0x1E]);
    until("回到 A", || !hub.grabbed()).await;

    // —— 停一下才过：本机光标 ——
    a.h.set_pref("edgeMode", serde_json::json!("dwell"));
    a.h.set_pref("edgeDelay", serde_json::json!(300));
    until("设置同步到 B", || b.h.prefs()["edgeDelay"] == 300).await;
    a.v.set_cursor(1919, 500);
    let t = Instant::now();
    assert!(!hub.on_motion(1919, 500, 5.0, 0.0), "第一下不过");
    assert!(!hub.grabbed());
    until("停够了自己过去", || hub.grabbed()).await;
    assert!(t.elapsed() >= Duration::from_millis(290), "{:?}", t.elapsed());
    until("B 被控", || b.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    // B 上推右边：也要停一下
    hub.on_motion(0, 0, 5000.0, 0.0);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(c.h.status().controlled_by.is_none(), "还没停够");
    until("B 停够了交给 C", || c.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    press(&[0xE0, 0xE2, 0x1E]);
    until("回到 A", || !hub.grabbed()).await;

    // —— 连推两下才过；四角不切 ——
    a.h.set_pref("edgeMode", serde_json::json!("double"));
    until("设置同步到 B", || b.h.prefs()["edgeMode"] == "double").await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!hub.on_motion(1919, 3, 5.0, 0.0), "角上不过");
    assert!(!hub.on_motion(1919, 500, 5.0, 0.0), "第一下");
    assert!(!hub.on_motion(1919, 500, 5.0, 0.0), "一直顶着不算第二下");
    assert!(!hub.on_motion(1900, 500, -19.0, 0.0));
    assert!(hub.on_motion(1919, 500, 19.0, 0.0), "第二下过去");
    until("B 被控", || b.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
}

/// 线接着却没启用的显示器（Windows「仅电脑屏幕」）：认得出来，告诉用户它在哪台上用着，一键启用后立刻出现在排列里
#[tokio::test(flavor = "multi_thread")]
async fn idle_monitor_is_seen_and_can_be_enabled() {
    let named = |id: &str, name: &str, x: i32| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let a = node("A", tmpdir("idle-a"), vec![named("DISPLAY1", "Display 1", 0)]).await;
    let b = node("B", tmpdir("idle-b"), vec![named("5", "ASUS PA279", 0)]).await;
    pair(&a, &b).await;
    // 显示器接着但没启用；系统发了通知（插上线时 Windows 会发）
    a.v.idle.lock().unwrap().push(named("DISPLAY5", "ASUS PA279", 2560));
    a.v.fire_displays_changed();
    let idle = |n: &Node| n.h.devices().into_iter().find(|d| d.local).map(|d| d.idle).unwrap_or_default();
    until("A 认出接着但没启用的 ASUS，知道它在 B 上用着", || idle(&a).first().is_some_and(|m| m.name == "ASUS PA279" && m.used_on.as_deref() == Some("B"))).await;
    assert_eq!(a.h.status().monitors.unwrap()["idle"][0]["name"], "ASUS PA279");
    a.h.enable_idle_monitors();
    let aid = a.h.status().id;
    until("启用后马上出现在 A 的屏里", || a.h.devices()[0].displays.iter().any(|d| d.id == "DISPLAY5")).await;
    until("B 也看到", || b.h.devices().into_iter().find(|d| d.id == aid).is_some_and(|d| d.displays.len() == 2)).await;
    until("不再算没启用", || idle(&a).is_empty()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keep_awake_and_lock_together() {
    // 在 A 上用着：B 保持唤醒；A 不用了 / 关协同：B 放开。一起锁屏：A 人锁的，B 跟着锁；闲置锁的不连带；默认关
    use std::sync::atomic::Ordering::Relaxed;
    let a = node("A", tmpdir("pa"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("pb"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    pair(&a, &b).await;
    a.h.set_collab(true);
    until("连上、协同开着", || a.h.devices().iter().all(|d| d.online) && b.h.devices().iter().all(|d| d.online) && b.h.status().collab).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(!b.v.awake.load(Relaxed) && !a.v.awake.load(Relaxed), "两台都没人用：谁也不拿");

    a.v.idle_time.store(2_000, Relaxed);
    until("A 有人在用 → B 保持唤醒", || b.v.awake.load(Relaxed)).await;
    assert!(!a.v.awake.load(Relaxed), "B 没人用，A 不拿");
    let s = b.h.status();
    assert_eq!(s.power["keepAwake"], true);
    assert_eq!(s.power["usedOn"][0], "A");

    // 关掉协同：放开
    b.h.set_collab(false);
    until("关协同 → B 放开", || !b.v.awake.load(Relaxed)).await;
    b.h.set_collab(true);
    until("再开 → B 又拿着", || b.v.awake.load(Relaxed)).await;
    // 偏好关掉保持唤醒
    a.h.set_pref("keepAwake", serde_json::json!(false));
    until("keepAwake 关 → B 放开", || !b.v.awake.load(Relaxed)).await;
    a.h.set_pref("keepAwake", serde_json::json!(true));
    until("keepAwake 开 → B 拿着", || b.v.awake.load(Relaxed)).await;
    // B 锁着屏：不拿
    b.v.locked.store(true, Relaxed);
    until("B 锁屏 → 放开", || !b.v.awake.load(Relaxed)).await;
    b.v.locked.store(false, Relaxed);
    until("B 解锁 → 拿着", || b.v.awake.load(Relaxed)).await;

    // 一起锁屏默认关：A 锁了，B 不动
    a.v.lock_screen();
    tokio::time::sleep(Duration::from_millis(2000)).await;
    assert!(!b.v.locked.load(Relaxed), "默认不一起锁");
    a.v.locked.store(false, Relaxed);
    tokio::time::sleep(Duration::from_millis(1200)).await;

    // 打开：A 上的人锁屏，B 跟着锁
    b.h.set_pref("lockTogether", serde_json::json!(true));
    until("A 收到偏好", || a.h.prefs().get("lockTogether") == Some(&serde_json::json!(true))).await;
    a.v.lock_screen();
    until("B 跟着锁", || b.v.locked.load(Relaxed)).await;
    // B 是被带着锁的：不会再把 A 锁一遍（A 解锁后保持解锁）
    a.v.locked.store(false, Relaxed);
    b.v.locked.store(false, Relaxed);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(!a.v.locked.load(Relaxed));

    // 闲置锁的不连带：A 很久没人用，自己锁了
    a.v.idle_time.store(30 * 60 * 1000, Relaxed);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    a.v.lock_screen();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(!b.v.locked.load(Relaxed), "闲置锁屏不连带别的电脑");

    a.h.shutdown();
    b.h.shutdown();
}

/// 显示器关了（关机按钮、待机、没信号），系统还当它接着：像拔掉一样，光标跳过它接到下一台；开回来自动恢复。
/// 能读电源状态（VCP 0xD6）的马上知道；读不到的，回过话的显示器很久不回也算关了
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn monitor_turned_off_is_skipped() {
    let a = node("A", tmpdir("dka"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("dkb"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let c = node("C", tmpdir("dkc"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    b.v.inputs.lock().unwrap().insert("1".into(), 0x0F);
    b.v.powers.lock().unwrap().insert("1".into(), 1);
    let (aid, bid, cid) = (a.h.status().id, b.h.status().id, c.h.status().id);
    pair(&a, &b).await;
    pair(&a, &c).await;
    introduce(&b, &c);
    for (n, ids) in [(&a, [&bid, &cid]), (&b, [&aid, &cid]), (&c, [&aid, &bid])] {
        until("全部连上", || ids.iter().all(|id| online(n, id))).await;
    }
    a.h.set_collab(true);
    a.h.set_layout(serde_json::json!({"version":2,"devices":[{"id":aid,"x":0,"y":0},{"id":bid,"x":1920,"y":0},{"id":cid,"x":3840,"y":0}],"links":{"disabled":[]}}));
    for n in [&b, &c] {
        until("排列同步、协同开", || n.h.layout().is_some_and(|l| l["devices"][2]["x"] == 3840) && n.h.status().collab).await;
    }
    let right_of_a = |n: &Node| n.h.edges().iter().find(|e| e["side"] == "right").map(|e| (e["to_dev"].as_str().unwrap_or("").to_string(), e["via"].as_array().map(|v| v.len()).unwrap_or(0)));
    until("A 右边是 B", || right_of_a(&a) == Some((bid.clone(), 0))).await;

    // —— B 的显示器按了关机（读得出电源状态：软关）。人按完按钮回到 A 的键鼠前，各台看一眼 ——
    b.v.powers.lock().unwrap().insert("1".into(), 4);
    user_back(&a).await;
    until("A 跳过关着的 B 接 C", || right_of_a(&a) == Some((cid.clone(), 1))).await;
    until("C 左边跳过 B 接 A", || c.h.edges().iter().find(|e| e["side"] == "left").and_then(|e| e["to_dev"].as_str().map(String::from)) == Some(aid.clone())).await;

    // —— 开回来：恢复 ——
    b.v.powers.lock().unwrap().insert("1".into(), 1);
    user_back(&a).await;
    until("A 右边又是 B", || right_of_a(&a) == Some((bid.clone(), 0))).await;

    // —— 读不出电源状态的显示器：回过话的显示器一直不回，十几秒后当关了 ——
    b.v.powers.lock().unwrap().clear();
    b.v.inputs.lock().unwrap().clear();
    user_back(&a).await;
    let t = Instant::now();
    while right_of_a(&a) != Some((cid.clone(), 1)) {
        assert!(t.elapsed() < Duration::from_secs(30), "一直不回话的显示器该当关了：{:?}", right_of_a(&a));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(t.elapsed() >= Duration::from_secs(10), "偶尔不回一次不能当关了：{:?}", t.elapsed());
    // 显示器又回话了（人开了它、回到键鼠前）：恢复
    b.v.inputs.lock().unwrap().insert("1".into(), 0x0F);
    user_back(&a).await;
    until("A 右边又是 B", || right_of_a(&a) == Some((bid.clone(), 0))).await;
    for n in [a, b, c] {
        n.h.shutdown();
    }
}

/// 共享显示器：一台读出它电源关了 = 整块显示器关了，别的电脑上的那份也跳过；
/// 只是那一路不回话（可能切到了别的输入）只算它自己那份，不能连带把正在显示别人的那份也跳过
#[tokio::test(flavor = "multi_thread")]
async fn shared_monitor_off_vs_one_side_silent() {
    use ultralinking_core::monitor::Link;
    let named = |id: &str, name: &str, x: i32| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let w = node("W", tmpdir("offs-w"), vec![named("DISPLAY1", "Display 1", 0), named("DISPLAY6", "AW2726DL", 1920)]).await;
    let m = node_os("M", tmpdir("offs-m"), vec![named("4", "AW2726DL", 0)], "macos").await;
    m.v.links.lock().unwrap().insert("4".into(), Link::Dp);
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F0F);
    m.v.powers.lock().unwrap().insert("4".into(), 1);
    pair(&w, &m).await;
    w.h.set_collab(true);
    let (wid, mid) = (w.h.status().id, m.h.status().id);
    let dark = |n: &Node, dev: &str| n.h.devices().into_iter().find(|d| d.id == dev).map(|d| d.dark).unwrap_or_default();
    // 先让 M 稳稳读几次
    for _ in 0..3 {
        user_back(&m).await;
    }
    // 关机：M 读出电源软关 → 两边那份都暗
    m.v.powers.lock().unwrap().insert("4".into(), 4);
    user_back(&m).await;
    until("M 那份暗", || dark(&w, &mid) == vec!["4".to_string()]).await;
    until("W 那份也算暗", || dark(&w, &wid) == vec!["DISPLAY6".to_string()]).await;
    // 开机
    m.v.powers.lock().unwrap().insert("4".into(), 1);
    user_back(&m).await;
    until("恢复", || dark(&w, &mid).is_empty() && dark(&w, &wid).is_empty()).await;
    // M 那一路一直不回话（读不出电源状态）：只算 M 那份
    m.v.powers.lock().unwrap().clear();
    m.v.inputs.lock().unwrap().clear();
    user_back(&m).await;
    let t = Instant::now();
    while dark(&w, &mid).is_empty() {
        assert!(t.elapsed() < Duration::from_secs(30), "M 那份该算暗");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(dark(&w, &wid).is_empty(), "只是 M 那一路不回话，W 那份不能跟着暗");
    w.h.shutdown();
    m.h.shutdown();
}

/// 真机 12-17：True_Dragon 的笔记本屏和 ASUS 在 Windows 里挨着，排列里中间隔着 Mac。
/// 光标从笔记本屏往右不能直接走进 ASUS（跳过 Mac），要交给 Mac；在 Mac 上再往右才到 True_Dragon 的 ASUS
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn own_screens_split_by_another_computer_are_kept_apart() {
    let named = |id: &str, name: &str, w: u32, x: i32| Display { id: id.into(), name: name.into(), width: w, height: 1080, x, y: 0, physical_mm: [0, 0], scale: 1.0 };
    let t = node("T", tmpdir("apart-t"), vec![named("DISPLAY1", "Display 1", 1920, 0), named("DISPLAY5", "Display 5", 1920, 1920)]).await;
    let m = node_os("M", tmpdir("apart-m"), vec![named("4", "Display 4", 1920, 0)], "macos").await;
    pair(&t, &m).await;
    t.h.set_collab(true);
    let (tid, mid) = (t.h.status().id, m.h.status().id);
    t.h.set_layout(serde_json::json!({"version":2,"devices":[{"id":tid,"x":0,"y":0},{"id":mid,"x":1920,"y":0}],"links":{"disabled":[]},
        "displays":[{"id":format!("{tid}/DISPLAY1"),"x":0,"y":0},{"id":format!("{tid}/DISPLAY5"),"x":3840,"y":0},{"id":format!("{mid}/4"),"x":1920,"y":0}]}));
    until("M 收到排列、协同开", || m.h.status().collab && m.h.layout().is_some()).await;
    until("T 右边接 M", || t.h.edges().iter().any(|e| e["display"] == "DISPLAY1" && e["side"] == "right" && e["to_dev"] == mid.as_str())).await;
    let hub = t.v.hub().unwrap();
    // 屏角防误切挡着（不交出）时，系统照样把光标挪进了旁边的 ASUS：要挡回边上，不能跳过 M
    t.v.set_cursor(1925, 3);
    assert!(hub.on_motion(1925, 3, 6.0, 0.0), "屏角不交出时也不能直接走进隔着 M 的那块屏");
    assert!(t.v.cursor().0 < 1920, "光标该挡回笔记本屏边上：{:?}", t.v.cursor());
    assert!(m.h.status().controlled_by.is_none(), "屏角不交出");
    // 系统把光标从 1919 挪到了 1925（已经进了 ASUS）：挡回边上、交给 M
    t.v.set_cursor(1925, 500);
    assert!(hub.on_motion(1925, 500, 6.0, 0.0), "不能直接走进隔着 M 的那块屏");
    until("交给了 M", || m.h.status().controlled_by.as_deref() == Some(tid.as_str())).await;
    t.h.shutdown();
    m.h.shutdown();
}

/// 像拔掉一块显示器：A | B | C 一字排开，B 锁屏、要睡、断线时 A 和 C 临时接上，B 回来后恢复原样；
/// 光标正在 B 上时 B 锁了，键鼠回到 A
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn locked_or_gone_computer_is_skipped() {
    use std::sync::atomic::Ordering::Relaxed;
    let a = node("A", tmpdir("ska"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("skb"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let c = node("C", tmpdir("skc"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let (aid, bid, cid) = (a.h.status().id, b.h.status().id, c.h.status().id);
    pair(&a, &b).await;
    pair(&a, &c).await;
    introduce(&b, &c);
    for (n, ids) in [(&a, [&bid, &cid]), (&b, [&aid, &cid]), (&c, [&aid, &bid])] {
        until("全部连上", || ids.iter().all(|id| online(n, id))).await;
    }
    a.h.set_collab(true);
    a.h.set_layout(serde_json::json!({"version":2,"devices":[{"id":aid,"x":0,"y":0},{"id":bid,"x":1920,"y":0},{"id":cid,"x":3840,"y":0}],"links":{"disabled":[]}}));
    for n in [&b, &c] {
        until("排列同步、协同开", || n.h.layout().is_some_and(|l| l["devices"][2]["x"] == 3840) && n.h.status().collab).await;
    }
    let right_of_a = |n: &Node| n.h.edges().iter().find(|e| e["side"] == "right").map(|e| (e["to_dev"].as_str().unwrap_or("").to_string(), e["via"].as_array().map(|v| v.len()).unwrap_or(0)));
    let left_of_c = |n: &Node| n.h.edges().iter().find(|e| e["side"] == "left").map(|e| e["to_dev"].as_str().unwrap_or("").to_string());
    until("A 右边是 B", || right_of_a(&a) == Some((bid.clone(), 0))).await;

    // —— B 锁屏：A 右边直接接 C，C 左边直接接 A ——
    b.v.locked.store(true, Relaxed);
    until("A 跳过 B 接 C", || right_of_a(&a) == Some((cid.clone(), 1))).await;
    until("C 跳过 B 接 A", || left_of_c(&c) == Some(aid.clone())).await;
    assert_eq!(a.h.devices().iter().find(|d| d.id == bid).unwrap().absent, Some("locked"));
    assert_eq!(a.h.status().skip["skipped"][0]["why"], "locked");
    let hub = a.v.hub().unwrap();
    a.v.set_cursor(1919, 500);
    assert!(hub.on_motion(1919, 500, 5.0, 0.0), "推右边过去");
    until("光标直接到了 C", || c.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    assert!(b.h.status().controlled_by.is_none(), "锁着的 B 没被进入");
    // 在 C 上往左推：回到 A（跳过 B）
    until("从 C 往左直接回 A", || {
        if hub.grabbed() {
            hub.on_motion(0, 0, -5000.0, 0.0);
        }
        !hub.grabbed() && c.h.status().controlled_by.is_none()
    })
    .await;
    assert!(b.h.status().controlled_by.is_none());

    // —— B 解锁：恢复原样 ——
    b.v.locked.store(false, Relaxed);
    until("A 右边又是 B", || right_of_a(&a) == Some((bid.clone(), 0))).await;
    until("C 左边又是 B", || left_of_c(&c) == Some(bid.clone())).await;

    // —— 光标在 B 上时 B 锁了：回到 A ——
    a.v.set_cursor(1919, 500);
    assert!(hub.on_motion(1919, 500, 5.0, 0.0));
    until("到 B", || b.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    b.v.locked.store(true, Relaxed);
    until("B 锁了，键鼠回 A", || !hub.grabbed() && a.h.status().focus.is_none()).await;
    until("B 不再被控", || b.h.status().controlled_by.is_none()).await;
    b.v.locked.store(false, Relaxed);
    until("B 解锁", || right_of_a(&a) == Some((bid.clone(), 0))).await;

    // —— B 系统说要睡了：马上跳过（不等连接断）；醒来恢复 ——
    b.v.system_sleep(true);
    let t = Instant::now();
    until("要睡的 B 被跳过", || right_of_a(&a) == Some((cid.clone(), 1))).await;
    assert!(t.elapsed() < Duration::from_millis(600), "睡眠通知要立刻生效：{:?}", t.elapsed());
    assert_eq!(a.h.devices().iter().find(|d| d.id == bid).unwrap().absent, Some("asleep"));
    b.v.system_sleep(false);
    until("醒了恢复", || right_of_a(&a) == Some((bid.clone(), 0))).await;

    // —— B 上的辅助功能权限被关了（Mac）：没法被操控，跳过；给回来恢复 ——
    b.v.trusted.store(false, Relaxed);
    until("没权限的 B 被跳过", || right_of_a(&a) == Some((cid.clone(), 1))).await;
    assert_eq!(a.h.devices().iter().find(|d| d.id == bid).unwrap().absent, Some("noControl"));
    b.v.trusted.store(true, Relaxed);
    until("权限回来恢复", || right_of_a(&a) == Some((bid.clone(), 0))).await;

    // —— B 退出（断线）：跳过 ——
    b.h.shutdown();
    until("B 退出后 A 接 C", || right_of_a(&a) == Some((cid.clone(), 1))).await;
    until("C 也接 A", || left_of_c(&c) == Some(aid.clone())).await;
    a.h.shutdown();
    c.h.shutdown();
}

/// 一启动就知道有接着但没启用的屏（不用等系统通知或兜底轮询）
#[tokio::test(flavor = "multi_thread")]
async fn idle_monitor_known_at_start() {
    let v = Display { id: "DISPLAY1".into(), name: "Display 1".into(), width: 1920, height: 1200, x: 0, y: 0, physical_mm: [300, 190], scale: 1.0 };
    let dir = tmpdir("idle-start");
    let a = node_idle("A", dir, vec![v], "ASUS PA279").await;
    until("启动后马上认出", || a.h.devices().into_iter().find(|d| d.local).is_some_and(|d| d.idle.iter().any(|m| m.name == "ASUS PA279"))).await;
    a.h.shutdown();
}

/// 外星人那样的显示器（高字节是问它的那一路，低字节是正在显示的）：Mac 经 DP 读到它在显示 Mac，
/// Windows 上同一块屏就自动从桌面摘掉（光标、窗口都不会掉进看不见的屏）；切到 Windows 后自动接回来
#[tokio::test(flavor = "multi_thread")]
async fn shared_monitor_auto_parks_on_windows() {
    let named = |id: &str, name: &str, x: i32| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let w = node("W", tmpdir("ap-w"), vec![named("DISPLAY1", "Display 1", 0), named("DISPLAY6", "AW2726DL", 1920)]).await;
    let m = node_os("M", tmpdir("ap-m"), vec![named("4", "AW2726DL", 0)], "macos").await;
    use ultralinking_core::monitor::Link;
    w.v.links.lock().unwrap().insert("DISPLAY6".into(), Link::Hdmi);
    m.v.links.lock().unwrap().insert("4".into(), Link::Dp);
    // 显示器在显示 Mac：Mac 经 DP 读到 0x0F0F，Windows 经 HDMI 读到 0x110F
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F0F);
    w.v.inputs.lock().unwrap().insert("DISPLAY6".into(), 0x110F);
    pair(&w, &m).await;
    w.h.set_collab(true);
    m.h.set_collab(true);
    let wid = w.h.status().id;
    until("Windows 自动摘掉外星人", || w.v.displays().len() == 1).await;
    until("排列里照样有它", || m.h.devices().into_iter().find(|d| d.id == wid).is_some_and(|d| d.displays.len() == 2)).await;
    // 用户按显示器按钮切到 Windows：Mac 读到 0x0F11
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F11);
    w.v.inputs.lock().unwrap().insert("DISPLAY6".into(), 0x1111);
    let t = Instant::now();
    until("Windows 自动接回外星人", || w.v.displays().len() == 2).await;
    assert!(t.elapsed() < Duration::from_millis(2500), "接回太慢：{:?}", t.elapsed());
    let mid = m.h.status().id;
    until("Mac 那份算在显示别人", || w.h.devices().into_iter().find(|d| d.id == mid).is_some_and(|d| d.elsewhere == vec!["4".to_string()])).await;
    // 没有改输入：显示器还是用户切的那一路
    assert_eq!(w.v.inputs.lock().unwrap().get("DISPLAY6").copied(), Some(0x1111));
    w.h.shutdown();
    m.h.shutdown();
}

/// Windows 上没启用的外星人：Mac 读出外星人切走了（不在显示 Mac），Windows 自动启用它，不用按 Win+P
#[tokio::test(flavor = "multi_thread")]
async fn idle_monitor_wakes_when_switched_here() {
    let named = |id: &str, name: &str, x: i32| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let w = node_idle("W", tmpdir("wake-w"), vec![named("DISPLAY1", "Display 1", 0)], "AW2726DL").await;
    let m = node_os("M", tmpdir("wake-m"), vec![named("4", "AW2726DL", 0)], "macos").await;
    m.v.links.lock().unwrap().insert("4".into(), ultralinking_core::monitor::Link::Dp);
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F0F);
    pair(&w, &m).await;
    w.h.set_collab(true);
    m.h.set_collab(true);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(w.v.displays().len(), 1, "外星人在显示 Mac 时不启用");
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F11);
    let t = Instant::now();
    until("Windows 自动启用外星人", || w.v.displays().len() == 2).await;
    assert!(t.elapsed() < Duration::from_millis(2500), "太慢：{:?}", t.elapsed());
    w.h.shutdown();
    m.h.shutdown();
}

/// 摘屏失败（Windows 正忙着改显示设置、或摘的是主屏）不能就此放弃：过几秒自己再试
#[tokio::test(flavor = "multi_thread")]
async fn auto_park_retries_after_failure() {
    let named = |id: &str, name: &str, x: i32| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let w = node("W", tmpdir("pr-w"), vec![named("DISPLAY1", "Display 1", 0), named("DISPLAY6", "AW2726DL", 1920)]).await;
    let m = node_os("M", tmpdir("pr-m"), vec![named("4", "AW2726DL", 0)], "macos").await;
    use ultralinking_core::monitor::Link;
    w.v.links.lock().unwrap().insert("DISPLAY6".into(), Link::Hdmi);
    m.v.links.lock().unwrap().insert("4".into(), Link::Dp);
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F0F);
    w.v.inputs.lock().unwrap().insert("DISPLAY6".into(), 0x110F);
    w.v.detach_fail.store(1, std::sync::atomic::Ordering::Relaxed);
    pair(&w, &m).await;
    w.h.set_collab(true);
    m.h.set_collab(true);
    until("第一次失败了", || w.v.detach_fail.load(std::sync::atomic::Ordering::Relaxed) == 0).await;
    assert_eq!(w.v.displays().len(), 2);
    let t = Instant::now();
    until("几秒后再试成功", || w.v.displays().len() == 1).await;
    assert!(t.elapsed() < Duration::from_secs(8), "重试太慢：{:?}", t.elapsed());
    w.h.shutdown();
    m.h.shutdown();
}

/// 让 Windows 摘掉外星人的 Mac 掉线了（退出软件、睡眠）：显示器还在显示 Mac，Windows 不能把它接回来（光标会跑丢）。
/// 显示器真的切到 Windows 时（Windows 收到信号自己启用、读出在显示本机）就照用，不再摘
#[tokio::test(flavor = "multi_thread")]
async fn auto_parked_stays_parked_when_peer_goes_away() {
    let named = |id: &str, name: &str, x: i32| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let w = node("W", tmpdir("hold-w"), vec![named("DISPLAY1", "Display 1", 0), named("DISPLAY6", "AW2726DL", 1920)]).await;
    let m = node_os("M", tmpdir("hold-m"), vec![named("4", "AW2726DL", 0)], "macos").await;
    use ultralinking_core::monitor::Link;
    w.v.links.lock().unwrap().insert("DISPLAY6".into(), Link::Hdmi);
    m.v.links.lock().unwrap().insert("4".into(), Link::Dp);
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F0F);
    w.v.inputs.lock().unwrap().insert("DISPLAY6".into(), 0x110F);
    pair(&w, &m).await;
    w.h.set_collab(true);
    m.h.set_collab(true);
    until("Windows 自动摘掉外星人", || w.v.displays().len() == 1).await;
    m.h.shutdown();
    let mid = m.h.status().id;
    until("Mac 掉线", || w.h.devices().into_iter().find(|d| d.id == mid).is_some_and(|d| !d.online)).await;
    tokio::time::sleep(Duration::from_millis(2000)).await;
    assert_eq!(w.v.displays().len(), 1, "Mac 掉线后外星人不能自己接回来");
    // 显示器切到 Windows：Windows 收到信号自己启用了它，读出在显示本机
    w.v.inputs.lock().unwrap().insert("DISPLAY6".into(), 0x1111);
    w.v.set_displays(vec![named("DISPLAY1", "Display 1", 0), named("DISPLAY6", "AW2726DL", 1920)]);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(w.v.displays().len(), 2, "显示器在显示本机时不能再摘");
    w.h.shutdown();
}

/// 外星人指定「仅 Mac」：Windows 摘掉它。用户亲手按显示器按钮切回 Windows（Windows 自己启用、读出在显示本机）：
/// 听显示器的，不再摘；用户又切回 Mac（读出切走了）：照指定再摘
#[tokio::test(flavor = "multi_thread")]
async fn pinned_monitor_follows_hand_switch() {
    let named = |id: &str, name: &str, x: i32| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let w = node("W", tmpdir("pin-w"), vec![named("DISPLAY1", "Display 1", 0), named("DISPLAY6", "AW2726DL", 1920)]).await;
    let m = node_os("M", tmpdir("pin-m"), vec![named("4", "AW2726DL", 0)], "macos").await;
    use ultralinking_core::monitor::Link;
    w.v.links.lock().unwrap().insert("DISPLAY6".into(), Link::Hdmi);
    w.v.inputs.lock().unwrap().insert("DISPLAY6".into(), 0x110F);
    pair(&w, &m).await;
    w.h.set_collab(true);
    let (wid, mid) = (w.h.status().id, m.h.status().id);
    w.h.set_layout(serde_json::json!({"version":3,"devices":[{"id":wid,"x":0,"y":0},{"id":mid,"x":0,"y":0}],
        "away":[format!("{wid}/DISPLAY6")], "pinned":{"aw2726dl": mid}}));
    until("照指定摘掉", || w.v.displays().len() == 1).await;
    // 过一会儿（真人不会在摘掉的同一毫秒按按键）
    tokio::time::sleep(Duration::from_millis(1500)).await;
    // 用户亲手切回 Windows
    w.v.inputs.lock().unwrap().insert("DISPLAY6".into(), 0x1111);
    w.v.set_displays(vec![named("DISPLAY1", "Display 1", 0), named("DISPLAY6", "AW2726DL", 1920)]);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(w.v.displays().len(), 2, "用户切回本机的屏不能再摘");
    assert_eq!(w.v.inputs.lock().unwrap().get("DISPLAY6").copied(), Some(0x1111), "不能把输入切走");
    // 用户又切回 Mac
    w.v.inputs.lock().unwrap().insert("DISPLAY6".into(), 0x110F);
    user_back(&m).await;
    until("又照指定摘掉", || w.v.displays().len() == 1).await;
    w.h.shutdown();
    m.h.shutdown();
}

/// Mac 键盘操作 Windows：⌘ 当 Ctrl（复制粘贴），Mac 的 Control 当 Win（Control+P 投屏），
/// 单按一下 ⌘ = 按一下 Win（开始菜单），Win+L 直接锁屏（系统不让模拟）
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mac_keyboard_reaches_the_windows_key() {
    let a = node_os("A", tmpdir("mwa"), vec![disp("1", 1512, 982, 0, 0, 1.0)], "macos").await;
    let b = node("B", tmpdir("mwb"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let bid = b.h.status().id;
    introduce(&a, &b);
    until("A 发现 B", || a.h.found().iter().any(|f| f.id == bid)).await;
    pair(&a, &b).await;
    until("A 连上 B", || online(&a, &bid)).await;
    let hub = a.v.hub().expect("A 的钩子");
    until("A 的边生效", || {
        hub.on_motion(1511, 500, 4.0, 0.0);
        hub.grabbed()
    })
    .await;
    until("B 被 A 控制", || b.h.status().controlled_by.is_some()).await;
    let keys = |b: &Node| b.v.log().into_iter().filter(|e| matches!(e, Injected::Key { .. })).collect::<Vec<_>>();
    let k = |hid: u16, down: bool| Injected::Key { hid, down };

    // Control+P → Win+P
    b.v.clear_log();
    for (h, d) in [(0xE0, true), (0x13, true), (0x13, false), (0xE0, false)] {
        hub.on_key(h, d);
    }
    until("B 收到 Win+P", || keys(&b).len() >= 4).await;
    assert_eq!(keys(&b), vec![k(0xE3, true), k(0x13, true), k(0x13, false), k(0xE3, false)]);

    // ⌘C → Ctrl+C，后面不多按 Win
    b.v.clear_log();
    for (h, d) in [(0xE3, true), (0x06, true), (0x06, false), (0xE3, false)] {
        hub.on_key(h, d);
    }
    until("B 收到 Ctrl+C", || keys(&b).len() >= 4).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(keys(&b), vec![k(0xE0, true), k(0x06, true), k(0x06, false), k(0xE0, false)]);

    // 单按 ⌘ → Ctrl 按下松开，再按一下 Win
    b.v.clear_log();
    hub.on_key(0xE3, true);
    hub.on_key(0xE3, false);
    until("B 收到 Win", || keys(&b).len() >= 4).await;
    assert_eq!(keys(&b), vec![k(0xE0, true), k(0xE0, false), k(0xE3, true), k(0xE3, false)]);

    // Control+L → 锁屏，L 不注入
    b.v.clear_log();
    for (h, d) in [(0xE0, true), (0x0F, true), (0x0F, false), (0xE0, false)] {
        hub.on_key(h, d);
    }
    until("B 锁屏", || b.v.screen_locked()).await;
    until("Win 松开", || keys(&b).contains(&k(0xE3, false))).await;
    assert!(!keys(&b).iter().any(|e| matches!(e, Injected::Key { hid: 0x0F, .. })), "{:?}", keys(&b));
}

/// 外星人指定「仅 Mac」，Windows 上没启用（「仅电脑屏幕」）。用户把显示器切到 Windows：Mac 读出切走了，
/// Windows 照样启用它（不然这块屏就黑着），读出在显示本机就照用，不按指定摘掉
#[tokio::test(flavor = "multi_thread")]
async fn pinned_idle_monitor_wakes_when_switched_here() {
    let named = |id: &str, name: &str, x: i32| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let w = node_idle("W", tmpdir("pwake-w"), vec![named("DISPLAY1", "Display 1", 0)], "AW2726DL").await;
    let m = node_os("M", tmpdir("pwake-m"), vec![named("4", "AW2726DL", 0)], "macos").await;
    use ultralinking_core::monitor::Link;
    m.v.links.lock().unwrap().insert("4".into(), Link::Dp);
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F0F);
    w.v.links.lock().unwrap().insert("X".into(), Link::Hdmi);
    // 和真机一样：Windows 这一路刚启用时读不到显示器
    pair(&w, &m).await;
    w.h.set_collab(true);
    m.h.set_collab(true);
    let (wid, mid) = (w.h.status().id, m.h.status().id);
    w.h.set_layout(serde_json::json!({"version":3,"devices":[{"id":wid,"x":0,"y":0},{"id":mid,"x":0,"y":0}],
        "away":[format!("{wid}/X")], "pinned":{"aw2726dl": mid}}));
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(w.v.displays().len(), 1);
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F11);
    until("Windows 启用外星人", || w.v.displays().len() == 2).await;
    tokio::time::sleep(Duration::from_millis(3000)).await;
    assert_eq!(w.v.displays().len(), 2, "本机读不到时，Mac 读出切走了也算在显示本机，不能按指定摘掉");
    w.v.inputs.lock().unwrap().insert("X".into(), 0x1111);
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(w.v.displays().len(), 2, "在显示本机的屏不能按指定摘掉");
    // 用户切回 Mac：Windows 这边一时读不到（显示器不理不在显示的那一路），Mac 读出在显示 Mac，照指定摘掉
    w.v.inputs.lock().unwrap().remove("X");
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F0F);
    user_back(&m).await;
    let t = Instant::now();
    until("切回 Mac 后摘掉", || w.v.displays().len() == 1).await;
    // 显示器报「在显示 Mac」要稳定 3 秒才算一次操作（读不准的屏会一闪而过）
    assert!(t.elapsed() < Duration::from_millis(4000), "摘得太慢：{:?}", t.elapsed());
    w.h.shutdown();
    m.h.shutdown();
}

/// 外星人指定「仅 Mac」、Windows 已经摘掉了它（摘掉的屏 Windows 不会因为来了信号就自己启用，本机也读不到）。
/// 用户把显示器切到 Windows：Mac 读出切走了，Windows 就把它接回来；切回 Mac 再照指定摘掉
#[tokio::test(flavor = "multi_thread")]
async fn pinned_parked_monitor_comes_back_when_switched_here() {
    let named = |id: &str, name: &str, x: i32| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let w = node("W", tmpdir("ppark-w"), vec![named("DISPLAY1", "Display 1", 0), named("DISPLAY6", "AW2726DL", 1920)]).await;
    let m = node_os("M", tmpdir("ppark-m"), vec![named("4", "AW2726DL", 0)], "macos").await;
    use ultralinking_core::monitor::Link;
    w.v.links.lock().unwrap().insert("DISPLAY6".into(), Link::Hdmi);
    m.v.links.lock().unwrap().insert("4".into(), Link::Dp);
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F0F);
    pair(&w, &m).await;
    w.h.set_collab(true);
    m.h.set_collab(true);
    let (wid, mid) = (w.h.status().id, m.h.status().id);
    w.h.set_layout(serde_json::json!({"version":3,"devices":[{"id":wid,"x":0,"y":0},{"id":mid,"x":0,"y":0}],
        "away":[format!("{wid}/DISPLAY6")], "pinned":{"aw2726dl": mid}}));
    until("照指定摘掉", || w.v.displays().len() == 1).await;
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F11);
    let t = Instant::now();
    until("Mac 读出切走了，Windows 接回来", || w.v.displays().len() == 2).await;
    assert!(t.elapsed() < Duration::from_millis(3000), "太慢：{:?}", t.elapsed());
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F0F);
    until("切回 Mac 后又摘掉", || w.v.displays().len() == 1).await;
    w.h.shutdown();
    m.h.shutdown();
}

/// Windows 只能「全部扩展」：外星人切过来时启用它，但同样接着没启用、正在显示 Mac 的 ASUS 不能跟着被启用
#[tokio::test(flavor = "multi_thread")]
async fn waking_one_monitor_leaves_the_others_idle() {
    let named = |id: &str, name: &str, x: i32| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let w = node_idle("W", tmpdir("one-w"), vec![named("DISPLAY1", "Display 1", 0)], "AW2726DL").await;
    w.v.idle.lock().unwrap().push(named("Y", "ASUS PA279", 0));
    let m = node_os("M", tmpdir("one-m"), vec![named("4", "AW2726DL", 0), named("5", "ASUS PA279", 2560)], "macos").await;
    m.v.links.lock().unwrap().insert("4".into(), ultralinking_core::monitor::Link::Dp);
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F0F);
    pair(&w, &m).await;
    w.h.set_collab(true);
    m.h.set_collab(true);
    tokio::time::sleep(Duration::from_millis(1000)).await;
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F11);
    until("只启用外星人", || {
        let names: Vec<String> = w.v.displays().iter().map(|d| d.name.clone()).collect();
        names.contains(&"AW2726DL".to_string()) && !names.contains(&"ASUS PA279".to_string())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(!w.v.displays().iter().any(|d| d.name == "ASUS PA279"), "ASUS 不能被顺带启用");
    w.h.shutdown();
    m.h.shutdown();
}

/// A 的鼠标在 B 上拖着窗口（左键按着，不是文件）推回 A：B 只查一次是不是拖文件（每查一次卡主循环），
/// 在屏边就地松开左键（窗口停在屏边，不粘着光标），键鼠回 A；A 物理松开左键时 B 不会再收到一次松开
#[tokio::test(flavor = "multi_thread")]
async fn window_drag_across_edge_releases_once_at_edge() {
    let a = node("A", tmpdir("wda"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("wdb"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let (aid, bid) = (a.h.status().id, b.h.status().id);
    introduce(&a, &b);
    pair(&a, &b).await;
    until("互相连上", || online(&a, &bid) && online(&b, &aid)).await;
    let ha = a.v.hub().expect("A 的钩子");
    a.v.set_cursor(1919, 500);
    until("A 推到 B", || {
        ha.on_motion(1919, 500, 4.0, 0.0);
        ha.grabbed()
    })
    .await;
    until("B 被 A 控制", || b.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    ha.on_motion(0, 0, 200.0, 0.0);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(ha.on_button(0, true), "按下交给 B");
    until("B 按下左键", || b.v.log().contains(&Injected::Button { b: 0, down: true })).await;
    b.v.clear_log();
    // 往左拖回 A，多推几下
    until("键鼠回 A", || {
        ha.on_motion(0, 0, -80.0, 0.0);
        a.h.status().focus.is_none()
    })
    .await;
    until("B 在屏边松开左键", || b.v.log().contains(&Injected::Button { b: 0, down: false })).await;
    let probes = b.h.status().drag.iter().filter(|s| s.contains("probe found no file drag")).count();
    assert_eq!(probes, 1, "同一次按住只查一次：{:?}", b.h.status().drag);
    let ups = b.v.log().iter().filter(|e| **e == Injected::Button { b: 0, down: false }).count();
    ha.on_button(0, false);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let ups2 = b.v.log().iter().filter(|e| **e == Injected::Button { b: 0, down: false }).count();
    assert_eq!(ups, ups2, "物理松开不再给 B");
}

/// 自动摘掉的屏：让它摘的那台电脑还在线，但读数一时读不出来（读不出≠切走了）——不能接回来，
/// 不然读数一闪就摘一次接一次，桌面来回重排（TD 上 ASUS 每 5 分钟翻一轮）。那台亲自读出切走了才接回
#[tokio::test(flavor = "multi_thread")]
async fn auto_parked_stays_parked_when_peer_reading_drops_out() {
    let named = |id: &str, name: &str, x: i32| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let w = node("W", tmpdir("blip-w"), vec![named("DISPLAY1", "Display 1", 0), named("DISPLAY6", "AW2726DL", 1920)]).await;
    let m = node_os("M", tmpdir("blip-m"), vec![named("4", "AW2726DL", 0)], "macos").await;
    use ultralinking_core::monitor::Link;
    w.v.links.lock().unwrap().insert("DISPLAY6".into(), Link::Hdmi);
    m.v.links.lock().unwrap().insert("4".into(), Link::Dp);
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F0F);
    w.v.inputs.lock().unwrap().insert("DISPLAY6".into(), 0x110F);
    pair(&w, &m).await;
    w.h.set_collab(true);
    m.h.set_collab(true);
    until("Windows 自动摘掉外星人", || w.v.displays().len() == 1).await;
    // Mac 一时读不出
    m.v.inputs.lock().unwrap().remove("4");
    tokio::time::sleep(Duration::from_millis(3000)).await;
    assert_eq!(w.v.displays().len(), 1, "Mac 读不出不等于切走了，不能接回来");
    // Mac 亲自读出切走了（在显示 HDMI 那一路）
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F11);
    let t = Instant::now();
    while w.v.displays().len() != 2 && t.elapsed() < Duration::from_secs(20) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    eprintln!("接回用了 {:?}", t.elapsed());
    assert_eq!(w.v.displays().len(), 2, "Mac 读出切走后接回来");
    w.h.shutdown();
    m.h.shutdown();
}

/// 别的电脑对共享显示器的「在显示我」读数一闪而过（Mac 经转接芯片读 ASUS 偶尔冒一下）：不能据此摘掉本机正在用的那份。
/// 连着报够 3 秒才摘
#[tokio::test(flavor = "multi_thread")]
async fn brief_here_blip_from_peer_does_not_park() {
    let named = |id: &str, name: &str, x: i32| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let w = node("W", tmpdir("blip2-w"), vec![named("DISPLAY1", "Display 1", 0), named("DISPLAY2", "ASUS PA279", 1920)]).await;
    let m = node_os("M", tmpdir("blip2-m"), vec![named("5", "ASUS PA279", 0)], "macos").await;
    use ultralinking_core::monitor::Link;
    m.v.links.lock().unwrap().insert("5".into(), Link::Hdmi);
    m.v.inputs.lock().unwrap().insert("5".into(), 0x0F);
    pair(&w, &m).await;
    w.h.set_collab(true);
    m.h.set_collab(true);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    // Mac 读出一下「在显示我」（HDMI-1 = 0x11），2 秒后又读出在显示别的（DP）
    m.v.inputs.lock().unwrap().insert("5".into(), 0x11);
    user_back(&m).await;
    let watch = |ms: u64| {
        let v = w.v.clone();
        async move {
            let t = Instant::now();
            while t.elapsed() < Duration::from_millis(ms) {
                assert_eq!(v.displays().len(), 2, "一闪而过的读数不能摘本机的屏");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    };
    watch(1300).await;
    m.v.inputs.lock().unwrap().insert("5".into(), 0x0F);
    user_back(&m).await;
    watch(4000).await;
    // 一直读得出在显示 Mac：照常摘
    m.v.inputs.lock().unwrap().insert("5".into(), 0x11);
    user_back(&m).await;
    let t = Instant::now();
    while w.v.displays().len() != 1 && t.elapsed() < Duration::from_secs(25) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(w.v.displays().len(), 1, "连着报够了就摘");
    w.h.shutdown();
    m.h.shutdown();
}

/// 一块显示器接三台电脑：L（Windows，HDMI-2）、M（Mac，HDMI-1）、T（Windows，DP）。
/// 显示器在显示 L（输入源 0x12）：M 读到的是「HDMI」，但 L 也走 HDMI，分不清是哪一路，不能说在显示 M；
/// T 读到不是 DP，肯定不是 T。所以 L 那份照用，不能被摘；T 那份是「在显示别的电脑」
#[tokio::test(flavor = "multi_thread")]
async fn three_computers_share_one_monitor_same_interface_is_not_proof() {
    let named = |id: &str, name: &str, x: i32| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let l = node("L", tmpdir("tri-l"), vec![named("DISPLAY1", "Display 1", 0), named("DISPLAY2", "ASUS PA279", 1920)]).await;
    let m = node_os("M", tmpdir("tri-m"), vec![named("1", "Built-in Retina Display", 0), named("5", "ASUS PA279", 1512)], "macos").await;
    let t = node("T", tmpdir("tri-t"), vec![named("DISPLAY1", "Display 1", 0), named("DISPLAY5", "ASUS PA279", 1920)]).await;
    use ultralinking_core::monitor::Link;
    l.v.links.lock().unwrap().insert("DISPLAY2".into(), Link::Hdmi);
    m.v.links.lock().unwrap().insert("5".into(), Link::Hdmi);
    t.v.links.lock().unwrap().insert("DISPLAY5".into(), Link::Dp);
    // 显示器在显示 L：能读的两台读到 0x12（L 自己读不出）
    m.v.inputs.lock().unwrap().insert("5".into(), 0x12);
    t.v.inputs.lock().unwrap().insert("DISPLAY5".into(), 0x12);
    pair(&l, &m).await;
    pair(&l, &t).await;
    let (mid, tid) = (m.h.status().id, t.h.status().id);
    until("M 和 T 互相认识并连上", || m.h.devices().iter().any(|d| d.id == tid && d.online)).await;
    l.h.set_collab(true);
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(8) {
        assert_eq!(l.v.displays().len(), 2, "M 只知道是 HDMI、分不清是不是自己：不能摘 L 那份");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _ = mid;
    l.h.shutdown();
    m.h.shutdown();
    t.h.shutdown();
}

/// 用户的规则（12-17）：谁后操作是谁的。ASUS 选的是 Mac，用户按显示器按键切到 L：L 的 Windows 里它出现了 →
/// 先不摘，稳定 2 秒算一次操作，L 把「仅 L」写进排列，同步到 M
#[tokio::test(flavor = "multi_thread")]
async fn monitor_switched_to_me_by_button_is_claimed() {
    let named = |id: &str, name: &str, x: i32| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let l = node("L", tmpdir("claim-l"), vec![named("DISPLAY1", "Display 1", 0)]).await;
    let m = node_os("M", tmpdir("claim-m"), vec![named("1", "Built-in Retina Display", 0), named("5", "ASUS PA279", 1512)], "macos").await;
    pair(&l, &m).await;
    l.h.set_collab(true);
    let (lid, mid) = (l.h.status().id, m.h.status().id);
    // 用户在面板选了「仅 M」：L 那份标走
    let mut v = l.h.layout().unwrap_or(serde_json::json!({}));
    v["away"] = serde_json::json!([format!("{lid}/DISPLAY2")]);
    v["pinned"] = serde_json::json!({ "asuspa279": mid });
    l.h.set_layout(v);
    tokio::time::sleep(Duration::from_secs(1)).await;
    // 按键切到 L：L 的系统里出现了 ASUS
    l.v.set_displays(vec![named("DISPLAY1", "Display 1", 0), named("DISPLAY2", "ASUS PA279", 1920)]);
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(1800) {
        assert_eq!(l.v.displays().len(), 2, "刚出现的不摘（可能正是用户切过来）");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    until("L 认出操作，排列改成「仅 L」", || l.h.layout().is_some_and(|v| v["pinned"]["asuspa279"] == serde_json::json!(lid))).await;
    until("M 收到", || m.h.layout().is_some_and(|v| v["pinned"]["asuspa279"] == serde_json::json!(lid))).await;
    assert_eq!(l.v.displays().len(), 2, "归 L 了：不摘");
    let lay = l.h.layout().unwrap();
    assert!(lay["away"].as_array().unwrap().iter().all(|x| x.as_str() != Some(&format!("{lid}/DISPLAY2"))));
    l.h.shutdown();
    m.h.shutdown();
}

/// 12-17 真机：ASUS 切到 LexZeon，Windows 以为在送 4K、显示器没接住一直黑着，降一档再升回才亮。
/// 现在：归本机、刚启用的共享屏，过 6 秒还不回话（而这型号在本机回过话）→ 自动重新协商一次，只一次
#[tokio::test(flavor = "multi_thread")]
async fn silent_monitor_is_relinked_once() {
    let named = |id: &str, name: &str, x: i32| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let run = |known: bool, tag: &'static str| async move {
        let dir = tmpdir(tag);
        if known {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("ddc-ok.json"), br#"["asuspa279"]"#).unwrap();
        }
        let l = node("L", dir, vec![named("DISPLAY1", "Display 1", 0)]).await;
        let m = node_os("M", tmpdir(&format!("{tag}-m")), vec![named("1", "Built-in Retina Display", 0), named("5", "ASUS PA279", 1512)], "macos").await;
        pair(&l, &m).await;
        l.h.set_collab(true);
        let lid = l.h.status().id;
        let mut v = l.h.layout().unwrap_or(serde_json::json!({}));
        v["pinned"] = serde_json::json!({ "asuspa279": lid });
        v["away"] = serde_json::json!([format!("{}/5", m.h.status().id)]);
        l.h.set_layout(v);
        let reads0 = l.v.ddc_reads();
        // 显示器切到 L：L 的系统里出现了，却读不出（没接住）
        l.v.set_displays(vec![named("DISPLAY1", "Display 1", 0), named("DISPLAY2", "ASUS PA279", 1920)]);
        tokio::time::sleep(Duration::from_millis(12500)).await;
        let _ = reads0;
        // 切换后读一阵（4 秒内）、重新协商前后各读一次；之后不再读（不轮询打扰显示器菜单）
        let r1 = l.v.ddc_reads();
        tokio::time::sleep(Duration::from_secs(3)).await;
        let n = l.v.relinks.load(std::sync::atomic::Ordering::Relaxed);
        let reads = l.v.ddc_reads() - r1;
        l.h.shutdown();
        m.h.shutdown();
        (n, reads)
    };
    let (n, reads) = run(true, "relink-yes").await;
    assert_eq!(n, 1, "回过话的型号：重新协商一次，只一次");
    assert_eq!(reads, 0, "安静下来后不再读显示器");
    let (n, _) = run(false, "relink-no").await;
    assert_eq!(n, 0, "本来就读不出的显示器：不去闪它");
}

/// 12-17 build.211 真机：面板把外星人从 Mac Studio 给 True_Dragon。
/// Mac Studio 现在也能摘屏：摘掉自己那份，并先把显示器切到 TD 那一路；
/// TD 接回时显示器还没切过来（这一路没信号，Windows 点不亮）：那份留在摘掉的单子里，别的电脑照样看得到，不反复重试
#[tokio::test(flavor = "multi_thread")]
async fn giving_a_monitor_away_from_mac_switches_it_and_keeps_the_copy() {
    let named = |id: &str, name: &str, x: i32| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let w = node("W", tmpdir("give-w"), vec![named("DISPLAY1", "Display 1", 0), named("DISPLAY6", "AW2726DL", 1920)]).await;
    let m = node_os("M", tmpdir("give-m"), vec![named("4", "AW2726DL", 0), named("5", "Studio Display", 2560)], "macos").await;
    use ultralinking_core::monitor::Link;
    w.v.links.lock().unwrap().insert("DISPLAY6".into(), Link::Hdmi);
    m.v.links.lock().unwrap().insert("4".into(), Link::Dp);
    // Mac 见过显示器在 TD 那一路（学到 TD 那一路的编码），现在在显示 Mac
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F11);
    w.v.inputs.lock().unwrap().insert("DISPLAY6".into(), 0x1111);
    pair(&w, &m).await;
    w.h.set_collab(true);
    m.h.set_collab(true);
    let (wid, mid) = (w.h.status().id, m.h.status().id);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F0F);
    w.h.set_layout(serde_json::json!({"version":3,"devices":[{"id":wid,"x":0,"y":0},{"id":mid,"x":0,"y":0}],
        "away":[format!("{wid}/DISPLAY6")], "pinned":{"aw2726dl": mid}}));
    until("TD 照指定摘掉", || w.v.displays().len() == 1).await;
    assert_eq!(m.v.displays().len(), 2, "Mac 自己那份在用");
    // 显示器不在 TD 那一路时，TD 接不回来
    w.v.no_signal.lock().unwrap().insert("DISPLAY6".into());
    // 面板改成「仅 TD」
    m.h.set_layout(serde_json::json!({"version":3,"devices":[{"id":wid,"x":0,"y":0},{"id":mid,"x":0,"y":0}],
        "away":[format!("{mid}/4")], "pinned":{"aw2726dl": wid}}));
    until("Mac 摘掉自己那份", || m.v.displays().len() == 1).await;
    let code = m.v.inputs.lock().unwrap().get("4").copied();
    assert!(matches!(code, Some(c) if c & 0xFF == 0x11), "Mac 把显示器切到 TD 那一路：{code:?}");
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(w.v.displays().len(), 1, "这一路没信号，接不回来");
    let copies = |n: &Node| {
        let st = n.h.status();
        st.monitors.unwrap()["shared"]["monitors"].as_array().cloned().unwrap_or_default().iter().filter(|x| x["name"] == "AW2726DL").map(|x| x["copies"].as_array().map(|c| c.len()).unwrap_or(0)).next().unwrap_or(0)
    };
    assert_eq!(copies(&m), 2, "TD 那份还在共享屏里（Mac 看得到）");
    assert_eq!(copies(&w), 2);
    let history = w.h.status().monitors.unwrap()["auto"]["history"].as_array().map(|a| a.len()).unwrap_or(0);
    tokio::time::sleep(Duration::from_millis(3000)).await;
    let later = w.h.status().monitors.unwrap()["auto"]["history"].as_array().map(|a| a.len()).unwrap_or(0);
    assert_eq!(history, later, "系统里的屏没变就不反复接");
    // 显示器切过来了（本机读不到，也没有通知）：隔一阵再试就接回来
    w.v.no_signal.lock().unwrap().clear();
    let t = Instant::now();
    while w.v.displays().len() != 2 {
        assert!(t.elapsed() < Duration::from_secs(15), "隔一阵再试");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    w.h.shutdown();
    m.h.shutdown();
}

/// 别的电脑「接着没启用」的那块显示器，本机也要当成共享屏（面板「给谁用」能选那台）：那台把它告诉别人（协议 20）
#[tokio::test(flavor = "multi_thread")]
async fn idle_copy_on_another_computer_is_shared_everywhere() {
    let named = |id: &str, name: &str| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x: 0, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let w = node_idle("W", tmpdir("idles-w"), vec![named("DISPLAY1", "Display 1")], "AW2726DL").await;
    let m = node_os("M", tmpdir("idles-m"), vec![named("4", "AW2726DL")], "macos").await;
    pair(&w, &m).await;
    w.h.set_collab(true);
    m.h.set_collab(true);
    let wid = w.h.status().id;
    until("Mac 知道 W 上也接着外星人", || m.h.devices().iter().any(|d| d.id == wid && d.known.iter().any(|n| n == "AW2726DL"))).await;
    let shared = |n: &Node| n.h.status().monitors.map(|v| v["shared"]["monitors"].as_array().map(|a| a.iter().filter(|m| m["name"] == "AW2726DL").map(|m| m["copies"].as_array().map(|c| c.len()).unwrap_or(0)).sum::<usize>()).unwrap_or(0)).unwrap_or(0);
    until("两台都把外星人当成两份的共享屏", || shared(&w) == 2 && shared(&m) == 2).await;
    w.h.shutdown();
    m.h.shutdown();
}

/// 把一台电脑唯一开着的那块屏给别的电脑（12-17 Mac Studio 只剩外星人，给 True_Dragon）：
/// 系统不让全停，屏留着开着；但显示器要切到那台的输入（那台自己说过用哪个编码），那台随后启用它。不能反复去摘
#[tokio::test(flavor = "multi_thread")]
async fn giving_away_the_only_screen_switches_the_monitor_over() {
    let named = |id: &str, name: &str| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x: 0, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let wdir = tmpdir("only-w");
    std::fs::create_dir_all(&wdir).unwrap();
    // W 以前读出过：外星人切到 W 用 HDMI（0x11）
    std::fs::write(wdir.join("monitor-mine.json"), br#"{"aw2726dl":17}"#).unwrap();
    let w = node_idle("W", wdir, vec![named("DISPLAY1", "Display 1")], "AW2726DL").await;
    let m = node_os("M", tmpdir("only-m"), vec![named("4", "AW2726DL")], "macos").await;
    use ultralinking_core::monitor::Link;
    m.v.links.lock().unwrap().insert("4".into(), Link::Dp);
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F0F);
    w.v.links.lock().unwrap().insert("X".into(), Link::Hdmi);
    pair(&w, &m).await;
    w.h.set_collab(true);
    m.h.set_collab(true);
    let (wid, mid) = (w.h.status().id, m.h.status().id);
    until("Mac 知道 W 上也接着外星人", || m.h.devices().iter().any(|d| d.id == wid && d.known.iter().any(|n| n == "AW2726DL"))).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    // 用户在 W 的面板上把外星人给 W：Mac 那份不标走（那是 Mac 唯一的屏）
    w.h.set_layout(serde_json::json!({"version":3,"devices":[{"id":wid,"x":0,"y":0},{"id":mid,"x":2560,"y":0}],
        "away":[], "pinned":{"aw2726dl": wid}}));
    until("Mac 把显示器切到 W 那一路", || m.v.inputs.lock().unwrap().get("4") == Some(&0x11)).await;
    until("W 启用外星人", || w.v.displays().len() == 2).await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(m.v.displays().len(), 1, "Mac 唯一的屏不能停用");
    let parks = m.h.status().monitors.map(|v| v["auto"]["history"].as_array().map(|a| a.iter().filter(|h| h["what"] == "park").count()).unwrap_or(0)).unwrap_or(0);
    assert_eq!(parks, 0, "不该反复去摘 Mac 唯一的屏");
    w.h.shutdown();
    m.h.shutdown();
}

/// 两边都不知道「切到 W 用哪一路」（W 那一路从没启用过、Mac 也没见过 W 用它）：Mac 读显示器报的输入源，
/// 去掉自己那一路，一个个切过去试；W 接上（读出在显示自己、报出编码）就记下。试错的那一路 W 不会接上
#[tokio::test(flavor = "multi_thread")]
async fn unknown_input_is_found_by_trying_the_monitors_inputs() {
    let named = |id: &str, name: &str| Display { id: id.into(), name: name.into(), width: 2560, height: 1440, x: 0, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let w = node_idle("W", tmpdir("probe-w"), vec![named("DISPLAY1", "Display 1")], "AW2726DL").await;
    let m = node_os("M", tmpdir("probe-m"), vec![named("4", "AW2726DL")], "macos").await;
    use ultralinking_core::monitor::Link;
    m.v.links.lock().unwrap().insert("4".into(), Link::Dp);
    m.v.inputs.lock().unwrap().insert("4".into(), 0x0F0F);
    m.v.caps.lock().unwrap().insert("4".into(), "(prot(monitor)vcp(02 10 60(0F 12 11) D6(01 05)))".into());
    w.v.links.lock().unwrap().insert("X".into(), Link::Hdmi);
    w.v.no_signal.lock().unwrap().insert("X".into());
    // 显示器切到 0x11（W 接的那一路）：W 这一路来了信号，启用后读出在显示自己
    let wv = w.v.clone();
    m.v.on_switch.lock().unwrap().push(("4".into(), 0x11, Box::new(move || {
        wv.no_signal.lock().unwrap().clear();
        wv.inputs.lock().unwrap().insert("X".into(), 0x1111);
    })));
    pair(&w, &m).await;
    w.h.set_collab(true);
    m.h.set_collab(true);
    let (wid, mid) = (w.h.status().id, m.h.status().id);
    until("Mac 知道 W 上也接着外星人", || m.h.devices().iter().any(|d| d.id == wid && d.known.iter().any(|n| n == "AW2726DL"))).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    w.h.set_layout(serde_json::json!({"version":3,"devices":[{"id":wid,"x":0,"y":0},{"id":mid,"x":2560,"y":0}],
        "away":[], "pinned":{"aw2726dl": wid}}));
    let t = Instant::now();
    while w.v.displays().len() < 2 {
        assert!(t.elapsed() < Duration::from_secs(25), "W 一直没接上外星人；Mac 现在切在 {:?}\nM: {}\nW: {}", m.v.inputs.lock().unwrap().get("4"), saved(m.dir.join("display-log.jsonl")).unwrap_or_default(), saved(w.dir.join("display-log.jsonl")).unwrap_or_default());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(m.v.inputs.lock().unwrap().get("4"), Some(&0x11));
    let t = Instant::now();
    while !saved(m.dir.join("monitor-codes.json")).is_ok_and(|s| s.contains("17")) {
        assert!(t.elapsed() < Duration::from_secs(10), "Mac 没记下切到 W 用 0x11");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(saved(m.dir.join("ddc-caps.json")).is_ok_and(|s| s.contains("aw2726dl")), "读过的输入源按型号记住");
    assert_eq!(m.v.displays().len(), 1, "Mac 唯一的屏不能停用");
    w.h.shutdown();
    m.h.shutdown();
}

/// ultralinking logs：一条命令把本机和连着的电脑的日志存到一处；只传清单里的文件
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn logs_are_collected_from_every_connected_computer() {
    let a = node("A", tmpdir("logs-a"), vec![disp("A1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("logs-b"), vec![disp("B1", 1920, 1080, 0, 0, 1.0)]).await;
    pair(&a, &b).await;
    let bid = b.h.status().id;
    until("连上", || online(&a, &bid)).await;
    std::fs::write(b.dir.join("ultralinking.log"), "1000 INFO x old\n9999999999999 INFO x new\n").unwrap();
    std::fs::write(b.dir.join("identity.json"), "secret").unwrap();
    let out = a.dir.join("collected");
    let v = tokio::time::timeout(Duration::from_secs(20), a.h.logs(5000, out.clone())).await.unwrap().unwrap();
    let cs = v["computers"].as_array().unwrap();
    assert_eq!(cs.len(), 2, "{v}");
    assert!(cs.iter().all(|c| c["ok"] == true), "{v}");
    let bd = out.join(ultralinking_core::logs::folder_name("B", &bid));
    assert_eq!(std::fs::read_to_string(bd.join("ultralinking.log")).unwrap(), "9999999999999 INFO x new\n");
    assert!(!bd.join("identity.json").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn each_computer_sees_which_version_the_others_run() {
    let mk = |name: &'static str, build: &'static str, tag: &'static str| async move {
        let dir = tmpdir(tag);
        let v = Arc::new(Virtual::with_os(vec![disp(&format!("{name}1"), 1920, 1080, 0, 0, 1.0)], "windows"));
        let notes = Arc::new(Mutex::new(Vec::new()));
        let n2 = notes.clone();
        // 测试里不去 GitHub：自动更新关掉
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("prefs.json"), r#"{"autoUpdate":false}"#).unwrap();
        let mut cfg = Config::new(dir.clone(), name.into(), v.clone(), Box::new(move |n| n2.lock().unwrap().push(n)));
        cfg.port = 0;
        cfg.beacon_port = 0;
        cfg.mdns = false;
        cfg.clipboard = false;
        cfg.build = build.into();
        let h = ultralinking_core::start(cfg).await.unwrap();
        Node { h, v, notes, dir }
    };
    let a = mk("A", "v0.1.0-build.300", "build-a").await;
    let b = mk("B", "v0.1.0-build.301", "build-b").await;
    pair(&a, &b).await;
    let (aid, bid) = (a.h.status().id, b.h.status().id);
    until("A 知道 B 的版本", || a.h.devices().iter().any(|d| d.id == bid && d.build.as_deref() == Some("v0.1.0-build.301"))).await;
    until("B 知道 A 的版本", || b.h.devices().iter().any(|d| d.id == aid && d.build.as_deref() == Some("v0.1.0-build.300"))).await;
    assert_eq!(a.h.devices().iter().find(|d| d.local).unwrap().build.as_deref(), Some("v0.1.0-build.300"));
    // 自动更新关着：A 不去下载
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(matches!(a.h.update_status().phase, ultralinking_core::update::Phase::Idle), "{:?}", a.h.update_status());
}

/// 「刷新显示器」在一台按，连着的每台都按自己的归属做一遍（只读时谁都不动）
#[tokio::test(flavor = "multi_thread")]
async fn refresh_monitors_reaches_every_computer() {
    let a = node("A", tmpdir("refresh-a"), vec![disp("A1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("refresh-b"), vec![disp("B1", 1920, 1080, 0, 0, 1.0)]).await;
    pair(&a, &b).await;
    let bid = b.h.status().id;
    until("连上", || online(&a, &bid)).await;
    let refreshed = |n: &Node| saved(n.dir.join("display-log.jsonl")).unwrap_or_default().lines().filter(|l| l.contains("\"kind\":\"refresh\"")).count();
    a.h.refresh_monitors();
    until("两台都刷新了", || refreshed(&a) == 1 && refreshed(&b) == 1).await;
    // 只读：按了也不做
    a.h.set_pref("monitorControl", serde_json::json!("read"));
    until("B 也是只读", || b.h.prefs()["monitorControl"] == "read").await;
    a.h.refresh_monitors();
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!((refreshed(&a), refreshed(&b)), (1, 1));
}

/// 显示器遮罩：在 A 上遮 B 的屏（协同关着也行），各台都知道、B 保持唤醒；在任何一台真键盘上按 Shift+Esc 全部关掉
#[tokio::test(flavor = "multi_thread")]
async fn mask_and_shift_esc_across_computers() {
    use std::sync::atomic::Ordering::Relaxed;
    let a = node("A", tmpdir("mask-a"), vec![disp("A1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("mask-b"), vec![disp("B1", 1920, 1080, 0, 0, 1.0), disp("B2", 1920, 1080, 1920, 0, 1.0)]).await;
    pair(&a, &b).await;
    let (aid, bid) = (a.h.status().id, b.h.status().id);
    until("连上", || online(&a, &bid) && online(&b, &aid)).await;
    a.h.set_collab(false);
    until("协同都关了", || !a.h.status().collab && !b.h.status().collab).await;
    let shown = |n: &Node, id: &str| n.h.devices().into_iter().find(|d| d.id == id).map(|d| d.masked).unwrap_or_default();
    let ids = |n: &Node| n.v.mask.lock().unwrap().ids.clone();
    // 没有遮罩时 Shift+Esc 照常给程序
    assert!(!a.v.press_shift_esc() && !b.v.press_shift_esc());

    b.v.lights.lock().unwrap().insert("B2".into(), 70);
    let light = || b.v.lights.lock().unwrap()["B2"];
    a.h.mask(&bid, "B2", true);
    until("B 遮上 B2，A 看得到", || ids(&b) == ["B2"] && shown(&a, &bid) == ["B2"] && shown(&b, &bid) == ["B2"]).await;
    assert!(ids(&a).is_empty());
    until("B 保持唤醒", || b.v.awake.load(Relaxed)).await;
    until("B2 背光压到最低", || light() == 0).await;
    a.h.mask(&bid, "没有这块屏", true);
    a.h.mask(&aid, "A1", true);
    until("A 也遮上", || ids(&a) == ["A1"] && shown(&b, &aid) == ["A1"]).await;
    assert_eq!(ids(&b), ["B2"]);

    // 在 A 的键盘上按：两台都露出来，都不再听键盘，B 放开唤醒
    assert!(a.v.press_shift_esc());
    until("全关了", || ids(&a).is_empty() && ids(&b).is_empty() && shown(&a, &bid).is_empty() && shown(&b, &aid).is_empty()).await;
    until("都不听了", || !a.v.press_shift_esc() && !b.v.press_shift_esc()).await;
    until("放开唤醒", || !b.v.awake.load(Relaxed)).await;
    until("B2 亮度还回", || light() == 70).await;

    // 只有 B 遮着，在 A 的键盘上按也关得掉
    a.h.mask(&bid, "B1", true);
    until("A 在听", || ids(&b) == ["B1"] && a.v.mask.lock().unwrap().watch).await;
    assert!(a.v.press_shift_esc());
    until("B 露出来", || ids(&b).is_empty()).await;

    // B 锁屏：遮罩关掉（锁屏界面收不到 Shift+Esc）；锁着时不给开
    a.h.mask(&bid, "B1", true);
    until("B 遮上", || ids(&b) == ["B1"]).await;
    b.v.locked.store(true, Relaxed);
    until("锁屏后露出来", || ids(&b).is_empty() && shown(&a, &bid).is_empty()).await;
    a.h.mask(&bid, "B1", true);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(ids(&b).is_empty());
    b.v.locked.store(false, Relaxed);

    // 系统遮不了：界面上不留「遮着」的假象
    *b.v.mask_fail.lock().unwrap() = Some("oldSystem");
    a.h.mask(&bid, "B1", true);
    tokio::time::sleep(Duration::from_millis(500)).await;
    until("没遮成", || shown(&b, &bid).is_empty() && shown(&a, &bid).is_empty()).await;
}

/// 点击、按键、滚轮夹在移动中间，TCP、UDP、蓝牙三条路一起走：不重、不漏、不乱序，点的位置也对
#[tokio::test(flavor = "multi_thread")]
async fn input_over_three_paths_keeps_order_without_doubling() {
    let a = node("A", tmpdir("lane-a"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("lane-b"), vec![disp("1", 1920, 1080, 1920, 0, 1.0)]).await;
    let (aid, bid) = (a.h.status().id, b.h.status().id);
    introduce(&a, &b);
    pair(&a, &b).await;
    until("互相连上", || online(&a, &bid) && online(&b, &aid)).await;
    a.h.test_bluetooth_link(&b.h, 2);
    until("蓝牙热备用连上", || a.h.devices().iter().any(|d| d.id == bid && d.backup) && b.h.devices().iter().any(|d| d.id == aid && d.backup)).await;
    let ha = a.v.hub().expect("A 的钩子");
    a.v.set_cursor(1919, 500);
    until("A 推到 B", || {
        ha.on_motion(1919, 500, 4.0, 0.0);
        ha.grabbed()
    })
    .await;
    until("B 收到进入", || b.v.log().iter().any(|e| matches!(e, Injected::Move { .. }))).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (x0, y0) = b.v.log().iter().rev().find_map(|e| if let Injected::Move { x, y } = e { Some((*x, *y)) } else { None }).unwrap();
    b.v.clear_log();
    // 每组：走一步，在新位置点一下、滚一格、按一个键
    let n = 60;
    for i in 0..n {
        ha.on_motion(0, 0, 3.0, 0.0);
        ha.on_button(0, true);
        ha.on_button(0, false);
        ha.on_wheel(0, 120 + i);
        ha.on_key(0x04 + (i % 20) as u16, true);
        ha.on_key(0x04 + (i % 20) as u16, false);
        tokio::time::sleep(Duration::from_millis(3)).await;
    }
    until("都到了", || b.v.log().iter().filter(|e| matches!(e, Injected::Key { down: false, .. })).count() == n as usize).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut want = Vec::new();
    for i in 0..n {
        want.push(Injected::Move { x: x0 + 3 * (i + 1), y: y0 });
        want.push(Injected::Button { b: 0, down: true });
        want.push(Injected::Button { b: 0, down: false });
        want.push(Injected::Wheel { dx: 0, dy: 120 + i });
        want.push(Injected::Key { hid: 0x04 + (i % 20) as u16, down: true });
        want.push(Injected::Key { hid: 0x04 + (i % 20) as u16, down: false });
    }
    assert_eq!(b.v.log(), want);
    a.h.shutdown();
    b.h.shutdown();
}

/// 移动反馈：对方光标动了就回；对方忙的时候看得出是它忙，忙太久才轮到的点击不再执行，但松开照做
#[tokio::test(flavor = "multi_thread")]
async fn motion_feedback_tells_a_busy_computer_and_stale_clicks_are_dropped() {
    let a = node("A", tmpdir("fb-a"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("fb-b"), vec![disp("1", 1920, 1080, 1920, 0, 1.0)]).await;
    let (aid, bid) = (a.h.status().id, b.h.status().id);
    introduce(&a, &b);
    pair(&a, &b).await;
    until("互相连上", || online(&a, &bid) && online(&b, &aid)).await;
    let ha = a.v.hub().expect("A 的钩子");
    a.v.set_cursor(1919, 500);
    until("A 推到 B", || {
        ha.on_motion(1919, 500, 4.0, 0.0);
        ha.grabbed()
    })
    .await;
    until("B 收到进入", || b.v.log().iter().any(|e| matches!(e, Injected::Move { .. }))).await;
    ha.on_motion(0, 0, 5.0, 0.0);
    until("有反馈、没有欠着的", || a.h.status().feedback.iter().any(|f| f.name == "B" && f.ms.is_some() && f.moved && f.waiting_ms.is_none())).await;
    assert_eq!(a.h.status().feedback[0].late_busy, 0);
    // 不动就没有「在等」
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(a.h.status().feedback[0].waiting_ms, None);

    ha.on_button(1, true);
    until("右键按下", || b.v.log().contains(&Injected::Button { b: 1, down: true })).await;
    b.v.clear_log();
    b.h.test_stall(Duration::from_millis(2600));
    tokio::time::sleep(Duration::from_millis(100)).await;
    ha.on_motion(0, 0, 5.0, 0.0);
    ha.on_button(0, true);
    ha.on_button(0, false);
    ha.on_button(1, false);
    until("B 忙完，松开右键", || b.v.log().contains(&Injected::Button { b: 1, down: false })).await;
    assert!(!b.v.log().contains(&Injected::Button { b: 0, down: true }), "积压的左键不该再点下去：{:?}", b.v.log());
    until("看得出是 B 忙", || a.h.status().feedback[0].late_busy == 1).await;
    assert_eq!(a.h.status().feedback[0].late_net, 0);
    // 之后正常
    ha.on_button(0, true);
    until("新的点击照常", || b.v.log().contains(&Injected::Button { b: 0, down: true })).await;
    a.h.shutdown();
    b.h.shutdown();
}

/// 12-26 真机：从 True_Dragon 靠近顶部过到 LexZeon，落点在那边算屏角（缩放大、角也大），往回推一直回不来；
/// 靠近底部则完全过不去。屏角只该挡一碰就走的，手一直往外推就得过
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn corners_let_a_steady_push_through() {
    let a = node("A", tmpdir("cna"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node("B", tmpdir("cnb"), vec![disp("1", 1920, 1080, 0, 0, 2.0)]).await;
    pair(&a, &b).await;
    let (aid, bid) = (a.h.status().id, b.h.status().id);
    until("连上", || online(&a, &bid) && online(&b, &aid)).await;
    let hub = a.v.hub().unwrap();
    until("过到 B", || {
        hub.on_motion(1919, 40, 5.0, 0.0);
        hub.grabbed()
    })
    .await;
    until("B 被控", || b.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    // 落点在 B 的角里：碰一下不回来
    hub.on_motion(0, 0, -15.0, 0.0);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(hub.grabbed(), "碰一下角不走");
    // 一直往回推：回得来
    until("从 B 的角推回 A", || {
        hub.on_motion(0, 0, -15.0, 0.0);
        !hub.grabbed()
    })
    .await;
    // 本机的角：碰一下不走，一直推就过去
    a.v.set_cursor(1919, 1070);
    tokio::time::sleep(Duration::from_millis(400)).await;
    hub.on_motion(1919, 1070, 5.0, 0.0);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!hub.grabbed(), "碰一下角不走");
    until("从 A 的角推过去", || {
        hub.on_motion(1919, 1070, 5.0, 0.0);
        hub.grabbed()
    })
    .await;
}
