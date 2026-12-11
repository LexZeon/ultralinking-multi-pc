//! Mac 被连（peripheral）：CoreBluetooth 的 CBPeripheralManager。
//! 所有 CoreBluetooth 对象只在一条串行队列上碰（回调也在这条队列上），Rust 这边要发数据时把活儿派过去。
//!
//! 注意：程序的 Info.plist 里必须有 NSBluetoothAlwaysUsageDescription，否则一碰 CoreBluetooth 系统就把程序杀掉。
//! 所以先查 Info.plist（开发时直接跑的二进制没有 Info.plist），没有就不开蓝牙。

use super::{bridge, BtEvent, PeripheralState, INFO, RX, SERVICE, TX};
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::{define_class, msg_send, Message, rc::Retained, runtime::AnyObject, runtime::ProtocolObject, AnyThread, DefinedClass};
use objc2_core_bluetooth::{
    CBATTError, CBATTRequest, CBAdvertisementDataServiceUUIDsKey, CBAttributePermissions, CBCentral, CBCharacteristic, CBCharacteristicProperties, CBManager, CBManagerAuthorization, CBManagerState, CBMutableCharacteristic,
    CBMutableService, CBPeripheralManager, CBPeripheralManagerConnectionLatency, CBPeripheralManagerDelegate, CBPeripheralManagerOptionShowPowerAlertKey, CBService, CBUUID,
};
use objc2_foundation::{NSArray, NSBundle, NSData, NSDictionary, NSError, NSNumber, NSObject, NSObjectProtocol, NSString};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, OnceLock},
};
use tokio::sync::{mpsc::UnboundedSender, oneshot, watch};

fn queue() -> &'static DispatchQueue {
    static Q: OnceLock<DispatchRetained<DispatchQueue>> = OnceLock::new();
    Q.get_or_init(|| DispatchQueue::new("dev.ultralinking.bluetooth", None))
}

struct Sess {
    central: Retained<CBCentral>,
    inbound: UnboundedSender<Vec<u8>>,
    outq: VecDeque<(Vec<u8>, oneshot::Sender<bool>)>,
    gen: u64,
}

struct St {
    manager: Option<Retained<CBPeripheralManager>>,
    tx: Option<Retained<CBMutableCharacteristic>>,
    added: bool,
    info: Vec<u8>,
    sessions: HashMap<String, Sess>,
    gen: u64,
    events: UnboundedSender<BtEvent>,
    state: watch::Sender<PeripheralState>,
    rt: tokio::runtime::Handle,
}

/// 只在 queue() 上用
unsafe impl Send for St {}

type Shared = Arc<Mutex<St>>;

struct Ivars {
    st: Shared,
}

fn uuid(s: &str) -> Retained<CBUUID> {
    unsafe { CBUUID::UUIDWithString(&NSString::from_str(s)) }
}

fn is(ch: &CBCharacteristic, s: &str) -> bool {
    unsafe { ch.UUID().UUIDString() }.to_string().eq_ignore_ascii_case(s)
}

fn central_id(c: &CBCentral) -> String {
    unsafe { c.identifier().UUIDString() }.to_string()
}

/// 把排着队的通知尽量发出去；系统队列满了就停，等 peripheralManagerIsReadyToUpdateSubscribers 再来
fn drain(st: &mut St) {
    let (Some(m), Some(tx)) = (st.manager.clone(), st.tx.clone()) else { return };
    for s in st.sessions.values_mut() {
        while let Some((pkt, _)) = s.outq.front() {
            let data = NSData::with_bytes(pkt);
            let to = NSArray::from_retained_slice(&[s.central.clone()]);
            let ok = unsafe { m.updateValue_forCharacteristic_onSubscribedCentrals(&data, &tx, Some(&to)) };
            if !ok {
                break;
            }
            let (_, done) = s.outq.pop_front().unwrap();
            let _ = done.send(true);
        }
    }
}

fn setup(st: &mut St) {
    let Some(m) = st.manager.clone() else { return };
    if st.added {
        return;
    }
    st.added = true;
    unsafe {
        let info = CBMutableCharacteristic::initWithType_properties_value_permissions(
            CBMutableCharacteristic::alloc(),
            &uuid(INFO),
            CBCharacteristicProperties::Read,
            Some(&NSData::with_bytes(&st.info)),
            CBAttributePermissions::Readable,
        );
        let rx = CBMutableCharacteristic::initWithType_properties_value_permissions(
            CBMutableCharacteristic::alloc(),
            &uuid(RX),
            CBCharacteristicProperties::WriteWithoutResponse | CBCharacteristicProperties::Write,
            None,
            CBAttributePermissions::Writeable,
        );
        let tx = CBMutableCharacteristic::initWithType_properties_value_permissions(CBMutableCharacteristic::alloc(), &uuid(TX), CBCharacteristicProperties::Notify, None, CBAttributePermissions::Readable);
        let svc = CBMutableService::initWithType_primary(CBMutableService::alloc(), &uuid(SERVICE), true);
        let chars: Retained<NSArray<CBCharacteristic>> = NSArray::from_retained_slice(&[Retained::into_super(info), Retained::into_super(rx), Retained::into_super(tx.clone())]);
        svc.setCharacteristics(Some(&chars));
        st.tx = Some(tx);
        m.addService(&svc);
    }
}

