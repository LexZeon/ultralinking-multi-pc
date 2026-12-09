//! 加密连接：TCP + Noise（Noise_XX_25519_ChaChaPoly_BLAKE2s，和 WireGuard 同一族的协议）。
//! 每台电脑有一把长期的 X25519 密钥，握手时互相出示；之后只认配对时记住的那把公钥，
//! 所以别人冒充不了，也看不到内容。纯 Rust 实现，不需要 C 编译器（Windows ARM64 也能直接装）。
//!
//! 线上格式：帧 = 2 字节长度（大端）+ 密文。明文是连续的消息流，每条消息 = 4 字节长度（小端）+ postcard。
//! 大消息（剪贴板）自动跨多帧。
//!
//! 底下的字节流可以是 TCP（局域网 / Wi-Fi），也可以是蓝牙（见 bluetooth.rs），加密和格式完全一样。

use crate::proto::Msg;
use snow::StatelessTransportState;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
};

type BoxRead = Box<dyn AsyncRead + Send + Unpin>;
type BoxWrite = Box<dyn AsyncWrite + Send + Unpin>;

/// 一条连接走的路
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    /// 局域网 / Wi-Fi（TCP）
    Lan(std::net::SocketAddr),
    /// 低功耗蓝牙
    Bluetooth,
}

impl Via {
    pub fn is_bluetooth(&self) -> bool {
        matches!(self, Via::Bluetooth)
    }
}

/// 还没加密的字节流
pub enum Wire {
    Tcp(TcpStream),
    Bluetooth(tokio::io::DuplexStream),
}

impl Wire {
    fn via(&self) -> Result<Via> {
        match self {
            Wire::Tcp(s) => Ok(Via::Lan(s.peer_addr().map_err(err)?)),
            Wire::Bluetooth(_) => Ok(Via::Bluetooth),
        }
    }
    fn split(self) -> (BoxRead, BoxWrite) {
        match self {
            Wire::Tcp(s) => {
                let (r, w) = s.into_split();
                (Box::new(r), Box::new(w))
            }
            Wire::Bluetooth(s) => {
                let (r, w) = tokio::io::split(s);
                (Box::new(r), Box::new(w))
            }
        }
    }
}

pub const PATTERN: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
const PROLOGUE: &[u8] = b"UltraLinking/1";
const MAX_FRAME: usize = 65535;
const TAG: usize = 16;
const CHUNK: usize = MAX_FRAME - TAG;
/// 单条消息上限（剪贴板文字等）
pub const MAX_MSG: usize = 8 << 20;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

pub type Result<T> = std::result::Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

pub fn generate_keypair() -> (Vec<u8>, Vec<u8>) {
    let kp = snow::Builder::new(PATTERN.parse().unwrap()).generate_keypair().expect("生成密钥失败");
    (kp.private, kp.public)
}

/// 从私钥算公钥（X25519），用于校验存储的身份文件
pub fn public_of(private: &[u8]) -> Result<Vec<u8>> {
    // 和自己做一次握手开头太绕；直接用 snow 的 DH 实现
    use snow::resolvers::{CryptoResolver, DefaultResolver};
    let mut dh = DefaultResolver.resolve_dh(&snow::params::DHChoice::Curve25519).ok_or("no dh")?;
    dh.set(private);
    Ok(dh.pubkey().to_vec())
}

async fn read_frame(r: &mut (impl AsyncReadExt + Unpin), buf: &mut Vec<u8>) -> Result<()> {
    let mut len = [0u8; 2];
    r.read_exact(&mut len).await.map_err(err)?;
    let n = u16::from_be_bytes(len) as usize;
    buf.resize(n, 0);
    r.read_exact(buf).await.map_err(err)?;
    Ok(())
}

async fn write_frame(w: &mut (impl AsyncWriteExt + Unpin), data: &[u8]) -> Result<()> {
    let mut out = Vec::with_capacity(data.len() + 2);
    out.extend_from_slice(&(data.len() as u16).to_be_bytes());
    out.extend_from_slice(data);
    w.write_all(&out).await.map_err(err)
}

pub struct Link {
    /// 对方的长期公钥
    pub remote_static: Vec<u8>,
    /// 握手哈希：两边相同，配对时用来绑定这条连接，防止中间人
    pub handshake_hash: Vec<u8>,
    pub reader: LinkReader,
    pub writer: LinkWriter,
    pub via: Via,
}

pub async fn handshake(stream: Wire, private: &[u8], initiator: bool) -> Result<Link> {
    // 蓝牙慢一些（连接间隔几十毫秒、每包几百字节），多给点时间
    let limit = if matches!(stream, Wire::Bluetooth(_)) { HANDSHAKE_TIMEOUT * 3 } else { HANDSHAKE_TIMEOUT };
    tokio::time::timeout(limit, handshake_inner(stream, private, initiator)).await.map_err(|_| "握手超时".to_string())?
}

