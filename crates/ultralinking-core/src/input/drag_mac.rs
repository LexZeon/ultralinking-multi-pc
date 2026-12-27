//! Mac 上拖放传文件的两件事（AppKit，窗口只能在主线程建）：
//!
//! - 认出拖放（drag_probe）：系统拖放会把拖着的东西写进「拖放剪贴板」。左键按下时记下它的改动计数，
//!   光标拖着东西离开屏边时计数变了 = 正在拖放，读出文件。然后在光标下放一个几乎透明、不接收拖放的小窗口，
//!   在它上面放开左键：这次拖放安全结束（文件滑回原处），不会被放进光标下面的文件夹或程序里。
//! - 发起（drag_source）：在光标下放一个小窗口，左键按在它上面时用 beginDraggingSession 发起一次真正的系统拖放，
//!   拖着收件夹里的文件（只许复制）。松手落在哪、交给哪个程序，全由系统决定。

use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSDragOperation, NSDraggingContext, NSDraggingItem, NSDraggingSession, NSDraggingSource, NSEvent, NSPanel, NSPasteboard, NSPasteboardNameDrag, NSPasteboardTypeFileURL, NSResponder,
    NSView, NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{NSArray, NSObject, NSPoint, NSRect, NSSize, NSString, NSURL};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

const SIZE: f64 = 48.0;
/// 拖放剪贴板的「基准」改动计数：最近一次左键松开后（或第一次按下时）记下的。
/// 不在按下时记：有的程序一按下就开始拖放（不等鼠标移动），后台线程读到的已经是拖放之后的计数
static DOWN_COUNT: AtomicIsize = AtomicIsize::new(isize::MIN);
static GEN: AtomicU64 = AtomicU64::new(0);

fn drag_pb() -> Retained<NSPasteboard> {
    unsafe { NSPasteboard::pasteboardWithName(NSPasteboardNameDrag) }
}

/// 左键按下/松开（真鼠标或注入的）：在后台记下拖放剪贴板的改动计数（不在钩子线程里做跨进程调用）。
/// 松开时记作下一次拖放的基准；还没有基准时，按下也记一次
pub fn note_left(down: bool) {
    if down && DOWN_COUNT.load(Ordering::Acquire) != isize::MIN {
        return;
    }
    std::thread::spawn(|| {
        let n = drag_pb().changeCount();
        DOWN_COUNT.store(n, Ordering::Release);
    });
}

/// 左键按下以来拖放剪贴板变过 = 正在系统拖放（跨进程查一次，只在光标顶到屏边时用）
pub fn drag_in_progress() -> bool {
    let before = DOWN_COUNT.load(Ordering::Acquire);
    before != isize::MIN && drag_pb().changeCount() != before
}

fn dragging_files() -> Option<Vec<PathBuf>> {
    let pb = drag_pb();
    let before = DOWN_COUNT.load(Ordering::Acquire);
    if before == isize::MIN || pb.changeCount() == before {
        return None;
    }
    let mut out = Vec::new();
    if let Some(items) = pb.pasteboardItems() {
        for it in items.iter() {
            let Some(s) = (unsafe { it.stringForType(NSPasteboardTypeFileURL) }) else { continue };
            let Some(url) = NSURL::URLWithString(&s) else { continue };
            // 文件引用形式的地址（file:///.file/id=…）先换成路径形式
            let url = url.filePathURL().unwrap_or(url);
            if let Some(p) = url.path() {
                out.push(PathBuf::from(p.to_string()));
            }
        }
    }
    Some(out)
}

/// CG 坐标（主屏左上原点）换成 Cocoa 坐标（主屏左下原点）
fn flip_y(y: f64) -> f64 {
    super::macos::main_height() - y
}

fn panel(mtm: MainThreadMarker, x: i32, y: i32) -> Retained<NSPanel> {
    let rect = NSRect::new(NSPoint::new(x as f64 - SIZE / 2.0, flip_y(y as f64) - SIZE / 2.0), NSSize::new(SIZE, SIZE));
    let p = NSPanel::initWithContentRect_styleMask_backing_defer(
        mtm.alloc(),
        rect,
        NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
        NSBackingStoreType::Buffered,
        false,
    );
    unsafe {
        p.setReleasedWhenClosed(false);
        p.setLevel(101); // 弹出菜单那一层：盖在普通窗口和全屏程序上面
        p.setOpaque(false);
        p.setHasShadow(false);
        // 几乎透明但不是全透明：全透明的地方鼠标会穿过去
        p.setBackgroundColor(Some(&NSColor::colorWithWhite_alpha(0.0, 0.02)));
        p.setIgnoresMouseEvents(false);
    }
    p
}

