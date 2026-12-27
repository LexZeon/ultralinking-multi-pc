//! 遮罩开着时把背光压到最低，关掉时还回原来的亮度。
//!
//! 遮罩只是让画面变黑，LCD 的背光还亮着，关了灯看是一片微光。亮度是显示器自己的设置，不经过画面，所以截图不变。
//! 外接屏走 DDC/CI（VCP 0x10），笔记本内屏走系统的亮度接口；读不到亮度的屏不动，只盖黑。
//! 不让显示器待机（VCP 0xD6）：有的显示器一待机，电脑就当它拔掉了，窗口会全挪走。
//!
//! 原来的亮度先存盘再压低。程序被强杀、断电，下次启动时还回去；显示器暂时够不着（切到了别的电脑）就隔一会儿再试。
//! 同一块屏接着两台电脑时两台都会来压：读到已经是 0 的那台什么都不记，不会把 0 当成原来的亮度。

use crate::input::Platform;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

const FILE: &str = "mask-backlight.json";

/// 压低过、还没还回去的一块屏
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Saved {
    id: String,
    /// 型号名：重启后屏的 id 可能换了，按名字也能找回来
    name: String,
    level: u16,
}

enum Ask {
    Want(Vec<String>),
    /// 程序要退出：还完回一声
    Quit(Sender<()>),
}

/// 引擎拿着的把手。慢的读写都在自己的线程里
#[derive(Default)]
pub(crate) struct Backlight(Option<Sender<Ask>>);

impl Backlight {
    /// 上次没还完的（程序被强杀过）马上接着还
    pub fn new(p: &Arc<dyn Platform>, dir: &Path) -> Backlight {
        let mut b = Backlight::default();
        if dir.join(FILE).exists() {
            b.start(p, dir);
        }
        b
    }

    fn start(&mut self, p: &Arc<dyn Platform>, dir: &Path) {
        let (tx, rx) = mpsc::channel();
        let mut w = Worker { p: p.clone(), file: dir.join(FILE), saved: load(&dir.join(FILE)), want: Vec::new(), tried: Vec::new() };
        if std::thread::Builder::new().name("ulpc-backlight".into()).spawn(move || w.run(rx)).is_ok() {
            self.0 = Some(tx);
        }
    }

    pub fn want(&mut self, p: &Arc<dyn Platform>, dir: &Path, ids: &[String]) {
        if self.0.is_none() {
            if ids.is_empty() {
                return;
            }
            self.start(p, dir);
        }
        if let Some(tx) = &self.0 {
            let _ = tx.send(Ask::Want(ids.to_vec()));
        }
    }

    /// 程序退出前：最多等 2 秒，还不完的下次启动再还
    pub fn quit(&mut self) {
        if let Some(tx) = self.0.take() {
            let (done, rx) = mpsc::channel();
            if tx.send(Ask::Quit(done)).is_ok() {
                let _ = rx.recv_timeout(Duration::from_secs(2));
            }
        }
    }
}

