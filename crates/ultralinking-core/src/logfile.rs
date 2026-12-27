//! 应用日志写进配置目录里的 ultralinking.log（info 及以上），满 2 MB 换到 ultralinking.1.log。
//! 出了「卡」「两台一起动」这类问题，事后能按时间查到当时交出 / 收回 / 屏变了什么
//! 写的时候交给写盘线程：电脑忙时磁盘可能要等几秒，写日志的人（键鼠主循环、钩子）不能跟着等
use std::path::PathBuf;

const MAX: u64 = 2 * 1024 * 1024;

struct FileLog {
    path: PathBuf,
    old: PathBuf,
}

impl log::Log for FileLog {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Info && !m.target().starts_with("mdns") && !m.target().starts_with("bluest")
    }

    fn log(&self, r: &log::Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        let line = format!("{ms} {} {} {}\n", r.level(), r.target(), r.args());
        crate::disk::append_line(&self.path, line, MAX, &self.old);
    }

    fn flush(&self) {
        crate::disk::flush(std::time::Duration::from_secs(2));
    }
}

/// 装一次（重复调用不出错）。dir = 配置目录
pub fn init(dir: &std::path::Path) {
    let _ = std::fs::create_dir_all(dir);
    let l = Box::new(FileLog { path: dir.join("ultralinking.log"), old: dir.join("ultralinking.1.log") });
    if log::set_boxed_logger(l).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
        log::info!("—— 启动 v{} ——", env!("CARGO_PKG_VERSION"));
    }
}

/// 软件要正常退出了：记下原因。日志末尾没有这一行，才是崩了或被强行结束
pub fn leaving(why: &str) {
    log::info!("软件退出：{why}");
}