fn on_main<R: Send + 'static>(f: impl FnOnce(MainThreadMarker) -> R + Send + 'static, wait: Duration) -> Option<R> {
    if let Some(mtm) = MainThreadMarker::new() {
        return Some(f(mtm));
    }
    let (tx, rx) = mpsc::channel();
    dispatch2::DispatchQueue::main().exec_async(move || {
        let _ = tx.send(f(MainThreadMarker::new().unwrap()));
    });
    rx.recv_timeout(wait).ok()
}

// —— 挡板 ——

thread_local! {
    static SHIELD: RefCell<Option<Retained<NSPanel>>> = const { RefCell::new(None) };
}

/// 正在拖放就读出文件、在挡板上结束这次拖放。post(kind, x, y)：注入鼠标事件（0 拖动 1 松开）
pub fn probe(x: i32, y: i32, post: &dyn Fn(u8, i32, i32)) -> Option<Vec<PathBuf>> {
    let Some(files) = dragging_files() else {
        super::drag_note(format!("macProbe: no drag (base {} now {})", DOWN_COUNT.load(Ordering::Acquire), drag_pb().changeCount()));
        return None;
    };
    let shown = release_on_shield(x, y, post);
    super::drag_note(format!("macProbe: {} files, {}", files.len(), if shown { format!("released on shield at {x},{y}") } else { "shield not shown (main thread busy)".into() }));
    Some(files)
}

/// 在光标下放挡板，在它上面放开左键。主线程太忙、挡板没放出来返回 false（左键没动）
pub fn release_on_shield(x: i32, y: i32, post: &dyn Fn(u8, i32, i32)) -> bool {
    let shown = on_main(
        move |mtm| {
            let p = panel(mtm, x, y);
            p.orderFrontRegardless();
            SHIELD.with(|s| {
                if let Some(old) = s.borrow_mut().replace(p) {
                    old.close();
                }
            });
        },
        Duration::from_millis(400),
    );
    if shown.is_none() {
        return false;
    }
    // 让系统的拖放发现光标下换成了挡板，再在上面松开
    post(0, x + 2, y);
    std::thread::sleep(Duration::from_millis(30));
    post(0, x, y);
    std::thread::sleep(Duration::from_millis(30));
    post(1, x, y);
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(600));
        dispatch2::DispatchQueue::main().exec_async(|| {
            SHIELD.with(|s| {
                if let Some(p) = s.borrow_mut().take() {
                    p.close();
                }
            });
        });
    });
    true
}

// —— 发起 ——

pub struct SourceIvars {
    paths: Vec<PathBuf>,
    native: bool,
    done: Cell<Option<Box<dyn FnOnce(bool) + Send>>>,
    started: Cell<bool>,
    gen: u64,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ULPCDragSourceView"]
    #[ivars = SourceIvars]
    struct SourceView;

