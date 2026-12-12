//! 真机测试：切一块屏的输入源（DDC/CI VCP 0x60 写），隔一会儿再切回去，期间每 0.5 秒读一次。
//! `cargo run --release --example ddc_switch -- <屏名片段> <编码> [秒数 <编码2> [秒数]]`
//! 例：`-- AW2726 0x11 15 0x0F 15`（切到 HDMI-1，15 秒后切回 DP）
use std::time::{Duration, Instant};

fn code(s: &str) -> u16 {
    let s = s.trim_start_matches("0x").trim_start_matches("0X");
    u16::from_str_radix(s, 16).expect("编码要写成十六进制，如 0x11")
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    assert!(a.len() >= 2, "用法：<屏名片段> <编码> [秒数 <编码2> [秒数]]");
    let p = ultralinking_core::input::native();
    let d = p.displays().into_iter().find(|d| d.name.to_lowercase().contains(&a[0].to_lowercase())).expect("找不到这块屏");
    let t0 = Instant::now();
    let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis();
    let watch = |secs: f64| {
        let end = Instant::now() + Duration::from_secs_f64(secs);
        while Instant::now() < end {
            let c = p.ddc_input(&d.id);
            println!("{{\"t\":{},\"since\":{},\"read\":{}}}", now(), t0.elapsed().as_millis(), c.map_or("null".into(), |c| format!("\"0x{c:04X}\"")));
            std::thread::sleep(Duration::from_millis(500));
        }
    };
    println!("{{\"display\":\"{}\",\"name\":\"{}\",\"before\":{:?}}}", d.id, d.name, p.ddc_input(&d.id));
    let mut i = 1;
    while i < a.len() {
        let c = code(&a[i]);
        let ok = p.ddc_set_input(&d.id, c);
        println!("{{\"t\":{},\"set\":\"0x{c:02X}\",\"ok\":{ok}}}", now());
        let secs = a.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(10.0);
        watch(secs);
        i += 2;
    }
}