async fn handshake_inner(stream: Wire, private: &[u8], initiator: bool) -> Result<Link> {
    if let Wire::Tcp(s) = &stream {
        let _ = s.set_nodelay(true);
    }
    let via = stream.via()?;
    let (mut rd, mut wr) = stream.split();
    let b = snow::Builder::new(PATTERN.parse().unwrap()).local_private_key(private).map_err(err)?.prologue(PROLOGUE).map_err(err)?;
    let mut hs = if initiator { b.build_initiator() } else { b.build_responder() }.map_err(err)?;
    let mut msg = vec![0u8; MAX_FRAME];
    let mut payload = vec![0u8; MAX_FRAME];
    let mut frame = Vec::new();
    // XX：→ e；← e, ee, s, es；→ s, se
    let mut my_turn = initiator;
    while !hs.is_handshake_finished() {
        if my_turn {
            let n = hs.write_message(&[], &mut msg).map_err(err)?;
            write_frame(&mut wr, &msg[..n]).await?;
            wr.flush().await.map_err(err)?;
        } else {
            read_frame(&mut rd, &mut frame).await?;
            hs.read_message(&frame, &mut payload).map_err(err)?;
        }
        my_turn = !my_turn;
    }
    let remote_static = hs.get_remote_static().ok_or("对方没有出示公钥")?.to_vec();
    let handshake_hash = hs.get_handshake_hash().to_vec();
    let state = Arc::new(hs.into_stateless_transport_mode().map_err(err)?);
    let (r, w) = (rd, wr);
    Ok(Link {
        remote_static,
        handshake_hash,
        reader: LinkReader { r, state: state.clone(), nonce: 0, plain: Vec::new(), frame: Vec::new(), out: vec![0; MAX_FRAME] },
        writer: LinkWriter { w, state, nonce: 0, buf: Vec::new(), enc: vec![0; MAX_FRAME] },
        via,
    })
}

pub struct LinkWriter {
    w: BoxWrite,
    state: Arc<StatelessTransportState>,
    nonce: u64,
    buf: Vec<u8>,
    enc: Vec<u8>,
}

impl LinkWriter {
    /// 把一条消息加到待发缓冲（不立即发送），配合 flush 可以把连续几条合成一次系统调用
    pub fn queue(&mut self, m: &Msg) -> Result<()> {
        let body = m.encode();
        if body.len() > MAX_MSG {
            return Err("消息太大".into());
        }
        let mut plain = Vec::with_capacity(body.len() + 4);
        plain.extend_from_slice(&(body.len() as u32).to_le_bytes());
        plain.extend_from_slice(&body);
        for chunk in plain.chunks(CHUNK) {
            let n = self.state.write_message(self.nonce, chunk, &mut self.enc).map_err(err)?;
            self.nonce += 1;
            self.buf.extend_from_slice(&(n as u16).to_be_bytes());
            self.buf.extend_from_slice(&self.enc[..n]);
        }
        Ok(())
    }

    pub async fn flush(&mut self) -> Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let r = self.w.write_all(&self.buf).await.map_err(err);
        self.buf.clear();
        r?;
        self.w.flush().await.map_err(err)
    }

    pub async fn send(&mut self, m: &Msg) -> Result<()> {
        self.queue(m)?;
        self.flush().await
    }

    pub async fn shutdown(mut self) {
        let _ = self.w.shutdown().await;
    }
}

pub struct LinkReader {
    r: BoxRead,
    state: Arc<StatelessTransportState>,
    nonce: u64,
    plain: Vec<u8>,
    frame: Vec<u8>,
    out: Vec<u8>,
}

impl LinkReader {
    pub async fn recv(&mut self) -> Result<Msg> {
        loop {
            if self.plain.len() >= 4 {
                let n = u32::from_le_bytes(self.plain[..4].try_into().unwrap()) as usize;
                if n > MAX_MSG {
                    return Err("消息太大".into());
                }
                if self.plain.len() >= 4 + n {
                    let m = Msg::decode(&self.plain[4..4 + n]);
                    self.plain.drain(..4 + n);
                    match m {
                        Ok(m) => return Ok(m),
                        // 新版本才有的消息：跳过，不断开（长度在帧头里，后面的消息不受影响）
                        Err(e) => {
                            log::debug!("跳过不认识的消息：{e}");
                            continue;
                        }
                    }
                }
            }
            read_frame(&mut self.r, &mut self.frame).await?;
            let n = self.state.read_message(self.nonce, &self.frame, &mut self.out).map_err(|_| "解密失败".to_string())?;
            self.nonce += 1;
            self.plain.extend_from_slice(&self.out[..n]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn handshake_and_big_message() {
        let (a_priv, a_pub) = generate_keypair();
        let (b_priv, b_pub) = generate_keypair();
        assert_eq!(public_of(&a_priv).unwrap(), a_pub);
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (s, _) = l.accept().await.unwrap();
            let mut link = handshake(Wire::Tcp(s), &b_priv, false).await.unwrap();
            let m = link.reader.recv().await.unwrap();
            link.writer.send(&m).await.unwrap();
            (link.remote_static, link.handshake_hash)
        });
        let s = TcpStream::connect(addr).await.unwrap();
        let mut link = handshake(Wire::Tcp(s), &a_priv, true).await.unwrap();
        assert_eq!(link.remote_static, b_pub);
        let text = "剪贴板".repeat(100_000); // 900 KB，跨很多帧
        link.writer.send(&Msg::Clipboard { text: text.clone() }).await.unwrap();
        assert_eq!(link.reader.recv().await.unwrap(), Msg::Clipboard { text });
        let (seen, hh) = server.await.unwrap();
        assert_eq!(seen, a_pub);
        assert_eq!(hh, link.handshake_hash);
    }
}
