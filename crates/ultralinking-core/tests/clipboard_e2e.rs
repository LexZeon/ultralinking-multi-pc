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
    dir: std::path::PathBuf,
}

fn disp(w: u32, h: u32) -> Display {
    Display { id: "1".into(), name: "Main".into(), width: w, height: h, x: 0, y: 0, physical_mm: [600, 340], scale: 1.0 }
}

fn tmpdir(tag: &str) -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    std::env::temp_dir().join(format!("ulpc-clip-{tag}-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)))
}

async fn node(name: &str) -> Node {
    node_at(name, tmpdir(name), Memory::default()).await
}

async fn node_at(name: &str, dir: std::path::PathBuf, clip: Memory) -> Node {
    let v = Arc::new(Virtual::with_os(vec![disp(1600, 1000)], "windows"));
    let notes = Arc::new(Mutex::new(Vec::new()));
    let n2 = notes.clone();
    let mut cfg = Config::new(dir.clone(), name.into(), v.clone(), Box::new(move |n| n2.lock().unwrap().push(n)));
    cfg.port = 0;
    cfg.beacon_port = 0;
    cfg.mdns = false;
    cfg.bluetooth = false;
    cfg.clip_board = Some(clip.clone());
    let h = ultralinking_core::start(cfg).await.unwrap();
    Node { h, v, notes, clip, dir }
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
    // 刚过来就往回：要连着推一小会儿（真鼠标本来就是一串小位移）
    until("回到 A", || {
        if hub.grabbed() {
            hub.on_motion(0, 0, -3000.0, 0.0);
        }
        !hub.grabbed()
    })
    .await;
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

fn introduce(a: &Node, b: &Node) {
    let s = b.h.status();
    let d = &b.h.devices()[0];
    a.h.add_peer_address(&s.id, &d.name, &d.os, format!("127.0.0.1:{}", s.port).parse().unwrap());
}

fn txt(s: &str) -> Content {
    Content { text: Some(s.into()), ..Default::default() }
}

/// 在被控的电脑上复制的，不管怎么回来（热键 / 急停、本机鼠标一动、推边）都已经在控制方的剪贴板里
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copy_on_the_controlled_computer_is_home_however_you_come_back() {
    let a = node("A").await;
    let b = node("B").await;
    pair(&a, &b).await;
    let aid = a.h.status().id;
    let hub = a.v.hub().unwrap();

    // ① 急停 / 热键回本机（不经过推边）
    a.clip.copy(txt("from A"));
    until("A 交出键鼠", || {
        hub.on_motion(1599, 500, 4.0, 0.0);
        hub.grabbed()
    })
    .await;
    until("B 被控", || b.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    until("B 拿到 A 的", || b.clip.get() == txt("from A")).await;
    b.clip.copy(txt("copied on B"));
    // 人在 B 上按了复制、过一会儿才回来：这期间就该送到 A
    until("A 已有 B 复制的", || a.clip.get() == txt("copied on B")).await;
    a.h.release();
    until("回到 A", || !hub.grabbed()).await;
    assert_eq!(a.clip.get(), txt("copied on B"));

    // ② 收回之后 B 自己又复制（没人在操作 B）：不送 A，A 的不被改
    tokio::time::sleep(Duration::from_millis(300)).await;
    b.clip.copy(txt("B alone"));
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(a.clip.get(), txt("copied on B"), "没人在操作 B 时，B 的复制不该改 A");

    // ③ 再过去：A 的内容照样送到 B；B 原有的旧内容不会被反送回来
    a.clip.copy(txt("A again"));
    until("A 交出键鼠", || {
        hub.on_motion(1599, 500, 4.0, 0.0);
        hub.grabbed()
    })
    .await;
    until("B 拿到 A 的", || b.clip.get() == txt("A again")).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(a.clip.get(), txt("A again"));
    let seq = b.clip.0.lock().unwrap().0;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(b.clip.0.lock().unwrap().0, seq, "不来回写");
    a.h.release();
    until("回到 A", || !hub.grabbed()).await;
}

/// A | B | C：在 B 上复制，马上推到 C，C 拿到的是 B 复制的，不是 A 原来的
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copy_on_the_middle_computer_reaches_the_next_one() {
    let a = node("A").await;
    let b = node("B").await;
    let c = node("C").await;
    let (aid, bid, cid) = (a.h.status().id, b.h.status().id, c.h.status().id);
    pair(&a, &b).await;
    pair(&a, &c).await;
    introduce(&b, &c);
    for (n, ids) in [(&a, [&bid, &cid]), (&b, [&aid, &cid]), (&c, [&aid, &bid])] {
        until("全部连上", || ids.iter().all(|id| n.h.devices().iter().any(|d| &d.id == *id && d.online))).await;
    }
    a.h.set_layout(serde_json::json!({"version":2,"devices":[{"id":aid,"x":0,"y":0},{"id":bid,"x":1600,"y":0},{"id":cid,"x":3200,"y":0}],"links":{"disabled":[]}}));
    for n in [&b, &c] {
        until("排列同步", || n.h.layout().is_some_and(|l| l["devices"][2]["x"] == 3200)).await;
    }
    a.clip.copy(txt("old on A"));
    let hub = a.v.hub().unwrap();
    until("到 B", || {
        hub.on_motion(1599, 300, 5.0, 0.0);
        hub.grabbed()
    })
    .await;
    until("B 被控", || b.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    until("B 拿到 A 的", || b.clip.get() == txt("old on A")).await;
    // 复制完立刻过去（比 B 自己报变化还快）
    b.clip.copy(Content { text: Some("copied on B".into()), html: Some("<b>copied on B</b>".into()), ..Default::default() });
    hub.on_motion(0, 0, 5000.0, 0.0);
    until("交给 C", || c.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    until("C 拿到 B 复制的", || c.clip.get().text.as_deref() == Some("copied on B")).await;
    assert_eq!(c.clip.get().html.as_deref(), Some("<b>copied on B</b>"));
    until("A 也有", || a.clip.get().text.as_deref() == Some("copied on B")).await;
    // 留一会儿：不会被 A 原来的旧内容盖回去
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(c.clip.get().text.as_deref(), Some("copied on B"));

    // 热键直接跳回 B（不挨着推边）：C 上复制的也带过去
    c.clip.copy(txt("copied on C"));
    a.h.take_control(&bid);
    until("回到 B", || b.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    until("B 拿到 C 复制的", || b.clip.get() == txt("copied on C")).await;
}

/// 总览大图上「操作」那台：剪贴板也跟过去，那台上复制的也回来
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clipboard_follows_operating_in_the_overview() {
    use ultralinking_core::engine::ViewInput;
    let a = node("A").await;
    let b = node("B").await;
    pair(&a, &b).await;
    let (aid, bid) = (a.h.status().id, b.h.status().id);
    a.clip.copy(txt("from A"));
    a.h.view_input(&bid, ViewInput::Point { display: "1".into(), nx: 0.5, ny: 0.5 });
    until("B 被操作", || b.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    until("B 拿到 A 的", || b.clip.get() == txt("from A")).await;
    b.clip.copy(txt("copied on B"));
    until("A 拿到 B 复制的", || a.clip.get() == txt("copied on B")).await;
    a.h.view_input(&bid, ViewInput::End);
}

/// 只有键盘跟过去（键盘跟着最后一次点击走）：在那台上复制的也回到键盘的主人
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copy_where_only_the_keyboard_went_comes_back() {
    let a = node("A").await;
    let b = node("B").await;
    introduce(&a, &b);
    pair(&a, &b).await;
    let aid = a.h.status().id;
    let (ha, hb) = (a.v.hub().unwrap(), b.v.hub().unwrap());
    until("两边的边生效", || !ha.zones().is_empty() && !hb.zones().is_empty()).await;
    b.clip.copy(txt("B before"));
    // A 上用 A 的鼠标点一下：B 的键盘跟到 A
    ha.on_button(0, true);
    ha.on_button(0, false);
    until("B 的键盘跟到 A", || b.h.status().keyboard.as_deref() == Some(aid.as_str())).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(a.clip.get(), Content::default(), "只交键盘时不把 B 的旧内容塞给 A");
    a.clip.copy(txt("copied on A"));
    until("B 拿到", || b.clip.get() == txt("copied on A")).await;
    // B 上点一下：键盘回 B；之后 A 再复制，不送
    hb.on_button(0, true);
    hb.on_button(0, false);
    until("键盘回 B", || b.h.status().keyboard.is_none()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    a.clip.copy(txt("A alone"));
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(b.clip.get(), txt("copied on A"));
}

/// 被操作时复制了大文件：不马上传（可能只在那台上用），人离开那台时再带走
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn big_files_copied_while_controlled_go_when_you_leave() {
    let a = node("A").await;
    let b = node("B").await;
    pair(&a, &b).await;
    let aid = a.h.status().id;
    let hub = a.v.hub().unwrap();
    until("A 交出键鼠", || {
        hub.on_motion(1599, 500, 4.0, 0.0);
        hub.grabbed()
    })
    .await;
    until("B 被控", || b.h.status().controlled_by.as_deref() == Some(aid.as_str())).await;
    // 剪贴板从被操作的那一刻算起，由另一个线程记：机器很忙时会晚几毫秒，人不会这么快就复制
    tokio::time::sleep(Duration::from_millis(300)).await;
    let src = tmpdir("bigsrc");
    std::fs::create_dir_all(&src).unwrap();
    let f = std::fs::File::create(src.join("big.bin")).unwrap();
    f.set_len(70 << 20).unwrap();
    drop(f);
    b.clip.copy(Content { text: Some("big.bin".into()), files: vec![src.join("big.bin")], ..Default::default() });
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert!(a.clip.get().files.is_empty(), "大文件不在被操作时马上传");
    a.h.release();
    until("回到 A", || !hub.grabbed()).await;
    // 调试版加密慢，70MB 要十几秒
    let t = Instant::now();
    while a.clip.get().files.len() != 1 {
        assert!(t.elapsed() < Duration::from_secs(90), "等不到：离开时带走");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(std::fs::metadata(&a.clip.get().files[0]).unwrap().len(), 70 << 20);
    let _ = std::fs::remove_dir_all(&src);
}

/// 复制的大文件还没取完就回来：那台原来的旧剪贴板不能反过来盖掉刚复制的（用户 2026-12-27：
/// 「没有拖动怎么莫名其妙突然显示在传文件」，鼠标过去 0.26 秒就回来，旧的一整份又传了回来）
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_quick_visit_does_not_bring_the_old_clipboard_back() {
    let a = node("A").await;
    let b = node("B").await;
    pair(&a, &b).await;
    let src = tmpdir("quick");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("old.bin"), vec![1u8; 9 << 20]).unwrap();
    std::fs::write(src.join("new.bin"), vec![2u8; 30 << 20]).unwrap();
    let old = Content { files: vec![src.join("old.bin")], ..Default::default() };
    let new = Content { files: vec![src.join("new.bin")], ..Default::default() };
    b.clip.copy(old);
    a.clip.copy(new.clone());
    cross_and_back(&a).await;
    let t = Instant::now();
    while !b.clip.get().files.iter().any(|f| f.ends_with("new.bin")) {
        assert!(t.elapsed() < Duration::from_secs(60), "B 还是取到了新的");
        assert_eq!(a.clip.get(), new, "A 刚复制的被 B 的旧内容盖掉了");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(a.clip.get(), new);
    assert!(!a.notes.lock().unwrap().iter().any(|n| matches!(n, Notice::Transfer { incoming: true, .. })), "A 不该显示在收文件");
    let _ = std::fs::remove_dir_all(&src);
}

/// 同一份复制的文件只传一次：软件重启过、别的程序动过剪贴板（变化计数变了、内容没变）都不再传
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copied_files_that_did_not_change_are_not_sent_again() {
    let a = node("A").await;
    let b = node("B").await;
    pair(&a, &b).await;
    let src = tmpdir("same");
    std::fs::create_dir_all(src.join("wpl")).unwrap();
    std::fs::write(src.join("wpl/1.png"), vec![1u8; 200_000]).unwrap();
    let mine = Content { files: vec![src.join("wpl")], ..Default::default() };
    a.clip.copy(mine.clone());
    cross_and_back(&a).await;
    until("B 收到", || b.clip.get().files.len() == 1).await;
    let got = b.clip.get();

    // 剪贴板历史之类的程序把同样的内容重新放了一次
    b.clip.copy(got.clone());
    a.clip.copy(mine.clone());
    cross_and_back(&a).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(a.clip.get(), mine, "B 把 A 的同一份又传了回来");
    assert_eq!(b.clip.get(), got, "A 又给 B 传了一遍");

    // A 的软件重启过：不记得给过谁了，B 自己认得手里就是这一份
    let (dir, v, clip) = (a.dir.clone(), a.v.clone(), a.clip.clone());
    a.h.shutdown();
    let bid = b.h.status().id;
    until("B 知道 A 走了", || b.h.devices().iter().all(|d| d.id == b.h.status().id || !d.online)).await;
    drop(v);
    let a = node_at("A", dir, clip).await;
    let s = b.h.status();
    a.h.add_peer_address(&bid, "B", "windows", format!("127.0.0.1:{}", s.port).parse().unwrap());
    until("又连上", || a.h.devices().iter().any(|d| d.id == bid && d.online)).await;
    a.h.set_collab(true);
    cross_and_back(&a).await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(b.clip.get(), got, "重启后又传了一遍");
    assert_eq!(a.clip.get(), mine);

    // 真的改过了：照样送
    std::fs::write(src.join("wpl/1.png"), vec![3u8; 200_000]).unwrap();
    a.clip.copy(mine.clone());
    cross_and_back(&a).await;
    until("B 收到改过的", || b.clip.get() != got).await;
    let _ = std::fs::remove_dir_all(&src);
}
