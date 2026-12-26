//! 去连别人（central）：扫描 UltraLinking 的蓝牙服务，读 INFO 认出是谁；要连时订阅 TX、往 RX 写。
//! Mac 和 Windows 都用 bluest。

use super::{bridge, BtEvent, BtState, Cmd, PeripheralState, INFO, RX, SERVICE, TX};
use crate::discovery::Beacon;
use bluest::{Adapter, Device, Uuid};
use futures_lite::StreamExt;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{
    mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender},
    watch,
};

/// Mac 的扫描同一台设备只报一次：每隔这么久重开一次扫描，好知道它还在
#[cfg(target_os = "macos")]
const SCAN_ROUND: Duration = Duration::from_secs(6);
/// Windows 一直会报，偶尔重开一次，防系统悄悄停掉
#[cfg(windows)]
const SCAN_ROUND: Duration = Duration::from_secs(60);
/// 这么久没再看到的设备忘掉：对方会换蓝牙地址，不忘就越攒越多，每个都占着系统的资源
const FORGET_AFTER: Duration = Duration::from_secs(180);
/// 同一台设备最多这么久报一次「看到了」
const SEEN_EVERY: Duration = Duration::from_secs(3);
/// 读过的 INFO 用这么久（名字改了也能跟上）
const INFO_TTL: Duration = Duration::from_secs(600);
/// 读 INFO 失败后隔这么久再试（可能不是本程序，或对方蓝牙忙）
const PROBE_RETRY: Duration = Duration::from_secs(20);
const STEP_TIMEOUT: Duration = Duration::from_secs(10);

fn uuid(s: &str) -> Uuid {
    s.parse().unwrap()
}

struct Known {
    device: Device,
    heard: Instant,
    beacon: Option<Beacon>,
    info_at: Option<Instant>,
    probing: bool,
    failed_at: Option<Instant>,
    emitted: Option<Instant>,
}

enum Inner {
    Probed { dev: String, beacon: Option<Beacon> },
}

async fn timed<T, E: std::fmt::Display>(f: impl std::future::Future<Output = Result<T, E>>) -> Result<T, String> {
    match tokio::time::timeout(STEP_TIMEOUT, f).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("timeout".into()),
    }
}

async fn read_info(adapter: &Adapter, device: &Device) -> Result<Beacon, String> {
    timed(adapter.connect_device(device)).await?;
    let svc = timed(device.discover_services_with_uuid(uuid(SERVICE))).await?.into_iter().next().ok_or("noService")?;
    let ch = timed(svc.discover_characteristics_with_uuid(uuid(INFO))).await?.into_iter().next().ok_or("noInfo")?;
    let v = timed(ch.read()).await?;
    serde_json::from_slice(&v).map_err(|e| e.to_string())
}

/// 连上 device，返回字节流
async fn open(adapter: Adapter, device: Device, active: Arc<Mutex<HashSet<String>>>, dev: String) -> Result<tokio::io::DuplexStream, String> {
    timed(adapter.connect_device(&device)).await?;
    let svc = timed(device.discover_services_with_uuid(uuid(SERVICE))).await?.into_iter().next().ok_or("noService")?;
    let chars = timed(svc.discover_characteristics()).await?;
    let rx = chars.iter().find(|c| c.uuid() == uuid(RX)).cloned().ok_or("noRx")?;
    let tx = chars.iter().find(|c| c.uuid() == uuid(TX)).cloned().ok_or("noTx")?;
    let mtu = rx.max_write_len_async().await.unwrap_or(20);
    let (in_tx, in_rx) = unbounded_channel();
    // 先订阅好通知再把字节流交出去：对方是在被订阅时才建立这条会话的
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<Result<(), String>>();
    let notify = tokio::spawn(async move {
        let mut s = match tx.notify().await {
            Ok(s) => s,
            Err(e) => {
                let _ = ready_tx.send(Err(e.to_string()));
                return;
            }
        };
        let _ = ready_tx.send(Ok(()));
        while let Some(Ok(v)) = s.next().await {
            if in_tx.send(v).is_err() {
                break;
            }
        }
        // 返回即断开：in_tx 被丢掉，上层读到结尾
    });
    match tokio::time::timeout(STEP_TIMEOUT, ready_rx).await {
        Ok(Ok(Ok(()))) => {}
        Ok(Ok(Err(e))) => return Err(e),
        _ => {
            notify.abort();
            return Err("subscribeTimeout".into());
        }
    }
    // Windows 去连时默认的连接间隔偏长（实测来回 70~130 毫秒）：请系统换成「吞吐优先」的短间隔。
    // 只有 Windows 11 22H2 起才有这个接口；拿不到就照旧。请求对象要一直拿着，丢掉就恢复默认
    #[cfg(windows)]
    let fast = fast_link(&dev).await;
    active.lock().unwrap().insert(dev.clone());
    let send: super::SendFn = Box::new(move |pkt| {
        let rx = rx.clone();
        Box::pin(async move { rx.write_without_response(&pkt).await.is_ok() })
    });
    let on_close = Box::new(move || {
        #[cfg(windows)]
        drop(fast);
        notify.abort();
        active.lock().unwrap().remove(&dev);
        tokio::spawn(async move {
            let _ = adapter.disconnect_device(&device).await;
        });
    });
    Ok(bridge(mtu, send, in_rx, on_close))
}

