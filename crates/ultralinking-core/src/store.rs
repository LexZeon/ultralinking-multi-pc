//! 本机身份和「登录过的电脑」，存在配置目录里。
//!   identity.json  本机长期密钥（私钥只在本机）
//!   peers.json     配对过的电脑：公钥、名字、系统、上次见到的屏和地址
//!   layout.json    排列（面板也读写这个文件）

use crate::geometry::Display;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Serialize, Deserialize, Clone)]
pub struct Identity {
    pub private: String,
    pub public: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PeerRecord {
    pub id: String,
    pub name: String,
    pub os: String,
    pub public: String,
    #[serde(default)]
    pub displays: Vec<Display>,
    /// 上次连上时的地址，发现服务没响应时也能直接连
    #[serde(default)]
    pub addrs: Vec<String>,
    #[serde(default)]
    pub paired_at: u64,
    /// 上次断开（或最后一次确认在线）的时间，毫秒；0 = 不知道
    #[serde(default)]
    pub last_seen: u64,
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

/// 设备 id = 公钥 SHA-256 的前 8 字节（16 位十六进制）。换不了钥匙就冒充不了 id。
pub fn device_id(public: &[u8]) -> String {
    hex(&Sha256::digest(public)[..8])
}

pub struct Store {
    pub dir: PathBuf,
}

impl Store {
    pub fn new(dir: PathBuf) -> Store {
        let _ = fs::create_dir_all(&dir);
        Store { dir }
    }

    fn read<T: for<'de> Deserialize<'de>>(&self, name: &str) -> Option<T> {
        read_json(&self.dir.join(name))
    }

    fn write<T: Serialize>(&self, name: &str, v: &T) -> std::io::Result<()> {
        write_file(&self.dir.join(name), serde_json::to_string_pretty(v).unwrap().as_bytes())
    }

    /// 交给写盘线程（引擎主循环里用）
    fn queue<T: Serialize>(&self, name: &str, v: &T) {
        crate::disk::replace(&self.dir.join(name), serde_json::to_vec_pretty(v).unwrap_or_default());
    }

    /// 读取本机身份；没有就生成一把新的
    pub fn identity(&self) -> (Vec<u8>, Vec<u8>) {
        if let Some(id) = self.read::<Identity>("identity.json") {
            if let (Some(p), Some(q)) = (unhex(&id.private), unhex(&id.public)) {
                if crate::net::public_of(&p).ok().as_deref() == Some(&q[..]) {
                    // 老版本没留备份：补上（文件里已经是好的才补）
                    let path = self.dir.join("identity.json");
                    let bak = bak_of(&path);
                    if !bak.exists() && parses(&path) && fs::copy(&path, &bak).is_ok() {
                        restrict(&bak);
                    }
                    return (p, q);
                }
            }
        }
        let path = self.dir.join("identity.json");
        if path.exists() {
            // 走到这里 = 文件在、但读不出来，备份也没有。换新钥匙等于所有电脑都要重新配对：旧文件留一份，好查也好救
            log::warn!("本机身份文件读不出来，换一把新的（要重新配对）；旧文件另存为 identity.bad.json");
            let bad = self.dir.join("identity.bad.json");
            let _ = fs::copy(&path, &bad);
            restrict(&bad);
        }
        let (p, q) = crate::net::generate_keypair();
        let _ = self.write("identity.json", &Identity { private: hex(&p), public: hex(&q) });
        restrict(&path);
        // 身份只写这一次：马上落盘，并留一份备份
        if let Ok(f) = fs::OpenOptions::new().write(true).open(&path) {
            let _ = f.sync_all();
        }
        let bak = bak_of(&path);
        if fs::copy(&path, &bak).is_ok() {
            restrict(&bak);
        }
        (p, q)
    }

    pub fn peers(&self) -> Vec<PeerRecord> {
        self.read("peers.json").unwrap_or_default()
    }

    pub fn save_peers(&self, peers: &[PeerRecord]) {
        self.queue("peers.json", &peers);
    }

    pub fn layout(&self) -> Option<serde_json::Value> {
        self.read("layout.json")
    }

    pub fn save_layout(&self, v: &serde_json::Value) {
        self.queue("layout.json", v);
    }
}

fn bak_of(path: &Path) -> PathBuf {
    let mut n = path.as_os_str().to_owned();
    n.push(".bak");
    PathBuf::from(n)
}

/// 上一份存了多久以后才拿它当备份：这么久了系统肯定已经把它写到盘上
const BAK_AFTER: Duration = Duration::from_secs(60);

/// 先写临时文件再改名，程序写到一半退出，原文件还是完整的。
/// 断电时刚写的内容可能还没到盘上（文件变成空的或全是 0），所以把上一份早就落盘的留作 .bak，[`read_json`] 读坏了就用它。
/// 引擎主循环里不直接用它，走 [`crate::disk`] 排队
pub fn write_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, data)?;
    let settled = fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|e| e > BAK_AFTER);
    // 坏的不能顶掉好的备份
    if settled && parses(path) {
        let _ = fs::rename(path, bak_of(path));
    }
    fs::rename(tmp, path)
}

