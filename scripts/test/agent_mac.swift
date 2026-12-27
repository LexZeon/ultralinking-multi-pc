// 像 AI 助手那样在这台 Mac 上干活：开自己的窗口、点击、打字、滚轮、截图。遮罩开着和没开各跑一遍，结果应该一样。
// 用法：swiftc scripts/test/agent_mac.swift -o agent_mac && ./agent_mac [等几秒，看窗口位置和分辨率变没变] [masked：这一遍应该遮着]
import AppKit
import Carbon

let hold = Double(CommandLine.arguments.dropFirst().first ?? "0") ?? 0
var bad: Int32 = 0
setvbuf(stdout, nil, _IOLBF, 0)
// 卡住也要有个结果
DispatchQueue.global().asyncAfter(deadline: .now() + hold + 60) { print("FAIL 一分钟还没做完"); exit(99) }
func check(_ ok: Bool, _ what: String) {
    print("\(ok ? "ok  " : "FAIL") \(what)")
    if !ok { bad += 1 }
}
final class Probe: NSObject {
    var clicks = 0
    @objc func go() { clicks += 1 }
}
final class Pad: NSView {
    var wheel = 0.0
    var fill = NSColor.green
    override func scrollWheel(with e: NSEvent) { wheel += e.scrollingDeltaY }
    override func draw(_ r: NSRect) { fill.setFill(); bounds.fill() }
}
let app = NSApplication.shared
app.setActivationPolicy(.regular)
app.finishLaunching()
func pump(_ s: Double) {
    let end = Date().addingTimeInterval(s)
    while Date() < end {
        if let e = app.nextEvent(matching: .any, until: Date().addingTimeInterval(0.01), inMode: .default, dequeue: true) { app.sendEvent(e) }
    }
}
let probe = Probe()
let win = NSWindow(contentRect: NSRect(x: 120, y: 200, width: 520, height: 320), styleMask: [.titled], backing: .buffered, defer: false)
let pad = Pad(frame: NSRect(x: 0, y: 0, width: 520, height: 320))
let btn = NSButton(title: "go", target: probe, action: #selector(Probe.go))
btn.frame = NSRect(x: 200, y: 200, width: 120, height: 40)
let box = NSTextField(frame: NSRect(x: 100, y: 120, width: 320, height: 26))
pad.addSubview(btn)
pad.addSubview(box)
win.contentView = pad
win.makeKeyAndOrderFront(nil)
app.activate(ignoringOtherApps: true)
pump(1.5)

let top = NSScreen.screens[0].frame.height
func at(_ v: NSView) -> CGPoint {
    let r = win.convertToScreen(v.convert(v.bounds, to: nil))
    return CGPoint(x: r.midX, y: top - r.midY)
}
let src = CGEventSource(stateID: .combinedSessionState)
func mouse(_ t: CGEventType, _ p: CGPoint) { CGEvent(mouseEventSource: src, mouseType: t, mouseCursorPosition: p, mouseButton: .left)?.post(tap: .cghidEventTap) }
func click(_ v: NSView) {
    let p = at(v)
    mouse(.mouseMoved, p); pump(0.1)
    // 按下后按钮自己等着松开，主线程停在里面：按下和松开从别的线程发
    DispatchQueue.global().async {
        mouse(.leftMouseDown, p)
        usleep(60_000)
        mouse(.leftMouseUp, p)
    }
    pump(0.8)
}
func key(_ k: Int, _ f: CGEventFlags = []) {
    for d in [true, false] {
        let e = CGEvent(keyboardEventSource: src, virtualKey: CGKeyCode(k), keyDown: d)
        e?.flags = f
        e?.post(tap: .cghidEventTap)
        pump(0.04)
    }
}
/// 系统截图里窗口左上角一块的颜色
func shot() -> NSColor? {
    let r = win.convertToScreen(NSRect(x: 10, y: 10, width: 40, height: 40))
    let f = NSTemporaryDirectory() + "agent-mac.png"
    let p = Process()
    p.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
    p.arguments = ["-x", "-R\(Int(r.minX)),\(Int(top - r.maxY)),40,40", f]
    try? p.run()
    p.waitUntilExit()
    return NSBitmapImageRep(data: (try? Data(contentsOf: URL(fileURLWithPath: f))) ?? Data())?.colorAt(x: 20, y: 20)?.usingColorSpace(.deviceRGB)
}
func brief(_ c: NSColor?) -> String { c.map { String(format: "%.2f,%.2f,%.2f", $0.redComponent, $0.greenComponent, $0.blueComponent) } ?? "没截到" }
func layout() -> String { "\(win.frame) \(NSScreen.screens.map { "\($0.frame)" })" }

var gamma = [CGGammaValue](repeating: 9, count: 256), g2 = gamma, g3 = gamma, n: UInt32 = 0
CGGetDisplayTransferByTable(CGMainDisplayID(), 256, &gamma, &g2, &g3, &n)
let dark = (gamma.prefix(Int(n)).max() ?? 1) < 0.001
check(dark == CommandLine.arguments.contains("masked"), "遮罩\(dark ? "在" : "不在")")
click(btn); click(btn)
check(probe.clicks == 2, "点两下按钮，收到 \(probe.clicks) 下")
click(box)
check(win.isKeyWindow && NSWorkspace.shared.frontmostApplication?.processIdentifier == getpid(), "点过之后测试窗口在前台、有焦点")
for k in [kVK_ANSI_H, kVK_ANSI_E, kVK_ANSI_L, kVK_ANSI_L, kVK_ANSI_O] { key(k) }
check((win.fieldEditor(false, for: box)?.string ?? box.stringValue).lowercased() == "hello", "打字：\(win.fieldEditor(false, for: box)?.string ?? box.stringValue)")
let c = CGPoint(x: at(pad).x, y: at(pad).y + 120)
mouse(.mouseMoved, c); pump(0.1)
CGEvent(scrollWheelEvent2Source: src, units: .line, wheelCount: 1, wheel1: 3, wheel2: 0, wheel3: 0)?.post(tap: .cghidEventTap)
pump(0.4)
check(pad.wheel != 0, "滚轮 \(pad.wheel)")
let a = shot()
check((a?.greenComponent ?? 0) > 0.6 && (a?.blueComponent ?? 1) < 0.5, "截图里是测试窗口的绿色（\(brief(a))）")
pad.fill = .blue; pad.needsDisplay = true; pump(0.6)
let b = shot()
check((b?.blueComponent ?? 0) > 0.6 && (b?.greenComponent ?? 1) < 0.5, "窗口变色后截图跟着变（\(brief(b))）")
if hold > 0 {
    let was = layout()
    pump(hold)
    check(was == layout(), "\(Int(hold)) 秒后窗口位置、屏幕和分辨率没变")
    let n = probe.clicks
    click(btn)
    check(probe.clicks == n + 1, "\(Int(hold)) 秒后还点得动")
}
exit(bad)
