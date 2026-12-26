//! 蓝牙通道（低功耗蓝牙 BLE）：没有共同的 Wi-Fi / 局域网时，也能发现、配对、传键鼠和剪贴板。
//! 和局域网同时工作：每对电脑各自选路，局域网通就走局域网，蓝牙连着当热备用，局域网一断立刻接上；
//! 只有蓝牙能到的电脑就一直走蓝牙。不需要先在系统设置里配对蓝牙：身份和加密照旧由 Noise 握手负责。
//!
//! 每台电脑同时扮演两个角色：
//! - 被连（peripheral）：广播一个 GATT 服务，里面三个特征：
//!   INFO（读）= 本机的 Beacon（id、名字、系统）；RX（写，不要回执）= 对方发来的数据；TX（通知）= 发给对方的数据。
//! - 去连（central）：扫描这个服务，读 INFO 认出是谁；要连时订阅 TX、往 RX 写。
//!
//! 线上格式：每个蓝牙包 = 1 字节序号 + 数据。系统偶尔会打乱写请求的先后（Windows 的事件在线程池上），
//! 收方按序号重排；包里的数据拼起来就是一条普通字节流，上面跑的和 TCP 完全一样（Noise 加密帧）。
//!
//! 蓝牙一秒只能传几十 KB：键鼠、剪贴板文字够用，实时画面不走蓝牙（引擎会告诉界面原因）。

use crate::discovery::Beacon;
use std::{
    collections::BTreeMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
    sync::mpsc::{UnboundedReceiver, UnboundedSender},
};

#[cfg(any(target_os = "macos", windows))]
mod central;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod scan_win;
#[cfg(windows)]
mod win;

/// GATT 服务和特征的 UUID（随机生成，固定不变）
pub const SERVICE: &str = "c86e94eb-e6c8-4c55-8cdc-ad1f02e022cd";
pub const INFO: &str = "4500aec9-ff19-4f94-b376-266a7b7e67cc";
pub const RX: &str = "2e294250-4b4d-4a44-b54f-bb3ab48c0e98";
pub const TX: &str = "aba4eb57-46cf-4fdc-9702-6b01649d4148";

/// 字节流两端之间的缓冲
const PIPE: usize = 64 * 1024;
/// 乱序最多等这么多包，超过就当链路坏了
const REORDER_WINDOW: usize = 64;

/// 给引擎的事件
pub enum BtEvent {
    /// 蓝牙那头看到了一台电脑。dev 是本机蓝牙给它的编号（不同电脑看到的不一样），连它时用
    Seen { beacon: Beacon, dev: String },
    /// 别的电脑通过蓝牙连进来了（本机是被连的一方，握手里当应答方）
    Incoming(DuplexStream),
    /// 蓝牙状态变了
    State(BtState),
}

/// 本机蓝牙的状态（给界面和命令行看）
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BtState {
    /// 还在启动
    Starting,
    /// 正常：能发现别人、能被发现
    On,
    /// 只能去连别人，不能被连（有的 Windows 蓝牙网卡不支持被连）
    CentralOnly,
    /// 蓝牙关着
    Off,
    /// 没有蓝牙（或本系统还不支持）
    Unsupported,
    /// Mac：用户没允许本程序用蓝牙（系统设置 › 隐私与安全性 › 蓝牙）
    Denied,
}

#[doc(hidden)]
pub type SendFuture = Pin<Box<dyn Future<Output = bool> + Send>>;
/// 发一个蓝牙包；返回 false 表示链路已断
#[doc(hidden)]
pub type SendFn = Box<dyn FnMut(Vec<u8>) -> SendFuture + Send>;

#[derive(Clone)]
pub struct Bluetooth {
    #[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
    cmd: UnboundedSender<Cmd>,
    state: Arc<Mutex<BtState>>,
}

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
enum Cmd {
    Connect { dev: String, reply: tokio::sync::oneshot::Sender<Result<DuplexStream, String>> },
    /// 重新扫描一遍附近（把缓存的 INFO 作废），比如界面打开了「附近」
    Rescan,
}

impl Bluetooth {
    pub fn handle(&self) -> Bluetooth {
        self.clone()
    }

    pub fn state(&self) -> BtState {
        *self.state.lock().unwrap()
    }

    /// 通过蓝牙连 dev（BtEvent::Seen 给的编号）。本机是去连的一方，握手里当发起方
    pub async fn connect(&self, dev: &str) -> Result<DuplexStream, String> {
        let (reply, rx) = tokio::sync::oneshot::channel();
        self.cmd.send(Cmd::Connect { dev: dev.into(), reply }).map_err(|_| "bluetoothStopped".to_string())?;
        rx.await.map_err(|_| "bluetoothStopped".to_string())?
    }

    pub fn rescan(&self) {
        let _ = self.cmd.send(Cmd::Rescan);
    }
}

