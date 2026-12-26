//! Windows 的扫描。不用 bluest 自带的：它每收到一个广播包就按地址建一次设备对象（同一台一秒好几次、整天不停），
//! 每次都要去问系统的设备关联服务（DeviceAssociationService）。12-26 LexZeon 上这个服务占了约 27 GB。
//! 这里同一个地址只建一次，拿着用；很久没再看到的丢掉。

use bluest::{Adapter, Device, DeviceId};
use std::{
    collections::HashMap,
    os::windows::ffi::OsStringExt,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};
use windows::{
    core::{Ref, GUID},
    Devices::Bluetooth::{
        Advertisement::{BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementType, BluetoothLEAdvertisementWatcher, BluetoothLEAdvertisementWatcherStoppedEventArgs, BluetoothLEScanningMode},
        BluetoothAddressType, BluetoothLEDevice,
    },
    Foundation::TypedEventHandler,
};

/// 同一个地址最多这么久往上报一次
const EVERY: Duration = Duration::from_secs(2);
/// 建不出设备对象的地址隔这么久再试
const RETRY: Duration = Duration::from_secs(30);

enum Slot {
    Ready(Device, Instant),
    Failed(Instant),
}

/// 地址 → 设备对象，跨多轮扫描留着
#[derive(Default)]
pub(super) struct Cache {
    map: HashMap<u64, Slot>,
    packets: Arc<AtomicU64>,
    made: u64,
    told: Option<Instant>,
}

impl Cache {
    /// 丢掉很久没看到的（对方每十几分钟换一次随机地址，旧地址不会再出现）
    pub(super) fn prune(&mut self, keep: Duration) {
        self.map.retain(|_, s| match s {
            Slot::Ready(_, t) | Slot::Failed(t) => t.elapsed() < keep,
        });
        if self.told.is_none_or(|t| t.elapsed() > Duration::from_secs(1800)) {
            self.told = Some(Instant::now());
            log::info!("蓝牙扫描：到现在收到 {} 个广播，建过 {} 个设备对象，拿着 {} 个", self.packets.load(Relaxed), self.made, self.map.len());
        }
    }
}

type Found = (u64, BluetoothAddressType);

pub(super) struct Scan {
    watcher: BluetoothLEAdvertisementWatcher,
    rx: UnboundedReceiver<Found>,
}

impl Drop for Scan {
    fn drop(&mut self) {
        let _ = self.watcher.Stop();
    }
}

impl Scan {
    pub(super) fn start(service: u128, cache: &Cache) -> windows::core::Result<Scan> {
        let (tx, rx) = unbounded_channel::<Found>();
        // 停了（蓝牙关了之类）就把发送端丢掉，next 返回 None
        let tx = Arc::new(Mutex::new(Some(tx)));
        let last: Mutex<HashMap<u64, Instant>> = Mutex::default();
        let packets = cache.packets.clone();
        let watcher = BluetoothLEAdvertisementWatcher::new()?;
        watcher.SetScanningMode(BluetoothLEScanningMode::Active)?;
        // 老系统没有扩展广播，设不了就算了
        let _ = watcher.SetAllowExtendedAdvertisements(true);
        watcher.AdvertisementFilter()?.Advertisement()?.ServiceUuids()?.Append(GUID::from_u128(service))?;
        let t = tx.clone();
        watcher.Received(&TypedEventHandler::new(move |_: Ref<BluetoothLEAdvertisementWatcher>, args: Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
            let Some(a) = args.as_ref() else { return Ok(()) };
            packets.fetch_add(1, Relaxed);
            if a.AdvertisementType()? == BluetoothLEAdvertisementType::NonConnectableUndirected {
                return Ok(());
            }
            let addr = a.BluetoothAddress()?;
            {
                let mut l = last.lock().unwrap();
                if l.get(&addr).is_some_and(|t| t.elapsed() < EVERY) {
                    return Ok(());
                }
                if l.len() > 256 {
                    l.clear();
                }
                l.insert(addr, Instant::now());
            }
            let kind = a.BluetoothAddressType().unwrap_or(BluetoothAddressType::Unspecified);
            if let Some(tx) = t.lock().unwrap().as_ref() {
                let _ = tx.send((addr, kind));
            }
            Ok(())
        }))?;
        watcher.Stopped(&TypedEventHandler::new(move |_: Ref<BluetoothLEAdvertisementWatcher>, _: Ref<BluetoothLEAdvertisementWatcherStoppedEventArgs>| {
            tx.lock().unwrap().take();
            Ok(())
        }))?;
        watcher.Start()?;
        Ok(Scan { watcher, rx })
    }

    /// 下一个看到的地址；None = 扫描停了
    pub(super) async fn next(&mut self) -> Option<Found> {
        self.rx.recv().await
    }
}

/// 这个地址的设备对象：建过就用原来的
pub(super) async fn device(adapter: &Adapter, cache: &mut Cache, (addr, kind): Found) -> Option<Device> {
    match cache.map.get_mut(&addr) {
        Some(Slot::Ready(d, seen)) => {
            *seen = Instant::now();
            return Some(d.clone());
        }
        Some(Slot::Failed(t)) if t.elapsed() < RETRY => return None,
        _ => {}
    }
    cache.made += 1;
    let r = tokio::time::timeout(Duration::from_secs(5), make(adapter, addr, kind)).await.unwrap_or_else(|_| Err("timeout".into()));
    match r {
        Ok(d) => {
            cache.map.insert(addr, Slot::Ready(d.clone(), Instant::now()));
            Some(d)
        }
        Err(e) => {
            log::debug!("蓝牙：建不出设备对象：{e}");
            cache.map.insert(addr, Slot::Failed(Instant::now()));
            None
        }
    }
}

async fn make(adapter: &Adapter, addr: u64, kind: BluetoothAddressType) -> Result<Device, String> {
    let s = |e: windows::core::Error| e.to_string();
    let op = if kind == BluetoothAddressType::Unspecified {
        BluetoothLEDevice::FromBluetoothAddressAsync(addr)
    } else {
        BluetoothLEDevice::FromBluetoothAddressWithBluetoothAddressTypeAsync(addr, kind)
    }
    .map_err(s)?;
    // 在 open_device 拿到它自己的那份之前一直拿着，系统才认得这个编号
    let raw = op.await.map_err(s)?;
    let id = std::ffi::OsString::from_wide(&raw.DeviceId().map_err(s)?);
    let id: DeviceId = serde_json::to_value(&id).and_then(serde_json::from_value).map_err(|e| e.to_string())?;
    let d = adapter.open_device(&id).await.map_err(|e| e.to_string());
    drop(raw);
    d
}