fn close_all(st: &mut St) {
    st.sessions.clear(); // 丢掉 inbound → 上层读到结尾；排队的发送都返回失败
}

fn on_subscribe(shared: &Shared, central: &CBCentral) {
    let mut st = shared.lock().unwrap();
    let id = central_id(central);
    st.gen += 1;
    let gen = st.gen;
    let (in_tx, in_rx) = tokio::sync::mpsc::unbounded_channel();
    // 同一台电脑重新订阅：旧的会话作废
    st.sessions.insert(id.clone(), Sess { central: central.retain(), inbound: in_tx, outq: VecDeque::new(), gen });
    if let Some(m) = &st.manager {
        // 键鼠要快：请对方用最短的连接间隔
        unsafe { m.setDesiredConnectionLatency_forCentral(CBPeripheralManagerConnectionLatency::Low, central) };
    }
    let mtu = unsafe { central.maximumUpdateValueLength() };
    let (s1, s2) = (shared.clone(), shared.clone());
    let id2 = id.clone();
    let send: super::SendFn = Box::new(move |pkt| {
        let (done, wait) = oneshot::channel();
        let sh = s1.clone();
        let id = id.clone();
        queue().exec_async(move || {
            let mut st = sh.lock().unwrap();
            if let Some(s) = st.sessions.get_mut(&id).filter(|s| s.gen == gen) {
                s.outq.push_back((pkt, done));
                drain(&mut st);
            }
        });
        Box::pin(async move { wait.await.unwrap_or(false) })
    });
    let on_close = Box::new(move || {
        queue().exec_async(move || {
            let mut st = s2.lock().unwrap();
            if st.sessions.get(&id2).is_some_and(|s| s.gen == gen) {
                st.sessions.remove(&id2);
            }
        });
    });
    let _g = st.rt.enter();
    let stream = bridge(mtu, send, in_rx, on_close);
    let _ = st.events.send(BtEvent::Incoming(stream));
}