/// 开蓝牙。在 tokio 运行时里调用。没有蓝牙的平台返回一个状态为 Unsupported 的空壳
pub fn start(me: Beacon, events: UnboundedSender<BtEvent>) -> Bluetooth {
    let (cmd, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let state = Arc::new(Mutex::new(BtState::Starting));
    let st = state.clone();
    let ev = events.clone();
    let set_state: Arc<dyn Fn(BtState) + Send + Sync> = Arc::new(move |s: BtState| {
        let mut cur = st.lock().unwrap();
        if *cur != s {
            *cur = s;
            let _ = ev.send(BtEvent::State(s));
        }
    });
    #[cfg(any(target_os = "macos", windows))]
    {
        let info = serde_json::to_vec(&me).unwrap();
        // 被连：平台自己的 GATT 服务
        #[cfg(target_os = "macos")]
        let peripheral = mac::start(info, events.clone());
        #[cfg(windows)]
        let peripheral = win::start(info, events.clone());
        tokio::spawn(central::run(me.id, events, cmd_rx, peripheral, set_state));
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (me, events, cmd_rx);
        set_state(BtState::Unsupported);
    }
    Bluetooth { cmd, state }
}

/// 被连这一侧的状态（平台实现报给 central::run，合成总状态）
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PeripheralState {
    Starting,
    Advertising,
    Unsupported,
    Off,
    Denied,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    /// Mac：程序没有蓝牙用途说明（开发时直接跑的二进制），碰 CoreBluetooth 会被系统杀掉，整个蓝牙都不开
    Disabled,
}

/// 把一条按包收发的蓝牙链路接成字节流。返回给上层的一端；
/// mtu = 一个包最多多少字节（含 1 字节序号）。链路断了（发不出去 / 收方关了）on_close 会被调用一次
pub(crate) fn bridge(mtu: usize, mut send: SendFn, mut inbound: UnboundedReceiver<Vec<u8>>, on_close: Box<dyn FnOnce() + Send>) -> DuplexStream {
    let (app, radio) = tokio::io::duplex(PIPE);
    let (mut rd, mut wr) = tokio::io::split(radio);
    let mtu = mtu.clamp(20, 512);
    let closed = Arc::new(Mutex::new(Some(on_close)));
    let close = move || {
        if let Some(f) = closed.lock().unwrap().take() {
            f();
        }
    };
    let close2 = close.clone();
    // 发：从字节流里一次取一个包的量（键鼠消息很小，取到就发，不攒）
    tokio::spawn(async move {
        let mut buf = vec![0u8; mtu - 1];
        let mut seq: u8 = 0;
        loop {
            let n = match rd.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let mut pkt = Vec::with_capacity(n + 1);
            pkt.push(seq);
            pkt.extend_from_slice(&buf[..n]);
            seq = seq.wrapping_add(1);
            if !send(pkt).await {
                break;
            }
        }
        close();
    });
    // 收：按序号重排后写进字节流
    tokio::spawn(async move {
        let mut r = Reorder::default();
        'outer: while let Some(pkt) = inbound.recv().await {
            match r.push(pkt) {
                Ok(ready) => {
                    for d in ready {
                        if wr.write_all(&d).await.is_err() {
                            break 'outer;
                        }
                    }
                }
                Err(e) => {
                    log::info!("蓝牙链路乱了：{e}");
                    break;
                }
            }
        }
        let _ = wr.shutdown().await;
        close2();
    });
    app
}

/// 测试用：一对假的蓝牙链路（每个包晚 delay_ms 到），两端接到两台电脑的引擎上（Handle::test_bluetooth_link）
#[doc(hidden)]
pub fn fake_link(delay_ms: u64) -> (DuplexStream, DuplexStream) {
    fn radio(to: UnboundedSender<Vec<u8>>, delay_ms: u64) -> SendFn {
        Box::new(move |pkt| {
            let to = to.clone();
            Box::pin(async move {
                if delay_ms > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                }
                to.send(pkt).is_ok()
            })
        })
    }
    fake_link_with(185, |to| radio(to, delay_ms), |to| radio(to, delay_ms))
}

/// 模拟器用：两个方向的「无线电」由调用方给（收到要发的包，决定什么时候、送不送到 to）
#[doc(hidden)]
pub fn fake_link_with(mtu: usize, a_radio: impl FnOnce(UnboundedSender<Vec<u8>>) -> SendFn, b_radio: impl FnOnce(UnboundedSender<Vec<u8>>) -> SendFn) -> (DuplexStream, DuplexStream) {
    let (a_to_b, b_in) = tokio::sync::mpsc::unbounded_channel();
    let (b_to_a, a_in) = tokio::sync::mpsc::unbounded_channel();
    (bridge(mtu, a_radio(a_to_b), a_in, Box::new(|| {})), bridge(mtu, b_radio(b_to_a), b_in, Box::new(|| {})))
}

