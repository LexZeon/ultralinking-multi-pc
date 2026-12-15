//! Windows 被连（peripheral）：WinRT 的 GattServiceProvider。
//! 需要蓝牙网卡支持「外围设备角色」（近几年的网卡基本都支持）；不支持时本机只能去连别人。

use super::{bridge, BtEvent, PeripheralState, INFO, RX, SERVICE, TX};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{mpsc::UnboundedSender, watch};
use windows::{
    core::{Ref, GUID},
    Devices::{
        Bluetooth::{
            BluetoothAdapter, BluetoothError,
            GenericAttributeProfile::{
                GattCharacteristicProperties, GattCommunicationStatus, GattLocalCharacteristic, GattLocalCharacteristicParameters, GattProtectionLevel, GattServiceProvider, GattServiceProviderAdvertisementStatus,
                GattServiceProviderAdvertisementStatusChangedEventArgs, GattServiceProviderAdvertisingParameters, GattSubscribedClient, GattWriteOption, GattWriteRequestedEventArgs,
            },
        },
        Radios::RadioState,
    },
    Foundation::TypedEventHandler,
    Storage::Streams::{DataReader, DataWriter, IBuffer},
};

fn guid(s: &str) -> GUID {
    GUID::from_u128(u128::from_str_radix(&s.replace('-', ""), 16).unwrap())
}

fn buffer(b: &[u8]) -> windows::core::Result<IBuffer> {
    let w = DataWriter::new()?;
    w.WriteBytes(b)?;
    w.DetachBuffer()
}

fn bytes(b: &IBuffer) -> windows::core::Result<Vec<u8>> {
    let r = DataReader::FromBuffer(b)?;
    let mut v = vec![0u8; b.Length()? as usize];
    r.ReadBytes(&mut v)?;
    Ok(v)
}

struct Sess {
    inbound: UnboundedSender<Vec<u8>>,
    gen: u64,
}

#[derive(Default)]
struct Sessions {
    map: HashMap<String, Sess>,
    gen: u64,
}

fn client_id(c: &GattSubscribedClient) -> windows::core::Result<String> {
    Ok(c.Session()?.DeviceId()?.Id()?.to_string())
}

/// 订阅的人变了：新来的开会话，走掉的关会话
fn clients_changed(tx: &GattLocalCharacteristic, sessions: &Arc<Mutex<Sessions>>, events: &UnboundedSender<BtEvent>, rt: &tokio::runtime::Handle) -> windows::core::Result<()> {
    let clients = tx.SubscribedClients()?;
    let mut now: HashMap<String, GattSubscribedClient> = HashMap::new();
    for c in clients {
        if let Ok(id) = client_id(&c) {
            now.insert(id, c);
        }
    }
    let mut s = sessions.lock().unwrap();
    s.map.retain(|id, _| now.contains_key(id));
    for (id, client) in now {
        if s.map.contains_key(&id) {
            continue;
        }
        s.gen += 1;
        let gen = s.gen;
        let (in_tx, in_rx) = tokio::sync::mpsc::unbounded_channel();
        s.map.insert(id.clone(), Sess { inbound: in_tx, gen });
        let mtu = client.MaxNotificationSize().map(|n| n as usize).unwrap_or(20);
        let ch = tx.clone();
        let send: super::SendFn = Box::new(move |pkt| {
            let (ch, client) = (ch.clone(), client.clone());
            Box::pin(async move {
                // IBuffer 不能跨线程：在 await 之前用完丢掉
                let op = {
                    let Ok(buf) = buffer(&pkt) else { return false };
                    let Ok(op) = ch.NotifyValueForSubscribedClientAsync(&buf, &client) else { return false };
                    op
                };
                matches!(op.await.and_then(|r| r.Status()), Ok(GattCommunicationStatus::Success))
            })
        });
        let sh = sessions.clone();
        let on_close = Box::new(move || {
            let mut s = sh.lock().unwrap();
            if s.map.get(&id).is_some_and(|x| x.gen == gen) {
                s.map.remove(&id);
            }
        });
        let _g = rt.enter();
        let _ = events.send(BtEvent::Incoming(bridge(mtu, send, in_rx, on_close)));
    }
    Ok(())
}

fn on_write(args: &GattWriteRequestedEventArgs, sessions: &Arc<Mutex<Sessions>>) -> windows::core::Result<()> {
    let deferral = args.GetDeferral()?;
    let id = args.Session()?.DeviceId()?.Id()?.to_string();
    let req = args.GetRequestAsync()?.join()?;
    let v = bytes(&req.Value()?)?;
    if let Some(s) = sessions.lock().unwrap().map.get(&id) {
        let _ = s.inbound.send(v);
    }
    if req.Option()? == GattWriteOption::WriteWithResponse {
        req.Respond()?;
    }
    deferral.Complete()
}

async fn local_char(provider: &GattServiceProvider, uuid: &str, props: GattCharacteristicProperties, value: Option<&[u8]>) -> windows::core::Result<GattLocalCharacteristic> {
    let p = GattLocalCharacteristicParameters::new()?;
    p.SetCharacteristicProperties(props)?;
    p.SetReadProtectionLevel(GattProtectionLevel::Plain)?;
    p.SetWriteProtectionLevel(GattProtectionLevel::Plain)?;
    if let Some(v) = value {
        p.SetStaticValue(&buffer(v)?)?;
    }
    let r = provider.Service()?.CreateCharacteristicAsync(guid(uuid), &p)?.await?;
    if r.Error()? != BluetoothError::Success {
        return Err(windows::core::Error::new(windows::core::HRESULT(-1), format!("{:?}", r.Error()?)));
    }
    r.Characteristic()
}