#[cfg(windows)]
async fn fast_link(dev: &str) -> Option<(windows::Devices::Bluetooth::BluetoothLEDevice, windows::Devices::Bluetooth::BluetoothLEPreferredConnectionParametersRequest)> {
    use windows::Devices::Bluetooth::{BluetoothLEDevice, BluetoothLEPreferredConnectionParameters};
    let d = BluetoothLEDevice::FromIdAsync(&windows::core::HSTRING::from(dev)).ok()?.await.ok()?;
    let req = d.RequestPreferredConnectionParameters(&BluetoothLEPreferredConnectionParameters::ThroughputOptimized().ok()?);
    match req {
        Ok(r) => Some((d, r)),
        Err(e) => {
            log::debug!("蓝牙：请求短连接间隔失败（系统可能太旧）：{e}");
            None
        }
    }
}

fn combine(central_ok: Option<bool>, p: PeripheralState) -> BtState {
    match (central_ok, p) {
        (_, PeripheralState::Denied) => BtState::Denied,
        (_, PeripheralState::Disabled) => BtState::Unsupported,
        (None, PeripheralState::Starting) => BtState::Starting,
        (None, PeripheralState::Advertising) => BtState::On,
        (None, PeripheralState::Unsupported) => BtState::Unsupported,
        (Some(false), _) | (None, PeripheralState::Off) => BtState::Off,
        (Some(true), PeripheralState::Advertising) => BtState::On,
        (Some(true), PeripheralState::Starting) => BtState::On,
        (Some(true), PeripheralState::Unsupported | PeripheralState::Off) => BtState::CentralOnly,
    }
}