fn load(f: &Path) -> Vec<Saved> {
    std::fs::read(f).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

struct Worker {
    p: Arc<dyn Platform>,
    file: PathBuf,
    saved: Vec<Saved>,
    want: Vec<String>,
    /// 这一次遮罩里已经看过的屏（不能调的、本来就是 0 的不反复问）
    tried: Vec<String>,
}

impl Worker {
    fn run(&mut self, rx: mpsc::Receiver<Ask>) {
        self.put_back(true);
        let mut n = 0u32;
        loop {
            let owed = self.saved.iter().any(|s| !self.want.contains(&s.id));
            // 还没还完：1、2、4… 秒，最长半分钟试一次
            let wait = if owed { Duration::from_secs(1 << n.min(5)).min(Duration::from_secs(30)) } else { Duration::from_secs(3600) };
            match rx.recv_timeout(wait) {
                Ok(Ask::Want(ids)) => {
                    n = 0;
                    self.want = ids;
                    // 连着来的只照最新的做
                    let mut quit = None;
                    for a in rx.try_iter() {
                        match a {
                            Ask::Want(ids) => self.want = ids,
                            Ask::Quit(d) => quit = Some(d),
                        }
                    }
                    if let Some(d) = quit {
                        return self.last(d);
                    }
                    self.put_back(false);
                    self.dim();
                }
                Ok(Ask::Quit(d)) => return self.last(d),
                Err(RecvTimeoutError::Timeout) => {
                    n += 1;
                    self.put_back(true);
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn last(&mut self, done: Sender<()>) {
        self.want.clear();
        self.put_back(false);
        let _ = done.send(());
    }

    /// 写盘成功才算数：没记下原来的亮度就不压
    fn store(&self) -> bool {
        if self.saved.is_empty() {
            return std::fs::remove_file(&self.file).is_ok();
        }
        let tmp = self.file.with_extension("tmp");
        serde_json::to_vec(&self.saved).is_ok_and(|b| std::fs::write(&tmp, b).is_ok()) && std::fs::rename(&tmp, &self.file).is_ok()
    }

    fn dim(&mut self) {
        self.tried.retain(|id| self.want.contains(id));
        for id in self.want.clone() {
            if self.tried.contains(&id) {
                continue;
            }
            self.tried.push(id.clone());
            // 刚关又开、上次还没还完：原来的亮度照旧记着
            if self.saved.iter().any(|s| s.id == id) {
                self.p.set_backlight(&id, 0);
                continue;
            }
            match self.p.backlight(&id) {
                None => log::info!("遮罩：{id} 读不到亮度，只盖黑"),
                Some(0) => {}
                Some(level) => {
                    let name = self.p.displays().into_iter().find(|d| d.id == id).map(|d| d.name).unwrap_or_default();
                    self.saved.push(Saved { id: id.clone(), name, level });
                    if !self.store() {
                        self.saved.pop();
                        log::warn!("遮罩：{id} 原来的亮度存不下来，不压背光");
                        continue;
                    }
                    let ok = self.p.set_backlight(&id, 0);
                    log::info!("遮罩：{id} 背光 {level} → 0{}", if ok { "" } else { "（没写进去）" });
                }
            }
        }
    }

    /// look = 先看现在是不是还黑着：隔了一阵子，人可能已经自己调亮了，那就不动
    fn put_back(&mut self, look: bool) {
        let owed: Vec<Saved> = self.saved.iter().filter(|s| !self.want.contains(&s.id)).cloned().collect();
        if owed.is_empty() {
            return;
        }
        let ds = self.p.displays();
        for s in owed {
            let same = |d: &&crate::geometry::Display| d.name == s.name;
            let Some(d) = ds.iter().find(|d| d.id == s.id && d.name == s.name).or_else(|| ds.iter().find(same)) else { continue };
            if !(look && self.p.backlight(&d.id).is_some_and(|v| v != 0)) {
                self.p.set_backlight(&d.id, s.level);
                // 读得回来、不再是 0 才算还了
                if self.p.backlight(&d.id).is_none_or(|v| v == 0) {
                    continue;
                }
                log::info!("遮罩：{} 背光还回 {}", d.id, s.level);
            }
            self.saved.retain(|x| *x != s);
            self.store();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Display;
    use crate::input::virt::Virtual;

    fn disp(id: &str, name: &str) -> Display {
        Display { id: id.into(), name: name.into(), width: 1920, height: 1080, x: 0, y: 0, physical_mm: [600, 340], scale: 1.0 }
    }
    fn until(what: &str, f: impl Fn() -> bool) {
        for _ in 0..500 {
            if f() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("等不到：{what}");
    }

    #[test]
    fn dims_with_the_mask_and_always_gives_the_level_back() {
        let dir = std::env::temp_dir().join(format!("ulpc-backlight-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let v = Arc::new(Virtual::new(vec![disp("1", "甲"), disp("2", "乙"), disp("3", "丙")]));
        let p: Arc<dyn Platform> = v.clone();
        let set = |id: &str, l: u16| v.lights.lock().unwrap().insert(id.into(), l);
        let get = |id: &str| v.lights.lock().unwrap().get(id).copied();
        set("1", 80);
        set("2", 0); // 另一台电脑已经压低了，或者本来就是 0
        let ids = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();

        let mut b = Backlight::new(&p, &dir);
        assert!(b.0.is_none());
        b.want(&p, &dir, &ids(&["1", "2", "3"]));
        until("压低", || get("1") == Some(0) && dir.join(FILE).exists());
        b.want(&p, &dir, &[]);
        until("还回", || get("1") == Some(80) && !dir.join(FILE).exists());
        assert_eq!((get("2"), get("3")), (Some(0), None));

        // 关掉时够不着：一直记着，够得着了再还；中间又遮上也不会把 0 记成原来的
        b.want(&p, &dir, &ids(&["1"]));
        until("压低", || get("1") == Some(0));
        v.lights.lock().unwrap().remove("1");
        b.want(&p, &dir, &[]);
        std::thread::sleep(Duration::from_millis(200));
        assert!(dir.join(FILE).exists());
        b.want(&p, &dir, &ids(&["1"]));
        std::thread::sleep(Duration::from_millis(100));
        set("1", 0);
        b.want(&p, &dir, &[]);
        until("还回", || get("1") == Some(80));

        // 被强杀：下次启动还回去，屏的 id 换了按名字找；人自己调亮过的不动
        b.want(&p, &dir, &ids(&["1"]));
        until("压低", || get("1") == Some(0));
        let left = std::fs::read(dir.join(FILE)).unwrap();
        b.quit();
        assert_eq!(get("1"), Some(80));
        std::fs::write(dir.join(FILE), &left).unwrap();
        *v.displays.lock().unwrap() = vec![disp("2", "乙"), disp("9", "甲")];
        v.lights.lock().unwrap().clear();
        set("9", 0);
        let mut b = Backlight::new(&p, &dir);
        until("启动后还回", || get("9") == Some(80) && !dir.join(FILE).exists());
        b.quit();
        std::fs::write(dir.join(FILE), &left).unwrap();
        set("9", 40);
        let _b = Backlight::new(&p, &dir);
        until("不动", || !dir.join(FILE).exists());
        assert_eq!(get("9"), Some(40));
    }
}
