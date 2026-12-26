//! Windows 扫描：只听广播，同一台设备只向系统要一次设备对象。
//!
//! bluest 自带的扫描每收到一个广播包就调一次 FromBluetoothAddressAsync，每次都要系统的设备关联服务
//! （DeviceAssociationService）建一份记录。电脑一秒广播十来次、扫描一直开着，就是一天上百万次。

use bluest::{Adapter, Device, DeviceId};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use windows::{
    core::{Ref, GUID},
    Devices::Bluetooth::{
        Advertisement::{
            BluetoothLEAdvertisement, BluetoothLEAdvertisementFilter, BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementType, BluetoothLEAdvertisementWatcher, BluetoothLEAdvertisementWatcherStoppedEventArgs,
            BluetoothLEScanningMode,
        },
        BluetoothAddressType, BluetoothLEDevice,
    },
    Foundation::TypedEventHandler,
};

/// 同一个地址最多这么久往上报一次
const REPORT_EVERY: Duration = Duration::from_secs(1);
/// 要不到设备对象时隔多久再要
const RETRY: Duration = Duration::from_secs(20);

enum Ev {
    Heard(u64, BluetoothAddressType),
    Made(u64, Option<Device>),
    Stopped,
}

enum Slot {
    Asking,
    Failed(Instant),
    Have(String),
}

/// 扫到一台：dev 是系统给的编号；device 只在第一次（或 forget 之后）有
pub(crate) struct Sight {
    pub dev: String,
    pub device: Option<Device>,
}

pub(crate) struct Scanner {
    adapter: Adapter,
    service: GUID,
    tx: UnboundedSender<Ev>,
    rx: UnboundedReceiver<Ev>,
    watcher: Option<BluetoothLEAdvertisementWatcher>,
    slots: HashMap<u64, Slot>,
}

async fn make(adapter: &Adapter, addr: u64, kind: BluetoothAddressType) -> Result<Device, String> {
    let e = |e: windows::core::Error| e.to_string();
    let id = {
        let op = BluetoothLEDevice::FromBluetoothAddressWithBluetoothAddressTypeAsync(addr, kind).map_err(e)?;
        let d = op.await.map_err(e)?;
        d.DeviceId().map_err(e)?
    };
    // bluest 的设备编号没有公开的构造办法，走它自己的序列化
    let id: DeviceId = serde_json::from_value(serde_json::json!({ "Windows": id.iter().copied().collect::<Vec<u16>>() })).map_err(|e| e.to_string())?;
    adapter.open_device(&id).await.map_err(|e| e.to_string())
}

impl Scanner {
    pub fn new(adapter: Adapter, service: u128) -> Scanner {
        let (tx, rx) = unbounded_channel();
        Scanner { adapter, service: GUID::from_u128(service), tx, rx, watcher: None, slots: HashMap::new() }
    }

    /// 开始听（已经在听就重开一次）
    pub fn start(&mut self) -> windows::core::Result<()> {
        self.stop();
        let w = BluetoothLEAdvertisementWatcher::new()?;
        w.SetScanningMode(BluetoothLEScanningMode::Active)?;
        // Windows 10 2004 起才有；没有就算了
        let _ = w.SetAllowExtendedAdvertisements(true);
        let ad = BluetoothLEAdvertisement::new()?;
        ad.ServiceUuids()?.Append(self.service)?;
        let f = BluetoothLEAdvertisementFilter::new()?;
        f.SetAdvertisement(&ad)?;
        w.SetAdvertisementFilter(&f)?;
        let (tx, last) = (self.tx.clone(), Arc::new(Mutex::new(HashMap::<u64, Instant>::new())));
        w.Received(&TypedEventHandler::new(move |_: Ref<BluetoothLEAdvertisementWatcher>, args: Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
            let Some(a) = args.as_ref() else { return Ok(()) };
            if a.AdvertisementType()? == BluetoothLEAdvertisementType::NonConnectableUndirected {
                return Ok(());
            }
            let addr = a.BluetoothAddress()?;
            {
                let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
                if last.get(&addr).is_some_and(|t| t.elapsed() < REPORT_EVERY) {
                    return Ok(());
                }
                last.retain(|_, t| t.elapsed() < REPORT_EVERY);
                last.insert(addr, Instant::now());
            }
            let _ = tx.send(Ev::Heard(addr, a.BluetoothAddressType().unwrap_or(BluetoothAddressType::Unspecified)));
            Ok(())
        }))?;
        let tx = self.tx.clone();
        w.Stopped(&TypedEventHandler::new(move |_: Ref<BluetoothLEAdvertisementWatcher>, _: Ref<BluetoothLEAdvertisementWatcherStoppedEventArgs>| {
            let _ = tx.send(Ev::Stopped);
            Ok(())
        }))?;
        w.Start()?;
        self.watcher = Some(w);
        Ok(())
    }

    pub fn stop(&mut self) {
        if let Some(w) = self.watcher.take() {
            let _ = w.Stop();
        }
    }

    /// 不再记着这台（很久没看到了）：下次看到重新要设备对象
    pub fn forget(&mut self, dev: &str) {
        self.slots.retain(|_, s| !matches!(s, Slot::Have(d) if d == dev));
    }

    /// 下一次看到。None = 系统停了扫描（蓝牙关了）。取消安全
    pub async fn next(&mut self) -> Option<Sight> {
        loop {
            match self.rx.recv().await? {
                Ev::Stopped => {
                    // 重开时旧的那个也会报一次停：现在这个还在跑就不算
                    if self.watcher.as_ref().is_some_and(|w| w.Status().is_ok_and(|s| s.0 <= 1)) {
                        continue;
                    }
                    return None;
                }
                Ev::Heard(addr, kind) => match self.slots.get(&addr) {
                    Some(Slot::Have(dev)) => return Some(Sight { dev: dev.clone(), device: None }),
                    Some(Slot::Asking) => {}
                    Some(Slot::Failed(t)) if t.elapsed() < RETRY => {}
                    _ => {
                        self.slots.insert(addr, Slot::Asking);
                        let (adapter, tx) = (self.adapter.clone(), self.tx.clone());
                        tokio::spawn(async move {
                            let d = make(&adapter, addr, kind).await;
                            if let Err(e) = &d {
                                log::debug!("蓝牙：要不到设备对象：{e}");
                            }
                            let _ = tx.send(Ev::Made(addr, d.ok()));
                        });
                    }
                },
                Ev::Made(addr, Some(d)) => {
                    let dev = d.id().to_string();
                    self.slots.insert(addr, Slot::Have(dev.clone()));
                    return Some(Sight { dev, device: Some(d) });
                }
                Ev::Made(addr, None) => {
                    self.slots.insert(addr, Slot::Failed(Instant::now()));
                    self.slots.retain(|_, s| !matches!(s, Slot::Failed(t) if t.elapsed() > RETRY * 3));
                }
            }
        }
    }
}

impl Drop for Scanner {
    fn drop(&mut self) {
        self.stop();
    }
}