pub(crate) async fn run(my_id: String, events: UnboundedSender<BtEvent>, mut cmds: UnboundedReceiver<Cmd>, mut peripheral: watch::Receiver<PeripheralState>, set_state: Arc<dyn Fn(BtState) + Send + Sync>) {
    let refuse = |c: Cmd, why: &str| {
        if let Cmd::Connect { reply, .. } = c {
            let _ = reply.send(Err(why.into()));
        }
    };
    let p0 = *peripheral.borrow();
    if matches!(p0, PeripheralState::Denied | PeripheralState::Disabled) {
        set_state(if p0 == PeripheralState::Denied { BtState::Denied } else { BtState::Unsupported });
        while let Some(c) = cmds.recv().await {
            refuse(c, "bluetoothDenied");
        }
        return;
    }
    #[cfg(target_os = "macos")]
    let adapter = Adapter::with_config(bluest::AdapterConfig { show_power_alert: false }).await;
    #[cfg(not(target_os = "macos"))]
    let adapter = Adapter::default().await;
    let adapter = match adapter {
        Ok(a) => a,
        Err(e) => {
            log::info!("没有可用的蓝牙（去连别人）：{e}");
            // 还可能被别人连（Mac 的被连和去连是两套），状态跟着被连那一侧
            loop {
                set_state(combine(None, *peripheral.borrow()));
                tokio::select! {
                    c = cmds.recv() => match c {
                        Some(c) => refuse(c, "bluetoothUnavailable"),
                        None => return,
                    },
                    r = peripheral.changed() => if r.is_err() { return },
                }
            }
        }
    };

    let (inner_tx, mut inner_rx) = unbounded_channel::<Inner>();
    let mut known: HashMap<String, Known> = HashMap::new();
    let active: Arc<Mutex<HashSet<String>>> = Arc::default();
    #[cfg(target_os = "macos")]
    let services = [uuid(SERVICE)];
    #[cfg(windows)]
    let mut scan = super::scan_win::Scanner::new(adapter.clone(), uuid(SERVICE).as_u128());
    'power: loop {
        // 等蓝牙打开
        loop {
            let on = adapter.is_available().await.unwrap_or(false);
            set_state(combine(Some(on), *peripheral.borrow()));
            if on {
                break;
            }
            tokio::select! {
                c = cmds.recv() => match c {
                    Some(c) => refuse(c, "bluetoothOff"),
                    None => return,
                },
                _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                r = peripheral.changed() => if r.is_err() { return },
            }
        }
        // 一轮一轮地扫
        loop {
            #[cfg(target_os = "macos")]
            let mut scan = match adapter.scan(&services).await {
                Ok(s) => s,
                Err(e) => {
                    log::info!("蓝牙扫描失败：{e}");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue 'power;
                }
            };
            #[cfg(windows)]
            if let Err(e) = scan.start() {
                log::info!("蓝牙扫描失败：{e}");
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue 'power;
            }
            let gone: Vec<String> = known.iter().filter(|(d, k)| !k.probing && k.heard.elapsed() > FORGET_AFTER && !active.lock().unwrap().contains(*d)).map(|(d, _)| d.clone()).collect();
            for d in gone {
                known.remove(&d);
                #[cfg(windows)]
                scan.forget(&d);
            }
            let round = tokio::time::sleep(SCAN_ROUND);
            tokio::pin!(round);
            loop {
                tokio::select! {
                    _ = &mut round => break,
                    r = peripheral.changed() => {
                        if r.is_err() { return }
                        set_state(combine(Some(true), *peripheral.borrow()));
                    }
                    a = scan.next() => {
                        let Some(a) = a else {
                            // 系统停了扫描（蓝牙关了、网卡重置）：喘口气再看，别原地打转
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            break;
                        };
                        #[cfg(target_os = "macos")]
                        let (dev, device) = (a.device.id().to_string(), Some(a.device));
                        #[cfg(windows)]
                        let (dev, device) = (a.dev, a.device);
                        if let (false, Some(device)) = (known.contains_key(&dev), device) {
                            known.insert(dev.clone(), Known { device, heard: Instant::now(), beacon: None, info_at: None, probing: false, failed_at: None, emitted: None });
                        }
                        let Some(k) = known.get_mut(&dev) else { continue };
                        k.heard = Instant::now();
                        let fresh = k.info_at.is_some_and(|t| t.elapsed() < INFO_TTL);
                        if fresh {
                            if let Some(b) = &k.beacon {
                                if k.emitted.is_none_or(|t| t.elapsed() >= SEEN_EVERY) {
                                    k.emitted = Some(Instant::now());
                                    let _ = events.send(BtEvent::Seen { beacon: b.clone(), dev: dev.clone() });
                                }
                            }
                        } else if !k.probing && k.failed_at.is_none_or(|t| t.elapsed() >= PROBE_RETRY) {
                            k.probing = true;
                            let (adapter, device, tx, active) = (adapter.clone(), k.device.clone(), inner_tx.clone(), active.clone());
                            tokio::spawn(async move {
                                let r = read_info(&adapter, &device).await;
                                if let Err(e) = &r {
                                    log::debug!("读不到蓝牙设备 {dev} 的信息：{e}");
                                }
                                // 只是来读一下：没有在用就断开，省电也给别人让出连接
                                if !active.lock().unwrap().contains(&dev) {
                                    let _ = adapter.disconnect_device(&device).await;
                                }
                                let _ = tx.send(Inner::Probed { dev, beacon: r.ok() });
                            });
                        }
                    }
                    i = inner_rx.recv() => {
                        let Some(Inner::Probed { dev, beacon }) = i else { continue };
                        if let Some(k) = known.get_mut(&dev) {
                            k.probing = false;
                            match beacon {
                                Some(b) if b.id != my_id => {
                                    k.info_at = Some(Instant::now());
                                    k.failed_at = None;
                                    k.emitted = Some(Instant::now());
                                    k.beacon = Some(b.clone());
                                    let _ = events.send(BtEvent::Seen { beacon: b, dev });
                                }
                                Some(_) => k.info_at = Some(Instant::now()), // 是本机自己
                                None => k.failed_at = Some(Instant::now()),
                            }
                        }
                    }
                    c = cmds.recv() => match c {
                        None => return,
                        Some(Cmd::Rescan) => {
                            for k in known.values_mut() {
                                k.info_at = None;
                                k.failed_at = None;
                            }
                        }
                        Some(Cmd::Connect { dev, reply }) => {
                            let Some(k) = known.get(&dev) else {
                                let _ = reply.send(Err("notSeen".into()));
                                continue;
                            };
                            let (adapter, device, active) = (adapter.clone(), k.device.clone(), active.clone());
                            tokio::spawn(async move {
                                let r = open(adapter.clone(), device.clone(), active, dev).await;
                                if r.is_err() {
                                    let _ = adapter.disconnect_device(&device).await;
                                }
                                let _ = reply.send(r);
                            });
                        }
                    }
                }
            }
            #[cfg(target_os = "macos")]
            drop(scan);
            if !adapter.is_available().await.unwrap_or(false) {
                continue 'power;
            }
        }
    }
}
