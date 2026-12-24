//! 局域网发现：mDNS（_ulpc._tcp）+ UDP 广播，两路都发都收。
//! 有的路由器/公司网络会拦 mDNS，有的会拦广播，两路并用更稳。
//! 发现只是「看到」，不代表信任：连接时还要用配对时记住的公钥验明正身。

use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};
use tokio::{net::UdpSocket, sync::mpsc::UnboundedSender};

pub const MDNS_TYPE: &str = "_ulpc._tcp.local.";
pub const BEACON_PORT: u16 = 47820;
const MAGIC: &[u8] = b"ULPC1";
const BEACON_EVERY: Duration = Duration::from_secs(3);
/// 启动后（或网络变化后）的头一分钟每 3 秒广播一次，之后放慢到 10 秒。
/// 新电脑一上线就会自己广播，我们听到就单播回复，所以放慢不影响发现速度
const BEACON_SLOW: Duration = Duration::from_secs(10);
const BEACON_FAST_FOR: Duration = Duration::from_secs(60);
/// 网卡列表（广播地址）每 30 秒才重新枚举一次：枚举网卡是空闲时最大的开销
const IFACES_EVERY: Duration = Duration::from_secs(30);

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Beacon {
    pub id: String,
    pub name: String,
    pub os: String,
    pub port: u16,
}

#[derive(Clone, Debug)]
pub struct Seen {
    pub beacon: Beacon,
    pub addrs: Vec<SocketAddr>,
}

pub struct Discovery {
    _mdns: Option<mdns_sd::ServiceDaemon>,
    /// 立刻再广播一次（网络变化、刚唤醒时用）
    pub kick: tokio::sync::mpsc::UnboundedSender<()>,
}

fn bind_beacon(port: u16) -> std::io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    #[cfg(all(unix, not(target_os = "solaris")))]
    let _ = s.set_reuse_port(true);
    s.set_broadcast(true)?;
    s.set_nonblocking(true)?;
    s.bind(&SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port).into())?;
    UdpSocket::from_std(s.into())
}

/// 本机各网卡的广播地址，再加上 255.255.255.255
fn broadcast_targets(port: u16) -> Vec<SocketAddr> {
    let mut out = vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), port)];
    for i in if_addrs::get_if_addrs().unwrap_or_default() {
        if let if_addrs::IfAddr::V4(v4) = &i.addr {
            if let Some(b) = v4.broadcast {
                if !v4.ip.is_loopback() {
                    out.push(SocketAddr::new(IpAddr::V4(b), port));
                }
            }
        }
    }
    out.dedup();
    out
}

