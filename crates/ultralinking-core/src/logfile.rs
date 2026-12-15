//! 应用日志写进配置目录里的 ultralinking.log（info 及以上），满 2 MB 换到 ultralinking.1.log。
//! 出了「卡」「两台一起动」这类问题，事后能按时间查到当时交出 / 收回 / 屏变了什么
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

const MAX: u64 = 2 * 1024 * 1024;

struct FileLog {
    path: PathBuf,
    file: Mutex<Option<std::fs::File>>,
}

impl FileLog {
    fn open(&self) -> Option<std::fs::File> {
        std::fs::OpenOptions::new().create(true).append(true).open(&self.path).ok()
    }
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
        let mut g = self.file.lock().unwrap_or_else(|e| e.into_inner());
        if g.as_ref().and_then(|f| f.metadata().ok()).is_some_and(|m| m.len() > MAX) {
            *g = None;
            let _ = std::fs::rename(&self.path, self.path.with_file_name("ultralinking.1.log"));
        }
        if g.is_none() {
            *g = self.open();
        }
        if let Some(f) = g.as_mut() {
            let _ = f.write_all(line.as_bytes());
        }
    }

    fn flush(&self) {}
}

/// 装一次（重复调用不出错）。dir = 配置目录
pub fn init(dir: &std::path::Path) {
    let _ = std::fs::create_dir_all(dir);
    let l = Box::new(FileLog { path: dir.join("ultralinking.log"), file: Mutex::new(None) });
    if log::set_boxed_logger(l).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
        log::info!("—— 启动 v{} ——", env!("CARGO_PKG_VERSION"));
    }
}
