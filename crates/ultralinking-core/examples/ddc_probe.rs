//! 真机诊断：本机能不能读每块屏的输入源（DDC/CI VCP 0x60），每块屏读 5 次，打印 JSON。
//! 不碰正在运行的 UltraLinking，不切输入，只读。`cargo run --release --example ddc_probe`
use std::time::Instant;

fn main() {
    let p = ultralinking_core::input::native();
    let mut out = Vec::new();
    for d in p.displays() {
        let mut reads = Vec::new();
        for _ in 0..5 {
            let t = Instant::now();
            let v = p.ddc_input(&d.id);
            reads.push(serde_json::json!({ "code": v.map(|c| format!("0x{c:02X}")), "ms": t.elapsed().as_millis() as u64 }));
        }
        out.push(serde_json::json!({
            "id": d.id, "name": d.name, "w": d.width, "h": d.height,
            "link": p.monitor_link(&d.id).map(|l| format!("{l:?}")),
            "reads": reads,
        }));
    }
    println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "canRead": p.can_read_input(), "ports": p.monitor_diag(), "displays": out })).unwrap());
}
