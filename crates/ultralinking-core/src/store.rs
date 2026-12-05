//! 本机身份和「登录过的电脑」，存在配置目录里。
//!   identity.json  本机长期密钥（私钥只在本机）
//!   peers.json     配对过的电脑：公钥、名字、系统、上次见到的屏和地址
//!   layout.json    排列（面板也读写这个文件）

use crate::geometry::Display;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};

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
        let s = fs::read_to_string(self.dir.join(name)).ok()?;
        serde_json::from_str(&s).ok()
    }

    /// 先写临时文件再改名，写到一半断电也不会坏
    fn write<T: Serialize>(&self, name: &str, v: &T) -> std::io::Result<()> {
        let tmp = self.dir.join(format!("{name}.tmp"));
        fs::write(&tmp, serde_json::to_string_pretty(v).unwrap())?;
        fs::rename(tmp, self.dir.join(name))
    }

    /// 读取本机身份；没有就生成一把新的
    pub fn identity(&self) -> (Vec<u8>, Vec<u8>) {
        if let Some(id) = self.read::<Identity>("identity.json") {
            if let (Some(p), Some(q)) = (unhex(&id.private), unhex(&id.public)) {
                if crate::net::public_of(&p).ok().as_deref() == Some(&q[..]) {
                    return (p, q);
                }
            }
        }
        let (p, q) = crate::net::generate_keypair();
        let _ = self.write("identity.json", &Identity { private: hex(&p), public: hex(&q) });
        restrict(&self.dir.join("identity.json"));
        (p, q)
    }

    pub fn peers(&self) -> Vec<PeerRecord> {
        self.read("peers.json").unwrap_or_default()
    }

    pub fn save_peers(&self, peers: &[PeerRecord]) {
        let _ = self.write("peers.json", &peers);
    }

    pub fn layout(&self) -> Option<serde_json::Value> {
        self.read("layout.json")
    }

    pub fn save_layout(&self, v: &serde_json::Value) {
        let _ = self.write("layout.json", v);
    }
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
