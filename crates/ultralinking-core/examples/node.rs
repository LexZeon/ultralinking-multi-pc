//! 真机测试用的无界面节点。和桌面版用同一个核心库、同一套真实键鼠钩子。
//!
//!   cargo run --example node -- selftest            检查本机显示器、光标读写、钩子安装（不动键盘）
//!   cargo run --example node -- run [选项]          跑一个节点，每秒打印一次状态（JSON 行）
//!       --name 名字   --dir 配置目录（默认临时目录下 ulpc-node）
//!       --pair ID     发现这台电脑后发起配对，配对码取 ULTRALINKING_TEST_PAIR_CODE
//!       --peer ID@IP:PORT  手动告诉它对方地址（局域网发现被拦时）
//!       --right-of ID 把本机排在 ID 的右边（写入排列并同步）
//!       --secs N      跑 N 秒后退出
//!   被配对的一方设置 ULTRALINKING_TEST_PAIR_CODE=六位数字（只在调试版生效）。

use std::sync::Arc;
use std::time::{Duration, Instant};
use ultralinking_core::engine::{Config, Notice};
use ultralinking_core::input::{self, Platform};

fn arg(args: &[String], k: &str) -> Option<String> {
    args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned()
}

fn selftest() -> i32 {
    let p = input::native();
    let ds = p.displays();
    println!("{}", serde_json::json!({ "os": p.os(), "displays": ds, "trusted": p.trusted(false) }));
    let mut ok = !ds.is_empty();
    let (x0, y0) = p.cursor();
    // 注入一次移动到主屏中心附近，再读回来
    if let Some(d) = ds.first() {
        let (tx, ty) = (d.x + d.width as i32 / 2 + 7, d.y + d.height as i32 / 2 + 5);
        p.inject_move(tx, ty, 0, 0, 0);
        std::thread::sleep(Duration::from_millis(150));
        let (cx, cy) = p.cursor();
        let hit = (cx - tx).abs() <= 2 && (cy - ty).abs() <= 2;
        println!("{}", serde_json::json!({ "inject_move": { "target": [tx, ty], "got": [cx, cy], "ok": hit } }));
        ok &= hit;
        p.inject_move(x0, y0, 0, 0, 0);
    }
    // 装钩子，确认能收到系统事件（不吞任何事件：没有边，也没交出控制）
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let hub = input::Hub::new(p.clone(), tx);
    let t = Instant::now();
    let r = p.start(hub);
    println!("{}", serde_json::json!({ "hooks": r.as_ref().map(|_| "ok").map_err(|e| e.clone()), "ms": t.elapsed().as_millis() }));
    ok &= r.is_ok();
    println!("{}", serde_json::json!({ "selftest": if ok { "pass" } else { "fail" } }));
    if ok { 0 } else { 1 }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("selftest") {
        std::process::exit(selftest());
    }
    let name = arg(&args, "--name").unwrap_or_else(|| std::env::var("COMPUTERNAME").unwrap_or_else(|_| "node".into()));
    let dir = arg(&args, "--dir").map(Into::into).unwrap_or_else(|| std::env::temp_dir().join("ulpc-node"));
    let secs: u64 = arg(&args, "--secs").and_then(|s| s.parse().ok()).unwrap_or(600);
    let platform: Arc<dyn Platform> = input::native();
    let t0 = Instant::now();
    let notify = Box::new(move |n: Notice| {
        println!("{}", serde_json::json!({ "t": t0.elapsed().as_millis(), "notice": n }));
    });
    let mut cfg = Config::new(dir, name, platform, notify);
    cfg.clipboard = !args.iter().any(|a| a == "--no-clipboard");
    let h = ultralinking_core::start(cfg).await.expect("启动失败");
    let me = h.status().id;
    println!("{}", serde_json::json!({ "me": me, "port": h.status().port, "displays": h.devices()[0].displays }));
    if let Some(p) = arg(&args, "--peer") {
        if let Some((id, addr)) = p.split_once('@') {
            h.add_peer_address(id, id, "", addr.parse().expect("地址"));
        }
    }
    h.set_collab(true);
    let pair = arg(&args, "--pair");
    let right_of = arg(&args, "--right-of");
    let mut paired = false;
    let mut placed = false;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(secs) {
        tokio::time::sleep(Duration::from_millis(500)).await;
        if let Some(p) = &pair {
            if !paired && h.found().iter().any(|f| &f.id == p) && h.status().pairing.is_none() {
                h.pair(p);
                tokio::time::sleep(Duration::from_millis(800)).await;
                if let Ok(c) = std::env::var("ULTRALINKING_TEST_PAIR_CODE") {
                    h.pair_code(&c);
                }
                tokio::time::sleep(Duration::from_millis(800)).await;
                paired = h.devices().iter().any(|d| &d.id == p);
            }
        }
        if let Some(r) = &right_of {
            let ds = h.devices();
            if !placed && ds.iter().any(|d| &d.id == r && d.online) {
                let other = ds.iter().find(|d| &d.id == r).unwrap();
                let w: i64 = other.displays.iter().map(|d| (d.x + d.width as i32) as i64).max().unwrap_or(0);
                let my_left: i64 = ds[0].displays.iter().map(|d| d.x as i64).min().unwrap_or(0);
                h.set_layout(serde_json::json!({ "version": 2, "devices": [
                    { "id": r, "x": 0, "y": 0, "pose": null },
                    { "id": me, "x": w - my_left, "y": 0, "pose": null }
                ], "links": { "disabled": [] } }));
                placed = true;
            }
        }
        if start.elapsed().as_millis() % 1000 < 500 {
            println!("{}", serde_json::json!({ "t": t0.elapsed().as_millis(), "status": h.status(), "devices": h.devices().iter().skip(1).map(|d| serde_json::json!({"id": d.id, "name": d.name, "online": d.online, "rtt": d.rtt_ms, "addr": d.addr})).collect::<Vec<_>>(), "found": h.found() }));
        }
    }
    h.shutdown();
    tokio::time::sleep(Duration::from_millis(300)).await;
}
