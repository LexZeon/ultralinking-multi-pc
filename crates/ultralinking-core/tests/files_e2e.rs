//! 端到端：拖放传文件。两台「电脑」走真实的 TCP + Noise（键鼠连接和另开的数据连接），系统拖放用虚拟平台模拟。

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ultralinking_core::engine::{Config, Handle, Notice};
use ultralinking_core::geometry::Display;
use ultralinking_core::input::virt::{Injected, Virtual};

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

fn tmpdir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("ulpc-test-{tag}-{}-{}", std::process::id(), Instant::now().elapsed().as_nanos()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

async fn until<F: FnMut() -> bool>(what: &str, mut f: F) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(8), "等不到：{what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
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


fn dropped(n: &Node) -> Option<(Vec<std::path::PathBuf>, i32, i32)> {
    n.v.log().into_iter().find_map(|e| match e {
        Injected::Dropped { paths, x, y } => Some((paths, x, y)),
        _ => None,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn drag_a_file_across_the_edge_and_onto_the_overview() {
    let a = node("A", tmpdir("fa"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node_os("B", tmpdir("fb"), vec![disp("1", 1512, 982, 0, 0, 1.0)], "macos").await;
    let bid = b.h.status().id;
    pair(&a, &b).await;
    until("A 连上 B", || online(&a, &bid)).await;
    until("排列同步", || b.h.layout().is_some_and(|l| l["devices"].as_array().is_some_and(|d| d.len() == 2))).await;

    // A 上的测试文件（3 MB，传输要一小会儿：松手时可能还没传完）
    let files = a.dir.join("test-files");
    std::fs::create_dir_all(&files).unwrap();
    let body: Vec<u8> = (0..3_000_000u32).map(|i| (i % 253) as u8).collect();
    let f = files.join("report.bin");
    std::fs::write(&f, &body).unwrap();

    // —— 拖过屏边：A 上按住左键、系统在拖这个文件，光标推过右边 ——
    let hub = a.v.hub().expect("A 的钩子");
    hub.on_button(0, true);
    *a.v.dragging.lock().unwrap() = Some(vec![f.clone()]);
    // 按下左键会让 B 的键盘跟到 A 来（键盘跟着点击走）：等它安定，就像人从按下到拖到屏边总要一会儿
    tokio::time::sleep(Duration::from_millis(300)).await;
    until("A 的边生效", || {
        hub.on_motion(1919, 500, 4.0, 0.0);
        hub.grabbed()
    })
    .await;
    until("B 在光标下发起了拖放（左键按下）", || b.v.log().contains(&Injected::Button { b: 0, down: true })).await;
    hub.on_motion(0, 0, 40.0, 30.0);
    // 松手：物理左键交给 B（不还给 A），B 等文件到齐后在松手处放下
    hub.on_button(0, false);
    until("B 放下了文件", || dropped(&b).is_some()).await;
    let (paths, _, _) = dropped(&b).unwrap();
    assert_eq!(paths.len(), 1);
    assert!(paths[0].starts_with(&b.dir), "放下的是 B 收件夹里的副本：{paths:?}");
    assert_eq!(paths[0].file_name().unwrap(), "report.bin");
    assert_eq!(std::fs::read(&paths[0]).unwrap(), body, "内容完整");
    until("B 提示已放下", || b.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::Transfer { state: ultralinking_core::files::State::Dropped, incoming: true, .. }))).await;

    // 回到 A
    hub.on_motion(0, 0, -5000.0, 0.0);
    until("回到 A", || !hub.grabbed()).await;
    b.v.clear_log();

    // —— 总览：把文件拖到 B 的画面上 (0.5, 0.25) 处 ——
    let g = files.join("photo.jpg");
    std::fs::write(&g, b"jpeg bytes").unwrap();
    let r = a.h.drop_files(&bid, "1", 0.5, 0.25, vec![g.clone()]).await.unwrap();
    assert_eq!(r["ok"], true, "{r}");
    until("B 在那个位置放下", || dropped(&b).is_some()).await;
    let (paths, x, y) = dropped(&b).unwrap();
    assert_eq!((x, y), (756, 245));
    assert_eq!(std::fs::read(&paths[0]).unwrap(), b"jpeg bytes");
    until("A 收到「已放下」", || a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::Transfer { state: ultralinking_core::files::State::Dropped, incoming: false, .. }))).await;

    // 名字也能用；不存在的文件给出错误
    let r = a.h.drop_files("B", "1", 0.1, 0.1, vec![files.join("nope.txt")]).await.unwrap();
    assert_eq!(r["ok"], false);
}

use ultralinking_core::files::State;

/// 最近一次「正在接收」的提示
fn last_incoming(n: &Node) -> Option<(State, String)> {
    n.notes.lock().unwrap().iter().rev().find_map(|n| match n {
        Notice::Transfer { state, reason, incoming: true, .. } => Some((*state, reason.clone())),
        _ => None,
    })
}

fn ended(n: &Node) -> bool {
    last_incoming(n).is_some_and(|(s, _)| matches!(s, State::Dropped | State::Cancelled | State::Failed))
}

/// A（插着鼠标）把一个大文件拖过右边到 B，传到一半（还没传完）
async fn half_way(tag: &str) -> (Node, Node) {
    let a = node("A", tmpdir(&format!("{tag}a")), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node_os("B", tmpdir(&format!("{tag}b")), vec![disp("1", 1512, 982, 0, 0, 1.0)], "macos").await;
    let bid = b.h.status().id;
    pair(&a, &b).await;
    until("A 连上 B", || online(&a, &bid)).await;
    until("排列同步", || b.h.layout().is_some_and(|l| l["devices"].as_array().is_some_and(|d| d.len() == 2))).await;
    let f = a.dir.join("big.bin");
    std::fs::File::create(&f).unwrap().set_len(4 << 30).unwrap(); // 稀疏文件，不占盘；大到测试期间传不完
    let hub = a.v.hub().expect("A 的钩子");
    hub.on_button(0, true);
    *a.v.dragging.lock().unwrap() = Some(vec![f]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    until("A 的边生效", || {
        hub.on_motion(1919, 500, 4.0, 0.0);
        hub.grabbed()
    })
    .await;
    until("B 开始收", || matches!(last_incoming(&b), Some((State::Receiving, _)))).await;
    until("B 按下了左键", || b.v.log().contains(&Injected::Button { b: 0, down: true })).await;
    (a, b)
}

fn clean(nodes: [&Node; 2]) {
    for n in nodes {
        n.h.shutdown();
        let _ = std::fs::remove_dir_all(&n.dir);
    }
}

/// 传到一半又把文件拖走：B 的进度提示要收掉（以前停在「正在接收 0 B」一直不走）
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dragging_the_file_away_again_closes_the_progress() {
    let (a, b) = half_way("away").await;
    let hub = a.v.hub().unwrap();
    until("拖回了 A", || {
        hub.on_motion(0, 0, -400.0, 0.0);
        !hub.grabbed()
    })
    .await;
    until("B 的提示收掉了", || ended(&b)).await;
    assert_eq!(last_incoming(&b).unwrap(), (State::Cancelled, "gone".into()));
    clean([&a, &b]);
}

/// 传到一半来源那台没了（崩溃、关机）：不把半截文件放下去，提示说清楚并结束
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn losing_the_source_mid_way_ends_the_drag_without_dropping() {
    let (a, b) = half_way("lost").await;
    // 连接突然断掉，来不及说「放开了」（正常退出会先说）
    b.h.test_drop_main(&a.h.status().id);
    until("B 知道断了", || ended(&b)).await;
    assert_eq!(last_incoming(&b).unwrap(), (State::Failed, "offline".into()));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(dropped(&b).is_none(), "半截文件不能放下去");
    assert_eq!(last_incoming(&b).unwrap().0, State::Failed);
    clean([&a, &b]);
}

/// 界面 / 命令行取消：左键放开、提示结束
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_after_letting_go_releases_the_button_and_closes_the_progress() {
    let (a, b) = half_way("cancel").await;
    a.v.hub().unwrap().on_button(0, false);
    until("B 等着放下", || last_incoming(&b).is_some_and(|(s, r)| s == State::Receiving && r == "waitDrop")).await;
    let id = b.notes.lock().unwrap().iter().find_map(|n| if let Notice::Transfer { id, .. } = n { Some(*id) } else { None }).unwrap();
    b.h.cancel_transfer(id);
    until("提示结束", || last_incoming(&b).is_some_and(|(s, _)| s == State::Cancelled)).await;
    until("左键放开", || b.v.log().contains(&Injected::Button { b: 0, down: false })).await;
    assert!(dropped(&b).is_none(), "取消了就不能放下去");
    clean([&a, &b]);
}

/// 拖出去、马上又拖回来、再放下：等于在本机拖了一下，放下的是原文件（不是副本），而且按本机拖放处理（不只许复制）；
/// 中途那台什么都没落下，左键也放开了，再拖一次照样认得
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_dragged_out_and_back_is_the_original_again() {
    let a = node("A", tmpdir("backa"), vec![disp("1", 1920, 1080, 0, 0, 1.0)]).await;
    let b = node_os("B", tmpdir("backb"), vec![disp("1", 1512, 982, 0, 0, 1.0)], "macos").await;
    let bid = b.h.status().id;
    pair(&a, &b).await;
    until("A 连上 B", || online(&a, &bid)).await;
    until("排列同步", || b.h.layout().is_some_and(|l| l["devices"].as_array().is_some_and(|d| d.len() == 2))).await;
    let f = a.dir.join("note.txt");
    std::fs::write(&f, b"hello").unwrap();
    let hub = a.v.hub().unwrap();
    for round in 0..3 {
        a.v.clear_log();
        b.v.clear_log();
        hub.on_button(0, true);
        *a.v.dragging.lock().unwrap() = Some(vec![f.clone()]);
        tokio::time::sleep(Duration::from_millis(300)).await;
        until("去 B", || {
            hub.on_motion(1919, 500, 4.0, 0.0);
            hub.grabbed()
        })
        .await;
        until("B 按下了左键", || b.v.log().contains(&Injected::Button { b: 0, down: true })).await;
        until("回 A", || {
            hub.on_motion(0, 0, -400.0, 0.0);
            !hub.grabbed()
        })
        .await;
        until("B 放开了左键", || b.v.log().contains(&Injected::Button { b: 0, down: false })).await;
        assert!(dropped(&b).is_none(), "第 {round} 次：B 那边不该落下东西");
        until("A 又拖着它", || a.v.log().contains(&Injected::Button { b: 0, down: true })).await;
        assert!(a.v.native_drag.load(std::sync::atomic::Ordering::SeqCst), "本机自己的文件按本机拖放处理");
        // 真鼠标松开：先被拦下，由引擎放
        hub.on_button(0, false);
        until("A 放下了", || dropped(&a).is_some()).await;
        assert_eq!(dropped(&a).unwrap().0, vec![f.clone()], "放下的是原文件");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    clean([&a, &b]);
}