/// 按 1 字节序号把包排回原来的顺序
#[derive(Default)]
pub(crate) struct Reorder {
    next: u8,
    pending: BTreeMap<u8, Vec<u8>>,
}

impl Reorder {
    pub(crate) fn push(&mut self, mut pkt: Vec<u8>) -> Result<Vec<Vec<u8>>, String> {
        if pkt.is_empty() {
            return Ok(vec![]);
        }
        let seq = pkt[0];
        let ahead = seq.wrapping_sub(self.next);
        if ahead >= 128 {
            // 旧的（重复）包
            return Ok(vec![]);
        }
        pkt.remove(0);
        let mut out = Vec::new();
        if ahead == 0 {
            out.push(pkt);
            self.next = self.next.wrapping_add(1);
            while let Some(p) = self.pending.remove(&self.next) {
                out.push(p);
                self.next = self.next.wrapping_add(1);
            }
        } else {
            self.pending.insert(seq, pkt);
            if self.pending.len() > REORDER_WINDOW {
                return Err("丢包".into());
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::{self, Wire};
    use crate::proto::Msg;

    #[test]
    fn reorder_puts_packets_back_in_order() {
        let mut r = Reorder::default();
        let p = |s: u8, d: &[u8]| {
            let mut v = vec![s];
            v.extend_from_slice(d);
            v
        };
        assert_eq!(r.push(p(1, b"b")).unwrap(), Vec::<Vec<u8>>::new());
        assert_eq!(r.push(p(0, b"a")).unwrap(), vec![b"a".to_vec(), b"b".to_vec()]);
        assert_eq!(r.push(p(0, b"dup")).unwrap(), Vec::<Vec<u8>>::new());
        // 序号绕回
        let mut r = Reorder { next: 255, pending: BTreeMap::new() };
        assert_eq!(r.push(p(0, b"y")).unwrap().len(), 0);
        assert_eq!(r.push(p(255, b"x")).unwrap(), vec![b"x".to_vec(), b"y".to_vec()]);
    }

    /// 模拟一条蓝牙链路：包小（20 字节）、两个方向都把相邻的包随机对调，上面跑真的 Noise 握手和消息
    #[tokio::test]
    async fn noise_over_a_shuffling_tiny_mtu_radio() {
        fn radio(to: UnboundedSender<Vec<u8>>) -> SendFn {
            let held: Arc<Mutex<Option<Vec<u8>>>> = Arc::default();
            let mut n = 0u32;
            Box::new(move |pkt| {
                n += 1;
                let to = to.clone();
                let held = held.clone();
                let swap = n % 3 == 1;
                Box::pin(async move {
                    let mut h = held.lock().unwrap();
                    if swap && h.is_none() {
                        // 先扣下，下一个包先走；5 毫秒内没有下一个包就自己放行
                        *h = Some(pkt);
                        let (held, to) = (held.clone(), to.clone());
                        tokio::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                            if let Some(p) = held.lock().unwrap().take() {
                                let _ = to.send(p);
                            }
                        });
                        return true;
                    }
                    let ok = to.send(pkt).is_ok();
                    if let Some(p) = h.take() {
                        let _ = to.send(p);
                    }
                    ok
                })
            })
        }
        let (a_to_b, b_in) = tokio::sync::mpsc::unbounded_channel();
        let (b_to_a, a_in) = tokio::sync::mpsc::unbounded_channel();
        let a = bridge(20, radio(a_to_b), a_in, Box::new(|| {}));
        let b = bridge(20, radio(b_to_a), b_in, Box::new(|| {}));
        let (a_priv, _) = net::generate_keypair();
        let (b_priv, b_pub) = net::generate_keypair();
        let server = tokio::spawn(async move {
            let mut l = net::handshake(Wire::Bluetooth(b), &b_priv, false).await.unwrap();
            assert!(l.via.is_bluetooth());
            while let Ok(m) = l.reader.recv().await {
                l.writer.send(&m).await.unwrap();
            }
        });
        let mut l = net::handshake(Wire::Bluetooth(a), &a_priv, true).await.unwrap();
        assert_eq!(l.remote_static, b_pub);
        // 第三条较大（剪贴板，几百个包）
        for m in [Msg::Motion { dx: 1.0, dy: -2.0 }, Msg::Key { hid: 4, down: true }, Msg::Clipboard { text: "蓝牙".repeat(3000) }] {
            l.writer.queue(&m).unwrap();
            l.writer.queue(&Msg::Ping { t: 0 }).unwrap();
            l.writer.flush().await.unwrap();
            assert_eq!(l.reader.recv().await.unwrap(), m);
            assert_eq!(l.reader.recv().await.unwrap(), Msg::Ping { t: 0 });
        }
        server.abort();
    }
}
