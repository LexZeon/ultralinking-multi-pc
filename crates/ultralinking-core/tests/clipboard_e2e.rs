//! 端到端：剪贴板带图片 / HTML / RTF / 文件跟着键鼠过去；跨电脑截屏放进本机剪贴板。
//! 两台「电脑」在同一进程里，走真实的 TCP + Noise 和文件数据连接，剪贴板用内存里的。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ultralinking_core::clipboard::{self, Content, Memory};
use ultralinking_core::engine::{Config, Handle, Notice};
use ultralinking_core::geometry::Display;
use ultralinking_core::input::virt::Virtual;

struct Node {
    h: Handle,
    v: Arc<Virtual>,
    notes: Arc<Mutex<Vec<Notice>>>,
    clip: Memory,
}

fn disp(w: u32, h: u32) -> Display {
    Display { id: "1".into(), name: "Main".into(), width: w, height: h, x: 0, y: 0, physical_mm: [600, 340], scale: 1.0 }
}

fn tmpdir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("ulpc-clip-{tag}-{}-{}", std::process::id(), Instant::now().elapsed().as_nanos()))
}

async fn node(name: &str) -> Node {
    let v = Arc::new(Virtual::with_os(vec![disp(1600, 1000)], "windows"));
    let notes = Arc::new(Mutex::new(Vec::new()));
    let n2 = notes.clone();
    let mut cfg = Config::new(tmpdir(name), name.into(), v.clone(), Box::new(move |n| n2.lock().unwrap().push(n)));
    cfg.port = 0;
    cfg.beacon_port = 0;
    cfg.mdns = false;
    cfg.bluetooth = false;
    let clip = Memory::default();
    cfg.clip_board = Some(clip.clone());
    let h = ultralinking_core::start(cfg).await.unwrap();
    Node { h, v, notes, clip }
}

async fn until<F: FnMut() -> bool>(what: &str, mut f: F) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(10), "等不到：{what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn pair(a: &Node, b: &Node) {
    let s = b.h.status();
    let d = &b.h.devices()[0];
    a.h.add_peer_address(&s.id, &d.name, &d.os, format!("127.0.0.1:{}", s.port).parse().unwrap());
    until("A 发现 B", || a.h.found().iter().any(|f| f.id == s.id)).await;
    a.h.pair(&s.id);
    let mut code = None;
    until("配对码", || {
        code = b.notes.lock().unwrap().iter().find_map(|n| if let Notice::PairCode { code, .. } = n { Some(code.clone()) } else { None });
        code.is_some()
    })
    .await;
    until("A 等输入", || a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::PairWaiting { .. }))).await;
    a.h.pair_code(&code.unwrap());
    let aid = a.h.status().id;
    until("连上", || a.h.devices().iter().any(|d| d.id == s.id && d.online) && b.h.devices().iter().any(|d| d.id == aid && d.online)).await;
}

/// A 的光标推过右边到 B（剪贴板就在这一刻送过去）；再推回来
async fn cross_and_back(a: &Node) {
    let hub = a.v.hub().expect("A 的钩子");
    until("A 交出键鼠", || {
        hub.on_motion(1599, 500, 4.0, 0.0);
        hub.grabbed()
    })
    .await;
    hub.on_motion(0, 0, -3000.0, 0.0);
    until("回到 A", || !hub.grabbed()).await;
}