    impl SourceView {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _e: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if self.ivars().started.replace(true) {
                return;
            }
            let ws = NSWorkspace::sharedWorkspace();
            let mut items = Vec::new();
            for (i, p) in self.ivars().paths.iter().enumerate() {
                let url = NSURL::fileURLWithPath(&NSString::from_str(&p.to_string_lossy()));
                let item = NSDraggingItem::initWithPasteboardWriter(self.mtm().alloc::<NSDraggingItem>(), ProtocolObject::from_ref(&*url));
                let icon = ws.iconForFile(&NSString::from_str(&p.to_string_lossy()));
                let off = (i as f64) * 6.0;
                unsafe { item.setDraggingFrame_contents(NSRect::new(NSPoint::new(off, off), NSSize::new(SIZE, SIZE)), Some(&icon)) };
                items.push(item);
            }
            let arr = NSArray::from_retained_slice(&items);
            // 系统可能不肯开始（按下后左键马上又松开了，比如光标刚进来就被推走），这时返回空。
            // 绑定库把空当成不可能、直接 panic，整个软件就退出了；所以自己发消息，空就当这次拖放取消
            let source: &ProtocolObject<dyn NSDraggingSource> = ProtocolObject::from_ref(self);
            let session: Option<Retained<NSDraggingSession>> = unsafe { msg_send![self, beginDraggingSessionWithItems: &*arr, event: event, source: source] };
            if session.is_none() {
                log::warn!("系统没有开始拖放（左键已经松开了？），当作取消");
                super::drag_note("macSource: system refused to start the drag");
                // 等这次事件处理完再收窗口（收的就是正在处理事件的这个）
                let gen = self.ivars().gen;
                dispatch2::DispatchQueue::main().exec_async(move || finish(gen));
            }
            // 窗口别挡在光标下面（拖放开始后它就没用了）
            if let Some(w) = self.window() {
                w.orderOut(None);
            }
        }
    }

    unsafe impl NSObjectProtocol for SourceView {}

    unsafe impl NSDraggingSource for SourceView {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn op_mask(&self, _s: &NSDraggingSession, _c: NSDraggingContext) -> NSDragOperation {
            if self.ivars().native {
                // 本机自己的文件：和在本机直接拖一样，放回原文件夹就是没动，不会多出一份
                NSDragOperation::Copy | NSDragOperation::Move | NSDragOperation::Link | NSDragOperation::Generic
            } else {
                NSDragOperation::Copy
            }
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn ended(&self, _s: &NSDraggingSession, _p: NSPoint, op: NSDragOperation) {
            if let Some(done) = self.ivars().done.take() {
                done(op != NSDragOperation::None);
            }
            finish(self.ivars().gen);
        }
    }
);

thread_local! {
    static SOURCE: RefCell<Option<(u64, Retained<NSPanel>, Retained<SourceView>)>> = const { RefCell::new(None) };
}

fn finish(gen: u64) {
    SOURCE.with(|s| {
        let mut s = s.borrow_mut();
        if s.as_ref().is_some_and(|x| x.0 == gen) {
            let (_, p, v) = s.take().unwrap();
            if let Some(done) = v.ivars().done.take() {
                done(false);
            }
            p.close();
        }
    });
}

/// 小窗口还在等左键按下来：收掉，不再开始。返回 false = 已经开始了（或没有、主线程没空）
pub fn stop_waiting() -> bool {
    on_main(
        |_| {
            // started 一并当作「不许再开始」：按下可能还在事件队列里
            let gen = SOURCE.with(|s| s.borrow().as_ref().filter(|x| !x.2.ivars().started.replace(true)).map(|x| x.0));
            if let Some(g) = gen {
                finish(g);
            }
            gen.is_some()
        },
        Duration::from_millis(400),
    )
    .unwrap_or(false)
}

pub fn source(paths: Vec<PathBuf>, x: i32, y: i32, native: bool, done: Box<dyn FnOnce(bool) + Send>) -> bool {
    let gen = GEN.fetch_add(1, Ordering::Relaxed) + 1;
    let ok = on_main(
        move |mtm| {
            let p = panel(mtm, x, y);
            let this = mtm.alloc::<SourceView>().set_ivars(SourceIvars { paths, native, done: Cell::new(Some(done)), started: Cell::new(false), gen });
            let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(SIZE, SIZE));
            let v: Retained<SourceView> = unsafe { msg_send![super(this), initWithFrame: frame] };
            p.setContentView(Some(&v));
            p.orderFrontRegardless();
            SOURCE.with(|s| {
                if let Some((_, op, ov)) = s.borrow_mut().replace((gen, p, v)) {
                    if let Some(done) = ov.ivars().done.take() {
                        done(false);
                    }
                    op.close();
                }
            });
            true
        },
        Duration::from_millis(800),
    )
    .unwrap_or(false);
    if ok {
        // 窗口刚 orderFront，窗口服务器还没把它放到屏幕上：马上按下的话点会穿过去落到下面的窗口
        std::thread::sleep(Duration::from_millis(60));
        // 左键一直没按下来：5 秒后收掉（拖放开始了就不管，结束时自己收）
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(5));
            dispatch2::DispatchQueue::main().exec_async(move || {
                let started = SOURCE.with(|s| s.borrow().as_ref().is_some_and(|x| x.0 == gen && x.2.ivars().started.get()));
                if !started {
                    finish(gen);
                }
            });
        });
    }
    ok
}