fn parses(path: &Path) -> bool {
    fs::read(path).is_ok_and(|b| serde_json::from_slice::<serde::de::IgnoredAny>(&b).is_ok())
}

/// 读一份 JSON；文件坏了、或者正好停在两次改名之间，就用上一份
pub fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    let get = |p: &Path| crate::disk::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok());
    if let Some(v) = get(path) {
        return Some(v);
    }
    let v = get(&bak_of(path));
    if v.is_some() {
        log::warn!("{} 读不出来，用上一份备份", path.display());
    }
    v
}

/// 私钥文件只让自己读
fn restrict(_p: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(_p, fs::Permissions::from_mode(0o600));
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ul-store-{n}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn age(p: &Path) {
        let t = std::time::SystemTime::now() - Duration::from_secs(3600);
        fs::OpenOptions::new().write(true).open(p).unwrap().set_modified(t).unwrap();
    }

    #[test]
    fn power_cut_does_not_lose_the_pairing() {
        let s = Store::new(dir("cut"));
        let me = s.identity();
        let rec = |id: &str| PeerRecord { id: id.into(), name: id.into(), os: "macos".into(), public: "00".into(), displays: vec![], addrs: vec![], paired_at: 1, last_seen: 0 };
        let written = || assert!(crate::disk::flush(Duration::from_secs(10)));
        s.save_peers(&[rec("a")]);
        written();
        age(&s.dir.join("peers.json"));
        s.save_peers(&[rec("a"), rec("b")]);
        written();
        // 断电：刚写的变成一片 0
        fs::write(s.dir.join("peers.json"), [0u8; 200]).unwrap();
        fs::write(s.dir.join("identity.json"), [0u8; 200]).unwrap();
        assert_eq!(s.peers(), vec![rec("a")], "上一份还在");
        assert_eq!(s.identity(), me, "身份不能换，换了所有电脑都要重新配对");
        // 坏文件很旧了再写：不能把它当成备份
        age(&s.dir.join("peers.json"));
        s.save_peers(&[rec("c")]);
        written();
        fs::write(s.dir.join("peers.json"), b"").unwrap();
        assert_eq!(s.peers(), vec![rec("a")]);
        let _ = fs::remove_dir_all(&s.dir);
    }

    #[test]
    fn existing_identity_gets_a_backup() {
        let s = Store::new(dir("bak"));
        let me = s.identity();
        fs::remove_file(bak_of(&s.dir.join("identity.json"))).unwrap(); // 老版本留下的：没有备份
        assert_eq!(s.identity(), me);
        fs::write(s.dir.join("identity.json"), b"").unwrap();
        assert_eq!(s.identity(), me);
        let _ = fs::remove_dir_all(&s.dir);
    }
}