pub fn start(me: Beacon, beacon_port: u16, use_mdns: bool, tx: UnboundedSender<Seen>) -> Discovery {
    let (kick, mut kicked) = tokio::sync::mpsc::unbounded_channel::<()>();

    // —— UDP 广播 ——
    let payload = {
        let mut p = MAGIC.to_vec();
        p.extend_from_slice(&serde_json::to_vec(&me).unwrap());
        p
    };
    match bind_beacon(beacon_port) {
        Ok(sock) => {
            let sock = std::sync::Arc::new(sock);
            let s2 = sock.clone();
            let p2 = payload.clone();
            let my_id = me.id.clone();
            let tx2 = tx.clone();
            // 收
            tokio::spawn(async move {
                let mut buf = vec![0u8; 2048];
                let mut replied: std::collections::HashMap<SocketAddr, std::time::Instant> = Default::default();
                loop {
                    let Ok((n, from)) = s2.recv_from(&mut buf).await else {
                        // 网卡刚断开之类：歇一下再收，不然会空转占满一个核
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    let Some(body) = buf[..n].strip_prefix(MAGIC) else { continue };
                    let Ok(b) = serde_json::from_slice::<Beacon>(body) else { continue };
                    if b.id == my_id {
                        continue;
                    }
                    let addr = SocketAddr::new(from.ip(), b.port);
                    // 第一次听到对方就单播回一份，对方不用等下一轮广播
                    let fresh = replied.get(&from).is_none_or(|t| t.elapsed() > BEACON_EVERY);
                    if fresh {
                        replied.insert(from, std::time::Instant::now());
                        let _ = s2.send_to(&p2, from).await;
                    }
                    let _ = tx2.send(Seen { beacon: b, addrs: vec![addr] });
                }
            });
            // 发
            tokio::spawn(async move {
                let mut targets = broadcast_targets(beacon_port);
                let mut listed = tokio::time::Instant::now();
                let mut fast_until = tokio::time::Instant::now() + BEACON_FAST_FOR;
                let mut next = tokio::time::Instant::now();
                loop {
                    tokio::select! {
                        _ = tokio::time::sleep_until(next) => {}
                        k = kicked.recv() => {
                            if k.is_none() { break }
                            // 网络变了：马上重新看网卡、加快一阵
                            targets = broadcast_targets(beacon_port);
                            listed = tokio::time::Instant::now();
                            fast_until = listed + BEACON_FAST_FOR;
                        }
                    }
                    let now = tokio::time::Instant::now();
                    if now.duration_since(listed) >= IFACES_EVERY {
                        targets = broadcast_targets(beacon_port);
                        listed = now;
                    }
                    for t in &targets {
                        let _ = sock.send_to(&payload, t).await;
                    }
                    next = now + if now < fast_until { BEACON_EVERY } else { BEACON_SLOW };
                }
            });
        }
        Err(e) => log::warn!("广播端口 {beacon_port} 打不开：{e}"),
    }

    // —— mDNS ——
    let mdns = if use_mdns { start_mdns(&me, tx) } else { None };
    Discovery { _mdns: mdns, kick }
}

fn start_mdns(me: &Beacon, tx: UnboundedSender<Seen>) -> Option<mdns_sd::ServiceDaemon> {
    let d = mdns_sd::ServiceDaemon::new().map_err(|e| log::warn!("mDNS 启动失败：{e}")).ok()?;
    // 默认每 5 秒枚举一次网卡看 IP 变没变；30 秒足够（网络变化时我们自己的广播也会加快）
    let _ = d.set_ip_check_interval(30);
    let props = [("id", me.id.as_str()), ("name", me.name.as_str()), ("os", me.os.as_str())];
    let info = mdns_sd::ServiceInfo::new(MDNS_TYPE, &me.id, &format!("ulpc-{}.local.", me.id), "", me.port, &props[..])
        .ok()?
        .enable_addr_auto();
    if let Err(e) = d.register(info) {
        log::warn!("mDNS 注册失败：{e}");
    }
    let rx = d.browse(MDNS_TYPE).ok()?;
    let my_id = me.id.clone();
    std::thread::Builder::new()
        .name("ulpc-mdns".into())
        .spawn(move || {
            while let Ok(ev) = rx.recv() {
                if let mdns_sd::ServiceEvent::ServiceResolved(info) = ev {
                    let (Some(id), Some(name), Some(os)) =
                        (info.get_property_val_str("id"), info.get_property_val_str("name"), info.get_property_val_str("os"))
                    else {
                        continue;
                    };
                    if id == my_id {
                        continue;
                    }
                    let port = info.get_port();
                    let mut addrs: Vec<SocketAddr> = info
                        .get_addresses()
                        .iter()
                        .map(|ip| ip.to_ip_addr())
                        .filter(|ip| !ip.is_loopback() && !matches!(ip, IpAddr::V6(v6) if v6.segments()[0] == 0xfe80))
                        .map(|ip| SocketAddr::new(ip, port))
                        .collect();
                    addrs.sort_by_key(|a| a.is_ipv6()); // IPv4 优先
                    let b = Beacon { id: id.into(), name: name.into(), os: os.into(), port };
                    if tx.send(Seen { beacon: b, addrs }).is_err() {
                        break;
                    }
                }
            }
        })
        .ok()?;
    Some(d)
}
