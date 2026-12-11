// 真机测试：在 Mac 上发「像真人一样」的点击和按键（不带 UltraLinking 标记，事件 tap 当成本机真键鼠）。
// 用法：swift scripts/test/mac-input.swift click <x> <y> | type <小写字母> | cmdq | input [id]
// 需要运行它的终端有「辅助功能」权限，否则事件会被系统丢掉（脚本会打印 trusted=false）。
import ApplicationServices
import Carbon
import Foundation

let a = CommandLine.arguments
print("trusted=\(AXIsProcessTrusted())")
let src = CGEventSource(stateID: .hidSystemState)
func sleepMs(_ ms: UInt32) { usleep(ms * 1000) }
if a.count >= 4, a[1] == "click", let x = Double(a[2]), let y = Double(a[3]) {
    let p = CGPoint(x: x, y: y)
    CGEvent(mouseEventSource: src, mouseType: .mouseMoved, mouseCursorPosition: p, mouseButton: .left)?.post(tap: .cghidEventTap)
    sleepMs(80)
    CGEvent(mouseEventSource: src, mouseType: .leftMouseDown, mouseCursorPosition: p, mouseButton: .left)?.post(tap: .cghidEventTap)
    sleepMs(40)
    CGEvent(mouseEventSource: src, mouseType: .leftMouseUp, mouseCursorPosition: p, mouseButton: .left)?.post(tap: .cghidEventTap)
    sleepMs(200)
    print("clicked \(x),\(y)")
} else if a.count >= 3, a[1] == "type" {
    // macOS 虚拟键码（US 布局）
    let codes: [Character: CGKeyCode] = ["a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9, "b": 11, "q": 12, "w": 13, "e": 14, "r": 15, "y": 16, "t": 17, "o": 31, "u": 32, "i": 34, "p": 35, "l": 37, "j": 38, "k": 40, "n": 45, "m": 46]
    for ch in a[2] {
        guard let k = codes[ch] else { continue }
        CGEvent(keyboardEventSource: src, virtualKey: k, keyDown: true)?.post(tap: .cghidEventTap)
        sleepMs(30)
        CGEvent(keyboardEventSource: src, virtualKey: k, keyDown: false)?.post(tap: .cghidEventTap)
        sleepMs(30)
    }
    sleepMs(300)
    print("typed \(a[2])")
} else if a.count >= 2, a[1] == "cmdq" {
    // ⌘Q：退出最前面的应用（只用来关我们自己的测试窗口，先 click 进它）
    let q = CGEvent(keyboardEventSource: src, virtualKey: 12, keyDown: true)!
    q.flags = .maskCommand
    q.post(tap: .cghidEventTap)
    sleepMs(30)
    let u = CGEvent(keyboardEventSource: src, virtualKey: 12, keyDown: false)!
    u.flags = .maskCommand
    u.post(tap: .cghidEventTap)
    sleepMs(300)
    print("sent cmd+q")
} else if a.count >= 2, a[1] == "input" {
    // input：打印当前输入源 id；input <id>：切到那个输入源（测试前切 com.apple.keylayout.ABC，测完切回原来的）
    let cur = TISCopyCurrentKeyboardInputSource().takeRetainedValue()
    let id = Unmanaged<CFString>.fromOpaque(TISGetInputSourceProperty(cur, kTISPropertyInputSourceID)).takeUnretainedValue() as String
    print("current \(id)")
    if a.count >= 3 {
        let f = [kTISPropertyInputSourceID as String: a[2]] as CFDictionary
        if let list = TISCreateInputSourceList(f, false)?.takeRetainedValue() as? [TISInputSource], let src = list.first {
            print("select \(a[2]) -> \(TISSelectInputSource(src))")
        } else {
            print("no input source \(a[2])")
        }
    }
} else {
    print("usage: click <x> <y> | type <letters>")
}
