// 真机测试用的 Mac 文本窗口（不需要「自动化」授权）：摆在最右边那块屏的右半边、全高，
// 置顶；里面打的字实时写到 /tmp/ulpc-kbtest.txt。别的电脑的鼠标从右边过来，落点一定在这个窗口里。
// 用法：swift scripts/test/mac-textwin.swift &    关掉：pkill -f mac-textwin.swift
import AppKit

let out = "/tmp/ulpc-kbtest.txt"
final class D: NSObject, NSApplicationDelegate, NSTextViewDelegate {
    var w: NSWindow!
    func applicationDidFinishLaunching(_ n: Notification) {
        let s = NSScreen.screens.max { $0.frame.maxX < $1.frame.maxX }!.frame
        let r = NSRect(x: s.midX, y: s.minY, width: s.width / 2, height: s.height)
        w = NSWindow(contentRect: r, styleMask: [.titled], backing: .buffered, defer: false)
        w.title = "UltraLinking keyboard test"
        w.level = .floating
        let sv = NSTextView.scrollableTextView()
        let tv = sv.documentView as! NSTextView
        tv.font = .systemFont(ofSize: 28)
        tv.delegate = self
        // 中文输入法下打字母只会出候选（不上屏），测不到：这个框只用英文输入
        tv.inputContext?.allowedInputSourceLocales = [NSAllRomanInputSourcesLocaleIdentifier]
        w.contentView = sv
        w.setFrame(r, display: true)
        w.makeKeyAndOrderFront(nil)
        w.makeFirstResponder(tv)
        NSApp.activate(ignoringOtherApps: true)
        try? "".write(toFile: out, atomically: true, encoding: .utf8)
        print("window \(w.frame)")
    }
    func textDidChange(_ n: Notification) {
        let t = (n.object as! NSTextView).string
        try? t.write(toFile: out, atomically: true, encoding: .utf8)
    }
}
let app = NSApplication.shared
app.setActivationPolicy(.regular)
let d = D()
app.delegate = d
app.run()