define_class!(
    #[unsafe(super(NSObject))]
    #[ivars = Ivars]
    struct PeripheralDelegate;

    unsafe impl NSObjectProtocol for PeripheralDelegate {}

    unsafe impl CBPeripheralManagerDelegate for PeripheralDelegate {
        #[unsafe(method(peripheralManagerDidUpdateState:))]
        fn did_update_state(&self, peripheral: &CBPeripheralManager) {
            let mut st = self.ivars().st.lock().unwrap();
            let state = unsafe { peripheral.state() };
            let ps = if state == CBManagerState::PoweredOn {
                setup(&mut st);
                if unsafe { peripheral.isAdvertising() } { PeripheralState::Advertising } else { PeripheralState::Starting }
            } else if state == CBManagerState::PoweredOff {
                close_all(&mut st);
                // 关了再开要重新加服务
                st.added = false;
                PeripheralState::Off
            } else if state == CBManagerState::Unauthorized {
                close_all(&mut st);
                PeripheralState::Denied
            } else if state == CBManagerState::Unsupported {
                PeripheralState::Unsupported
            } else {
                close_all(&mut st);
                st.added = false;
                PeripheralState::Starting
            };
            let _ = st.state.send(ps);
        }

        #[unsafe(method(peripheralManager:didAddService:error:))]
        fn did_add_service(&self, peripheral: &CBPeripheralManager, _service: &CBService, error: Option<&NSError>) {
            if let Some(e) = error {
                log::info!("蓝牙服务加不上：{e:?}");
                let _ = self.ivars().st.lock().unwrap().state.send(PeripheralState::Unsupported);
                return;
            }
            unsafe {
                let uuids: Retained<NSArray<CBUUID>> = NSArray::from_retained_slice(&[uuid(SERVICE)]);
                let v: Retained<AnyObject> = uuids.into();
                let ad: Retained<NSDictionary<NSString, AnyObject>> = NSDictionary::from_retained_objects(&[CBAdvertisementDataServiceUUIDsKey], &[v]);
                peripheral.startAdvertising(Some(&ad));
            }
        }

        #[unsafe(method(peripheralManagerDidStartAdvertising:error:))]
        fn did_start_advertising(&self, _peripheral: &CBPeripheralManager, error: Option<&NSError>) {
            let st = self.ivars().st.lock().unwrap();
            if let Some(e) = error {
                log::info!("蓝牙广播开不了：{e:?}");
                let _ = st.state.send(PeripheralState::Unsupported);
            } else {
                log::info!("蓝牙：开始广播");
                let _ = st.state.send(PeripheralState::Advertising);
            }
        }

        #[unsafe(method(peripheralManager:central:didSubscribeToCharacteristic:))]
        fn did_subscribe(&self, _peripheral: &CBPeripheralManager, central: &CBCentral, characteristic: &CBCharacteristic) {
            if is(characteristic, TX) {
                on_subscribe(&self.ivars().st, central);
            }
        }

        #[unsafe(method(peripheralManager:central:didUnsubscribeFromCharacteristic:))]
        fn did_unsubscribe(&self, _peripheral: &CBPeripheralManager, central: &CBCentral, characteristic: &CBCharacteristic) {
            if is(characteristic, TX) {
                self.ivars().st.lock().unwrap().sessions.remove(&central_id(central));
            }
        }

        #[unsafe(method(peripheralManager:didReceiveReadRequest:))]
        fn did_read(&self, peripheral: &CBPeripheralManager, request: &CBATTRequest) {
            // INFO 是固定值，系统自己答；走到这里的都是不支持的读
            unsafe { peripheral.respondToRequest_withResult(request, CBATTError::ReadNotPermitted) };
        }

        #[unsafe(method(peripheralManager:didReceiveWriteRequests:))]
        fn did_write(&self, peripheral: &CBPeripheralManager, requests: &NSArray<CBATTRequest>) {
            let st = self.ivars().st.lock().unwrap();
            for r in requests.iter() {
                let ch = unsafe { r.characteristic() };
                if !is(&ch, RX) {
                    continue;
                }
                let id = central_id(&*unsafe { r.central() });
                if let (Some(s), Some(v)) = (st.sessions.get(&id), unsafe { r.value() }) {
                    let _ = s.inbound.send(v.to_vec());
                }
            }
            // 要回执的写：对整批回一次（不要回执的写，系统会忽略）
            if let Some(first) = requests.firstObject() {
                unsafe { peripheral.respondToRequest_withResult(&first, CBATTError::Success) };
            }
        }

        #[unsafe(method(peripheralManagerIsReadyToUpdateSubscribers:))]
        fn ready(&self, _peripheral: &CBPeripheralManager) {
            drain(&mut self.ivars().st.lock().unwrap());
        }
    }
);

impl PeripheralDelegate {
    fn new(st: Shared) -> Retained<Self> {
        let this = Self::alloc().set_ivars(Ivars { st });
        unsafe { msg_send![super(this), init] }
    }
}

/// Info.plist 里有蓝牙用途说明（没有的话碰 CoreBluetooth 会被系统杀掉）
pub(crate) fn usage_described() -> bool {
    NSBundle::mainBundle().objectForInfoDictionaryKey(&NSString::from_str("NSBluetoothAlwaysUsageDescription")).is_some()
}

pub(crate) fn start(info: Vec<u8>, events: UnboundedSender<BtEvent>) -> watch::Receiver<PeripheralState> {
    let (state, rx) = watch::channel(PeripheralState::Starting);
    if !usage_described() {
        log::info!("Info.plist 里没有 NSBluetoothAlwaysUsageDescription（开发版直接跑的二进制？），不开蓝牙");
        let _ = state.send(PeripheralState::Disabled);
        return rx;
    }
    let auth = unsafe { CBManager::authorization_class() };
    if auth == CBManagerAuthorization::Denied || auth == CBManagerAuthorization::Restricted {
        let _ = state.send(PeripheralState::Denied);
        return rx;
    }
    let rt = tokio::runtime::Handle::current();
    let shared: Shared = Arc::new(Mutex::new(St { manager: None, tx: None, added: false, info, sessions: HashMap::new(), gen: 0, events, state, rt }));
    queue().exec_async(move || {
        let delegate = PeripheralDelegate::new(shared.clone());
        let manager = unsafe {
            let off: Retained<AnyObject> = NSNumber::numberWithBool(false).into();
            let opts: Retained<NSDictionary<NSString, AnyObject>> = NSDictionary::from_retained_objects(&[CBPeripheralManagerOptionShowPowerAlertKey], &[off]);
            CBPeripheralManager::initWithDelegate_queue_options(CBPeripheralManager::alloc(), Some(ProtocolObject::from_ref(&*delegate)), Some(queue()), Some(&opts))
        };
        shared.lock().unwrap().manager = Some(manager);
        // 管理器只弱引用代理：让它一直活着（进程结束为止）
        std::mem::forget(delegate);
    });
    rx
}