fn noisy_png(w: u32, h: u32) -> Vec<u8> {
    // 不好压缩的图，PNG 也有几百 KB：要走数据连接
    let mut x: u32 = 12345;
    let px: Vec<u8> = (0..w * h * 4)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect();
    clipboard::encode_png(&px, w, h, false, false).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rich_clipboard_follows_the_mouse() {
    let a = node("A").await;
    let b = node("B").await;
    pair(&a, &b).await;

    // —— 小的：文字 + HTML + RTF + 小图，都在一条消息里 ——
    let small = Content { text: Some("你好 bold".into()), html: Some("<b>你好</b> bold".into()), rtf: Some("{\\rtf1 hello}".into()), png: Some(noisy_png(8, 8)), files: vec![] };
    a.clip.copy(small.clone());
    cross_and_back(&a).await;
    until("B 收到带格式的内容", || b.clip.get() == small).await;

    // —— 大图：走数据连接取，取完一次放进剪贴板 ——
    let big = Content { text: None, html: Some("<img src=x>".into()), png: Some(noisy_png(400, 400)), ..Default::default() };
    assert!(big.png.as_ref().unwrap().len() > 300_000);
    a.clip.copy(big.clone());
    cross_and_back(&a).await;
    until("B 收到大图", || b.clip.get() == big).await;

    // 没变的内容不重复发；B 收到的内容走回 A 时也不会被当成新的再发回来
    let seq = b.clip.0.lock().unwrap().0;
    cross_and_back(&a).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(b.clip.0.lock().unwrap().0, seq, "同样的内容又写了一次");

    // —— 复制的文件：B 取完后剪贴板里是 B 上的文件，内容一样 ——
    let src = tmpdir("src");
    std::fs::create_dir_all(src.join("Folder")).unwrap();
    std::fs::write(src.join("Folder/a.txt"), b"hello").unwrap();
    std::fs::write(src.join("one.bin"), vec![7u8; 1_000_000]).unwrap();
    a.clip.copy(Content { text: Some("Folder\none.bin".into()), files: vec![src.join("Folder"), src.join("one.bin")], ..Default::default() });
    cross_and_back(&a).await;
    until("B 收到文件", || b.clip.get().files.len() == 2).await;
    let got = b.clip.get();
    assert!(got.files[0].ends_with("Folder") && got.files[1].ends_with("one.bin"), "{:?}", got.files);
    assert_eq!(std::fs::read(got.files[0].join("a.txt")).unwrap(), b"hello");
    assert_eq!(std::fs::read(&got.files[1]).unwrap().len(), 1_000_000);
    assert_ne!(got.files[1], src.join("one.bin"), "是 B 自己的副本");

    let _ = std::fs::remove_dir_all(&src);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn screenshot_of_another_computer_lands_on_this_clipboard() {
    let a = node("A").await;
    let b = node("B").await;
    pair(&a, &b).await;
    let bid = b.h.status().id;

    let out = tmpdir("shot").with_extension("png");
    let v = tokio::time::timeout(Duration::from_secs(15), a.h.shot_to_clipboard(&bid, None, Some(out.clone()), false)).await.unwrap().unwrap();
    assert_eq!(v["ok"], true, "{v}");
    // 测试截屏（Synthetic）最大 1920×1200，这块屏是 1600×1000：全分辨率
    assert_eq!((v["width"].as_u64(), v["height"].as_u64()), (Some(1600), Some(1000)), "{v}");
    let png = a.clip.get().png.expect("A 的剪贴板里有图");
    assert_eq!(clipboard::png_size(&png), Some((1600, 1000)));
    assert_eq!(std::fs::read(&out).unwrap(), png, "另存的就是这张");
    assert!(a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::Shot { ok: true, .. })));

    // 本机也行（用名字）
    let v = a.h.shot_to_clipboard("A", None, None, false).await.unwrap();
    assert_eq!(v["ok"], true, "{v}");

    // 不认识的电脑
    let v = a.h.shot_to_clipboard("nobody", None, None, false).await.unwrap();
    assert_eq!(v["error"], "unknownComputer");

    // 助手来要（经控制接口）：没给「看」的授权就不行
    let v = a.h.shot_to_clipboard(&bid, None, None, true).await.unwrap();
    assert_eq!(v["error"], "notAllowed", "{v}");

    // B 关了协同：拒绝
    b.h.set_collab(false);
    until("A 也关了", || !a.h.status().collab).await;
    let v = a.h.shot_to_clipboard(&bid, None, None, false).await.unwrap();
    assert_eq!(v["error"], "collabOff", "{v}");
    let _ = std::fs::remove_file(&out);
}