/// 建好服务、开始广播。返回的东西要一直拿着，丢掉就停止
async fn serve(info: &[u8], events: &UnboundedSender<BtEvent>, state: &watch::Sender<PeripheralState>) -> windows::core::Result<(GattServiceProvider, GattLocalCharacteristic, GattLocalCharacteristic, Arc<Mutex<Sessions>>)> {
    let r = GattServiceProvider::CreateAsync(guid(SERVICE))?.await?;
    if r.Error()? != BluetoothError::Success {
        return Err(windows::core::Error::new(windows::core::HRESULT(-1), format!("{:?}", r.Error()?)));
    }
    let provider = r.ServiceProvider()?;
    let _info = local_char(&provider, INFO, GattCharacteristicProperties::Read, Some(info)).await?;
    let rx = local_char(&provider, RX, GattCharacteristicProperties::WriteWithoutResponse | GattCharacteristicProperties::Write, None).await?;
    let tx = local_char(&provider, TX, GattCharacteristicProperties::Notify, None).await?;
    let sessions: Arc<Mutex<Sessions>> = Arc::default();
    let rt = tokio::runtime::Handle::current();
    {
        let sessions = sessions.clone();
        rx.WriteRequested(&TypedEventHandler::new(move |_: Ref<GattLocalCharacteristic>, args: Ref<GattWriteRequestedEventArgs>| {
            if let Some(a) = args.as_ref() {
                if let Err(e) = on_write(a, &sessions) {
                    log::debug!("蓝牙写入处理失败：{e}");
                }
            }
            Ok(())
        }))?;
    }
    {
        let (sessions, events) = (sessions.clone(), events.clone());
        tx.SubscribedClientsChanged(&TypedEventHandler::new(move |sender: Ref<GattLocalCharacteristic>, _| {
            if let Some(ch) = sender.as_ref() {
                if let Err(e) = clients_changed(ch, &sessions, &events, &rt) {
                    log::debug!("蓝牙订阅变化处理失败：{e}");
                }
            }
            Ok(())
        }))?;
    }
    {
        let state = state.clone();
        provider.AdvertisementStatusChanged(&TypedEventHandler::new(move |_: Ref<GattServiceProvider>, args: Ref<GattServiceProviderAdvertisementStatusChangedEventArgs>| {
            if let Some(a) = args.as_ref() {
                let st = a.Status()?;
                log::info!("蓝牙广播状态：{st:?}");
                if st == GattServiceProviderAdvertisementStatus::Started || st == GattServiceProviderAdvertisementStatus::StartedWithoutAllAdvertisementData {
                    let _ = state.send(PeripheralState::Advertising);
                } else if st == GattServiceProviderAdvertisementStatus::Aborted {
                    let _ = state.send(PeripheralState::Starting);
                }
            }
            Ok(())
        }))?;
    }
    let params = GattServiceProviderAdvertisingParameters::new()?;
    params.SetIsConnectable(true)?;
    params.SetIsDiscoverable(true)?;
    provider.StartAdvertisingWithParameters(&params)?;
    Ok((provider, rx, tx, sessions))
}

async fn run(info: Vec<u8>, events: UnboundedSender<BtEvent>, state: watch::Sender<PeripheralState>) {
    let adapter = match BluetoothAdapter::GetDefaultAsync() {
        Ok(op) => op.await.ok(),
        Err(_) => None,
    };
    let Some(adapter) = adapter else {
        let _ = state.send(PeripheralState::Unsupported);
        return;
    };
    if !adapter.IsPeripheralRoleSupported().unwrap_or(false) {
        log::info!("这块蓝牙网卡不支持被连（外围设备角色），本机只能去连别人");
        let _ = state.send(PeripheralState::Unsupported);
        return;
    }
    let radio = match adapter.GetRadioAsync() {
        Ok(op) => op.await.ok(),
        Err(_) => None,
    };
    let on = || radio.as_ref().map(|r| r.State().ok() == Some(RadioState::On)).unwrap_or(true);
    loop {
        while !on() {
            let _ = state.send(PeripheralState::Off);
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        let _ = state.send(PeripheralState::Starting);
        match serve(&info, &events, &state).await {
            Ok((provider, _rx, _tx, sessions)) => {
                while on() {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
                let _ = provider.StopAdvertising();
                sessions.lock().unwrap().map.clear();
            }
            Err(e) => {
                log::info!("蓝牙服务开不了：{e}");
                let _ = state.send(PeripheralState::Unsupported);
                // 可能是蓝牙刚打开还没就绪：过一会儿再试
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        }
    }
}

pub(crate) fn start(info: Vec<u8>, events: UnboundedSender<BtEvent>) -> watch::Receiver<PeripheralState> {
    let (state, rx) = watch::channel(PeripheralState::Starting);
    tokio::spawn(run(info, events, state));
    rx
}
