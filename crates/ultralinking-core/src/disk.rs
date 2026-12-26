//! 写盘排队：引擎主循环只管把要写的交过来，由单独一个线程按先后写。
//! 电脑忙的时候（磁盘排队、杀毒软件逐个扫描）写一个小文件也可能要几秒，键鼠不能跟着等。
//! 还没写完的内容用 [`pending`] 读得到，所以「写完马上读」和直接写盘一样。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

enum Job {
    /// 整份换掉（[`crate::store::write_file`]）；None = 删掉
    Put(PathBuf, Option<Vec<u8>>),
    /// 在末尾加一行；超过 max 字节先换名成 old
    Append { path: PathBuf, line: String, max: u64, old: PathBuf },
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    /// 正在写的那份（写完才拿掉，期间也读得到）
    now: Option<(PathBuf, Option<Vec<u8>>)>,
    busy: bool,
}

struct Disk {
    q: Mutex<Queue>,
    wake: Condvar,
    idle: Condvar,
}

impl Disk {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.q.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn disk() -> &'static Disk {
    static D: OnceLock<Disk> = OnceLock::new();
    static STARTED: OnceLock<()> = OnceLock::new();
    let d = D.get_or_init(|| Disk { q: Mutex::default(), wake: Condvar::new(), idle: Condvar::new() });
    STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new().name("disk".into()).spawn(move || work(d));
    });
    d
}

fn work(d: &'static Disk) {
    loop {
        let job = {
            let mut q = d.lock();
            loop {
                if let Some(j) = q.jobs.pop_front() {
                    q.busy = true;
                    if let Job::Put(p, b) = &j {
                        q.now = Some((p.clone(), b.clone()));
                    }
                    break j;
                }
                q = d.wake.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        // 这里不能用 log：日志自己也走这个队列，磁盘满了会没完没了
        match job {
            Job::Put(p, Some(b)) => {
                let _ = crate::store::write_file(&p, &b);
            }
            Job::Put(p, None) => {
                let _ = std::fs::remove_file(&p);
            }
            Job::Append { path, line, max, old } => append(&path, &line, max, &old),
        }
        let mut q = d.lock();
        q.busy = false;
        q.now = None;
        if q.jobs.is_empty() {
            d.idle.notify_all();
        }
    }
}

fn append(path: &Path, line: &str, max: u64, old: &Path) {
    use std::io::Write;
    if std::fs::metadata(path).is_ok_and(|m| m.len() > max) {
        let _ = std::fs::rename(path, old);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

fn push(j: Job) {
    let d = disk();
    let mut q = d.lock();
    // 同一个文件还排着旧的一份：只留新的
    if let Job::Put(p, _) = &j {
        q.jobs.retain(|x| !matches!(x, Job::Put(o, _) if o == p));
    }
    q.jobs.push_back(j);
    d.wake.notify_one();
}

/// 整份换掉一个文件
pub fn replace(path: &Path, data: Vec<u8>) {
    push(Job::Put(path.to_owned(), Some(data)));
}

/// 删掉一个文件
pub fn remove(path: &Path) {
    push(Job::Put(path.to_owned(), None));
}

/// 在文件末尾加一行（line 自带换行）；文件超过 max 字节先换名成 old
pub fn append_line(path: &Path, line: String, max: u64, old: &Path) {
    push(Job::Append { path: path.to_owned(), line, max, old: old.to_owned() });
}

/// 还没写完的内容：None = 没有排着的，去读文件；Some(None) = 正要删掉
pub fn pending(path: &Path) -> Option<Option<Vec<u8>>> {
    let q = disk().lock();
    q.jobs
        .iter()
        .find_map(|j| match j {
            Job::Put(p, b) if p == path => Some(b.clone()),
            _ => None,
        })
        .or_else(|| q.now.as_ref().filter(|(p, _)| p == path).map(|(_, b)| b.clone()))
}

/// 读一个文件，包括还在排队的
pub fn read(path: &Path) -> std::io::Result<Vec<u8>> {
    match pending(path) {
        Some(Some(b)) => Ok(b),
        Some(None) => Err(std::io::ErrorKind::NotFound.into()),
        None => std::fs::read(path),
    }
}

/// 等排着的都写完，最多等这么久。程序退出、收日志之前用
pub fn flush(max: Duration) -> bool {
    let d = disk();
    let end = Instant::now() + max;
    let mut q = d.lock();
    while q.busy || !q.jobs.is_empty() {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        q = d.idle.wait_timeout(q, left).unwrap_or_else(|e| e.into_inner()).0;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_is_still_queued_and_keeps_order() {
        let d = std::env::temp_dir().join(format!("ulpc-disk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let (f, l) = (d.join("a.json"), d.join("l.log"));
        for i in 0..200 {
            replace(&f, i.to_string().into_bytes());
            assert_eq!(read(&f).unwrap(), i.to_string().into_bytes(), "写完马上读要读到刚写的");
            append_line(&l, format!("{i}\n"), 1 << 20, &d.join("l.old"));
        }
        assert!(flush(Duration::from_secs(20)));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "199");
        let want: String = (0..200).map(|i| format!("{i}\n")).collect();
        assert_eq!(std::fs::read_to_string(&l).unwrap(), want);
        // 删掉也按先后
        remove(&f);
        assert!(read(&f).is_err());
        assert!(flush(Duration::from_secs(20)));
        assert!(!f.exists());
        // 超过上限换名
        append_line(&l, "x\n".into(), 10, &d.join("l.old"));
        assert!(flush(Duration::from_secs(20)));
        assert_eq!(std::fs::read_to_string(&l).unwrap(), "x\n");
        assert_eq!(std::fs::read_to_string(d.join("l.old")).unwrap(), want);
        let _ = std::fs::remove_dir_all(&d);
    }
}
