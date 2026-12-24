//! 通读程序时查到的问题，各留一个测试：慢慢输配对码、忘掉有蓝牙备用的电脑、超大消息、断线重连后的剪贴板。

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ultralinking_core::clipboard::{Content, Memory};
use ultralinking_core::engine::{Config, Handle, Notice};
use ultralinking_core::geometry::Display;
use ultralinking_core::input::virt::Virtual;

struct Node {
    h: Handle,
    v: Arc<Virtual>,
    cb: Memory,
    notes: Arc<Mutex<Vec<Notice>>>,
}

async fn node_at(name: &str, dir: std::path::PathBuf) -> Node {
    let d = Display { id: "1".into(), name: "1".into(), width: 1920, height: 1080, x: 0, y: 0, physical_mm: [600, 340], scale: 1.0 };
    let v = Arc::new(Virtual::with_os(vec![d], "windows"));
    let notes = Arc::new(Mutex::new(Vec::new()));
    let n2 = notes.clone();
    let cb = Memory::default();
    let mut cfg = Config::new(dir, name.into(), v.clone(), Box::new(move |n| n2.lock().unwrap().push(n)));
    cfg.port = 0;
    cfg.beacon_port = 0;
    cfg.mdns = false;
    cfg.bluetooth = false;
    cfg.clip_board = Some(cb.clone());
    let h = ultralinking_core::start(cfg).await.unwrap();
    Node { h, v, cb, notes }
}

fn dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("ul-robust-{name}-{}-{:?}", std::process::id(), std::thread::current().id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

async fn node(name: &str) -> Node {
    node_at(name, dir(name)).await
}

async fn until<F: FnMut() -> bool>(what: &str, mut f: F) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(12), "等不到：{what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn id(n: &Node) -> String {
    n.h.status().id
}

fn online(n: &Node, id: &str) -> bool {
    n.h.devices().iter().any(|d| d.id == id && d.online)
}

fn introduce(a: &Node, b: &Node) {
    let s = b.h.status();
    let addr: SocketAddr = format!("127.0.0.1:{}", s.port).parse().unwrap();
    a.h.add_peer_address(&s.id, &b.h.devices()[0].name, "windows", addr);
}

/// typing：看到码之后过多久才输进去
async fn pair(a: &Node, b: &Node, typing: Duration) {
    introduce(a, b);
    let bid = id(b);
    until("发现", || a.h.found().iter().any(|f| f.id == bid)).await;
    a.h.pair(&bid);
    let mut code = None;
    until("显示配对码", || {
        code = b.notes.lock().unwrap().iter().find_map(|n| if let Notice::PairCode { code, .. } = n { Some(code.clone()) } else { None });
        code.is_some()
    })
    .await;
    until("等输入", || a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::PairWaiting { .. }))).await;
    tokio::time::sleep(typing).await;
    a.h.pair_code(&code.unwrap());
    for n in [a, b] {
        until("配对完成", || n.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::PairDone { ok: true, .. }))).await;
    }
    until("都连上", || online(a, &bid) && online(b, &id(a))).await;
    until("协同开了", || a.h.status().input && b.h.status().input).await;
}

/// 人走到另一台前看码、再走回来输，要好几秒：这期间连接不能被当成断线
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pairing_waits_for_a_slow_typist() {
    let (a, b) = (node("slow-a").await, node("slow-b").await);
    pair(&a, &b, Duration::from_secs(7)).await;
}

/// 忘掉一台电脑：局域网和蓝牙备用都要断，不能从备用顶上来继续连着、继续能操控
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forgetting_drops_the_bluetooth_backup_too() {
    let (a, b) = (node("forget-a").await, node("forget-b").await);
    pair(&a, &b, Duration::ZERO).await;
    let (aid, bid) = (id(&a), id(&b));
    a.h.test_bluetooth_link(&b.h, 2);
    until("蓝牙备用连上", || b.h.devices().iter().any(|d| d.id == aid && d.backup) && a.h.devices().iter().any(|d| d.id == bid && d.backup)).await;
    a.h.forget(&bid);
    until("A 的列表里没有 B 了", || !a.h.devices().iter().any(|d| d.id == bid)).await;
    // B 还记着 A，但 A 不该再和它连着
    until("B 看到 A 离线", || !online(&b, &aid)).await;
    // B 去接管 A：不该成功
    b.h.take_control(&aid);
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(a.h.status().controlled_by, None, "忘掉的电脑还能操控本机");
    assert!(!online(&b, &aid));
}

/// 一条消息超过上限：丢掉这一条，连接不能断
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_oversized_message_does_not_drop_the_connection() {
    let (a, b) = (node("big-a").await, node("big-b").await);
    pair(&a, &b, Duration::ZERO).await;
    let bid = id(&b);
    a.notes.lock().unwrap().clear();
    a.h.set_pref("junk", serde_json::json!("x".repeat(9 << 20)));
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(2) {
        assert!(online(&a, &bid), "连接被一条太大的消息弄断了");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    a.h.set_pref("junk", serde_json::json!(1));
    a.h.set_pref("lang", serde_json::json!("en"));
    until("后面的消息照常到", || b.h.prefs()["lang"] == "en").await;
}

/// 助手截图时那台掉线了：截图失败，但不能留下「还在看它的屏」，不然它重连后一直发没人要的画面、亮着「正被看」
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_screenshot_leaves_nothing_being_watched() {
    use ultralinking_core::agent::Level;
    use ultralinking_core::engine::AgentCmd;
    let a = node("shot-a").await;
    let bdir = dir("shot-b");
    let b = node_at("shot-b", bdir.clone()).await;
    pair(&a, &b, Duration::ZERO).await;
    let bid = id(&b);
    a.h.agent(AgentCmd::Allow { dev: "all".into(), level: Level::View, hours: None, by: "test".into() }).await.unwrap();
    // 引擎里先登记截图再断开：同一批命令
    let shot = a.h.agent(AgentCmd::Shot { dev: bid.clone(), display: None, zoom: None });
    b.h.shutdown();
    let r = shot.await.unwrap();
    assert_eq!(r["ok"], false, "{r}");
    until("B 离线", || !online(&a, &bid)).await;
    let b = node_at("shot-b", bdir).await;
    introduce(&a, &b);
    until("B 回来", || online(&a, &bid)).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let watched = b.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::Watched { names } if !names.is_empty()));
    assert!(!watched, "没人看，B 却显示正被看");
}
