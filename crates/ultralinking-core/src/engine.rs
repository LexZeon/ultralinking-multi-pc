//! 引擎：把发现、配对、连接、排列、键鼠交接串起来。单个任务按顺序处理所有事件，状态不用加锁。
//!
//! 交接规则（和面板一致）：只有排列里挨着的屏之间光标才能穿过去；用户断开的连接不走。
//! 控制方 = 键鼠真正插着的那台。光标推出本机通往别的电脑的边 → 本机冻结隐藏光标、把键鼠转发过去；
//! 被控方光标推出它的边 → 告诉控制方落到哪（回控制方自己，或者继续交给第三台）。

use crate::bluetooth::{self, BtEvent, BtState};
use crate::discovery::{self, Beacon, Seen};
use crate::geometry::{DeviceInfo, Display, World};
use crate::input::{Captured, Hub, Injector, Platform};
use crate::keymap;
use crate::switch::{EdgeGate, SwitchCfg, Verdict};
use crate::net::{self, Link, Via, Wire};
use crate::perms::{self, PermState};
#[path = "engine_agent.rs"]
mod agent_impl;
pub use agent_impl::{AgentCmd, AgentOp};
#[path = "engine_files.rs"]
mod files_impl;
#[path = "engine_clip.rs"]
mod clip_impl;
use clip_impl::ClipReq;
#[path = "engine_power.rs"]
mod power_impl;
#[path = "engine_skip.rs"]
mod skip_impl;

use crate::proto::{Msg, SwitchMsg, VERSION_SWITCH, VERSION, VERSION_COLLAB, VERSION_KB_FOLLOW, VERSION_KB_ONLY, VERSION_PERMS, VERSION_RACE, VERSION_SHOWING, VERSION_UDP, VERSION_WATCH};
use crate::screen::{self, Frame, Screen, Stream, Want};
use crate::store::{device_id, hex, now_ms, PeerRecord, Store};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

pub const DEFAULT_PORT: u16 = 47821;
/// 这么久没收到对方任何消息就当断线（睡眠、拔网线、Wi-Fi 切换）
const DEAD_AFTER: Duration = Duration::from_millis(3500);
const FOUND_TTL: Duration = Duration::from_secs(12);
const PAIR_TTL: Duration = Duration::from_secs(120);
const PAIR_LOCKOUT: Duration = Duration::from_secs(600);
const PAIR_MAX_FAILS: usize = 5;
const DIAL_TIMEOUT: Duration = Duration::from_millis(1500);
/// 蓝牙上这么久没再看到就不拿它去连
const BT_FRESH: Duration = Duration::from_secs(30);
/// 走蓝牙时剪贴板文字最多这么大（蓝牙一秒几十 KB，太大会把键鼠堵住）
const BT_CLIP_MAX: usize = 64 * 1024;

pub struct Config {
    pub dir: PathBuf,
    pub name: String,
    /// TCP 监听端口；被占用时自动换一个，通过发现服务告诉别人
    pub port: u16,
    /// UDP 广播端口；0 = 不用广播
    pub beacon_port: u16,
    pub mdns: bool,
    pub clipboard: bool,
    pub platform: Arc<dyn Platform>,
    pub notify: Box<dyn Fn(Notice) + Send + Sync>,
    /// 本机控制接口（127.0.0.1，令牌在 dir/control.json），给命令行和 agent 用
    pub control: bool,
    /// 截屏（看屏功能）
    pub screen: Arc<dyn Screen>,
    /// 应用层补充的权限（Windows 防火墙等）
    pub extra_perms: Arc<dyn perms::Extra>,
    /// 控制接口的地址再写一份到用户目录 ~/.ultralinking/（正式程序打开；见 control::home_file）
    pub control_home: bool,
    /// 蓝牙通道（和局域网同时用；没有蓝牙的电脑自动跳过）
    pub bluetooth: bool,
    /// 模拟器用：告诉对方往这个端口发 UDP（中间隔一个模拟 Wi-Fi 的转发器）
    #[doc(hidden)]
    pub udp_announce: Option<u16>,
    /// 测试用：用内存里的剪贴板代替系统剪贴板
    #[doc(hidden)]
    pub clip_board: Option<crate::clipboard::Memory>,
}

impl Config {
    pub fn new(dir: PathBuf, name: String, platform: Arc<dyn Platform>, notify: Box<dyn Fn(Notice) + Send + Sync>) -> Config {
        Config { dir, name, port: DEFAULT_PORT, beacon_port: discovery::BEACON_PORT, mdns: true, clipboard: true, platform, notify, control: true, control_home: false, screen: screen::native(), extra_perms: Arc::new(perms::NoExtra), bluetooth: true, udp_announce: None, clip_board: None }
    }
}

/// 给界面的通知
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Notice {
    /// 电脑列表或在线状态变了
    Devices,
    /// 别的电脑开 / 关了协同，本机跟着变了（托盘和界面要更新）
    Collab { on: bool },
    /// 别的电脑改了共用偏好（语言）：本机跟着变
    Prefs,
    /// 命令行改了只属于本机的设置（比如蓝框开关）：界面照着改、存在本机
    LocalPref { key: String, value: serde_json::Value },
    /// 没能把「给别的电脑用」的屏从桌面上摘掉（比如只剩这一块屏）
    ParkFailed,
    /// 显示器还不知道本机是哪一路输入：请用户按一下显示器的输入按钮切过来（done=false）；记住了（done=true）
    InputLearn { display: String, done: bool },
    /// 启用接着但没启用的显示器做完了
    IdleEnabled { ok: bool },
    /// 附近未配对的电脑变了
    Found,
    /// 别的电脑请求配对：把这个码显示在本机屏幕上
    PairCode { code: String, peer: String },
    /// 本机发起的配对：对方屏幕上已经出现配对码，请用户在这里输入
    PairWaiting { peer: String },
    PairDone { ok: bool, peer: String, reason: Option<String> },
    /// 本机键鼠现在在哪台电脑上（None = 本机）
    Focus { dev: Option<String>, name: Option<String> },
    /// 本机键盘跟去了哪台电脑（None = 回到本机）。鼠标还在本机
    Keyboard { dev: Option<String>, name: Option<String> },
    /// 本机正被哪台电脑操控（None = 没有）
    ControlledBy { dev: Option<String>, name: Option<String> },
    /// 排列被别的电脑改了
    Layout,
    /// Mac：辅助功能权限
    Permission { ok: bool },
    /// 看屏失败：offline / collabOff / permission（那台 Mac 没给屏幕录制）/ noDisplay
    WatchError { dev: String, display: String, reason: String },
    /// 本机正被这些电脑看着（空 = 没人看）。界面据此在屏幕四周亮边框
    Watched { names: Vec<String> },
    /// 别的电脑想看本机屏幕，但本机（Mac）还没给屏幕录制权限：系统授权框已弹出
    ScreenPermissionNeeded { by: String },
    /// 在总览画面上直接操作那台电脑结束了（对方没开协同、断线、急停）
    ViewEnded { dev: String, reason: String },
    /// 某台电脑（含本机）的权限状态变了
    Perms { dev: String },
    /// 别的电脑请本机弹出某项授权：系统授权框/设置页已经打开，界面要说明是谁请求的、要做什么
    PermRequested { by: String, kind: String },
    /// 本机的 AI 助手正在操作哪台电脑（None = 没有；local = 本机自己）
    AgentDriving { dev: Option<String>, name: Option<String>, local: bool },
    /// AI 助手正经由 by 那台电脑操作本机（None = 停了）
    AgentHere { by: Option<String> },
    /// 给助手的授权变了（面板、命令行、急停、到期）
    AgentAccess,
    /// 急停把助手的「操作」授权降成了「只看」
    AgentStopped,
    /// 助手请人给授权：打开面板的「助手能做什么」，标出那台（None = 所有电脑）
    AgentAccessRequested { dev: Option<String>, name: Option<String>, level: String, why: String },
    /// 在本机光标周围亮一圈（系统坐标）。kind：find 找光标 / lock 锁住了 / unlock 放开了 / here 热键切到了这台
    Ring { x: i32, y: i32, kind: String },
    /// 本机的光标锁（热键 / 托盘 / 面板）变了
    Locked { on: bool },
    /// 拖放传文件的进度。incoming：本机在收（dev = 文件来自哪台）；否则是本机在总览里发给 dev 的
    Transfer { id: u64, dev: String, name: String, label: String, done: u64, total: u64, state: crate::files::State, incoming: bool, reason: String },
    /// 截屏放进本机剪贴板：好了，或者为什么不行（offline / oldVersion / collabOff / permission / timeout …）
    Shot { dev: String, name: String, ok: bool, reason: String, w: u32, h: u32 },
}

/// 总览画面上的操作（界面 → 核心）
#[derive(serde::Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ViewInput {
    /// 光标移到那块屏的相对位置（0..1）
    Point { display: String, nx: f32, ny: f32 },
    Button { b: u8, down: bool },
    /// 1/120 格，正数 = 向上 / 向右
    Wheel { dx: i32, dy: i32 },
    /// USB HID 键码
    Key { hid: u16, down: bool },
    /// 结束操作：松开所有键，对方收回自己的光标
    End,
    /// 大图切到「操作」/离开「操作」：切到时就开始认 Ctrl+Alt+Esc，不等第一次移动鼠标
    Arm { on: bool },
}

/// 交给界面的一帧
pub struct FrameOut<'a> {
    pub dev: &'a str,
    pub display: &'a str,
    pub frame: &'a Frame,
}

pub type FrameSink = Arc<dyn Fn(FrameOut) + Send + Sync>;

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DeviceView {
    pub id: String,
    pub name: String,
    pub os: String,
    pub online: bool,
    pub local: bool,
    pub displays: Vec<Display>,
    pub rtt_ms: Option<f32>,
    pub addr: Option<String>,
    /// 现在走哪条路：lan（局域网 / Wi-Fi）或 bluetooth；离线为 None
    pub link: Option<&'static str>,
    /// 另一条路也连着、随时顶上（局域网为主时蓝牙热备用）
    pub backup: bool,
    /// 离线电脑上次在线的时间（毫秒时间戳），界面显示「上次在线 X 分钟前」；在线或不知道时为 None
    pub last_seen: Option<u64>,
    /// 这台电脑的系统权限（本机实时；别的电脑是它最后一次同步过来的，离线或旧版本为空）
    pub perms: Vec<PermState>,
    /// 这台电脑上此刻在显示别的电脑的屏（同一块显示器接在两台电脑上、切到了另一路输入），自动识别的
    pub elsewhere: Vec<String>,
    /// 热键编号：修饰键 + 这个数字直达这台（None = 没有编号）
    pub hotkey: Option<u8>,
    /// 线接着、系统却没启用的显示器（型号名）：比如 Windows 设成了「仅电脑屏幕」。只有本机知道
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub idle: Vec<IdleView>,
    /// 在线但暂时不能用、光标跳过它：locked（锁屏）/ asleep（要睡了）/ noControl（没授权、钩子没装上）。离线看 online
    #[serde(skip_serializing_if = "Option::is_none")]
    pub absent: Option<&'static str>,
}

/// 接着但没启用的显示器
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IdleView {
    pub name: String,
    /// 别的在线电脑上正用着同型号的屏（多半就是这一块，切到了那台）：那台的名字
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_on: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct FoundView {
    pub id: String,
    pub name: String,
    pub os: String,
    /// 只在蓝牙上看到（不在同一个网络里）
    pub bluetooth: bool,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub id: String,
    pub collab: bool,
    pub permission: bool,
    pub input: bool,
    pub focus: Option<String>,
    pub controlled_by: Option<String>,
    /// 光标锁在当前所在的那台电脑上（推到屏边不走）
    pub locked: bool,
    /// 本机亮过几次圈、最近一次是什么（find / here / lock / unlock），真机测试看找光标有没有亮在对的电脑上
    pub rings: u64,
    pub last_ring: String,
    /// 本机键盘跟去了哪台电脑（鼠标没动，那台刚被它自己的鼠标点过）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyboard: Option<String>,
    pub port: u16,
    pub pairing: Option<String>,
    /// 钩子诊断：收到的键数、Esc 次数、最近一次 Esc 的修饰键（1 Ctrl 2 Alt 4 Shift 8 Win）、急停是否在拦
    pub hook: Option<serde_json::Value>,
    /// 最近一次光标顶到通往别的电脑的边：交出去了，还是为什么没交（诊断用）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge: Option<serde_json::Value>,
    /// 本机蓝牙：starting / on / centralOnly / off / unsupported / denied
    pub bluetooth: Option<BtState>,
    /// 被控时注入光标的统计（看抽搐是不是光标被拽回）
    pub inject: crate::input::InjectStats,
    /// 引擎主循环卡顿统计
    #[serde(rename = "loop")]
    pub loop_stats: LoopStats,
    /// Windows：Wi-Fi 低延迟模式开着（几块无线网卡）
    pub wifi_low_latency: Option<u32>,
    /// 鼠标位移同时从蓝牙热备用发一份（`ultralinking bt-race`）
    pub bt_race: bool,
    /// 拖放传文件最近几步（诊断）
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub drag: Vec<String>,
    /// 显示器检测（诊断）：靠系统通知还是轮询、收到几次变化、每块共享屏最近读到的输入源
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitors: Option<serde_json::Value>,
    /// 保持唤醒：拿着没有、因为哪几台上有人在用；本机锁着没有
    pub power: serde_json::Value,
    /// 暂时不在的电脑被跳过：本机自己的状态（me）、被跳过的电脑和原因（skipped）
    pub skip: serde_json::Value,
}

#[derive(Default)]
struct Shared {
    devices: Vec<DeviceView>,
    found: Vec<FoundView>,
    layout: Option<serde_json::Value>,
    status: Status,
    sink: Option<FrameSink>,
    edges: Vec<serde_json::Value>,
    prefs: serde_json::Value,
}

enum Cmd {
    SetPref(String, serde_json::Value),
    /// 锁住 / 放开光标（None = 切换）
    Lock(Option<bool>),
    /// 别的电脑交过来的光标在边上停够了没有
    DwellCheck,
    /// 本机状态可能变了（系统说要睡了 / 醒了）：马上看一眼、告诉别的电脑
    SkipTick,
    LocalPref(String, serde_json::Value),
    GameEdge(bool),
    BtRace(bool),
    /// 测试用：从这条（假的）蓝牙链路去连 expect
    TestBtDial(tokio::io::DuplexStream, String),
    /// 摘 / 恢复显示器的线程做完了；failed：失败时那一组屏，不再重试
    ParkDone { failed: Option<Vec<String>> },
    /// 正在等用户按显示器的输入按钮（done=false），或者已经记住了本机这一路（done=true）
    InputLearn { display: String, done: bool },
    /// 本机读显示器输入源的结果变了（见 monitor.rs）
    Showing(crate::monitor::Report),
    /// 读输入源的线程看到本机屏的接口类型（变了才发）
    Links(HashMap<String, crate::monitor::Link>),
    /// 系统说显示器变了（插拔、分辨率、缩放、排列、睡醒）：马上重新看，不等轮询
    DisplaysChanged,
    /// 后台线程读完了显示器：结果、谁要的、花了多少毫秒
    DisplaysRead(Vec<Display>, &'static str, f32, Vec<crate::input::IdleMonitor>),
    /// 把接着但没启用的显示器启用起来（Windows：扩展到这些显示器）
    /// 启用接着没启用的屏：None = 全部（用户按的），Some(型号名) = 只要这些（别的电脑读出切过来了）
    EnableIdle(Option<Vec<String>>),
    /// 启用做完了（成功与否）
    EnableIdleDone(Result<(), String>),
    /// 这些显示器已经为它们自动启用过（见 wake_idle）
    IdleWoken(HashSet<String>),
    SetCollab(bool),
    SetLayout(serde_json::Value),
    Pair(String),
    PairCode(String),
    PairCancel,
    Forget(String),
    TakeControl(String),
    RequestPermissions,
    RequestPerm { dev: String, kind: String },
    RefreshPerms,
    Release,
    TestPush(crate::geometry::Side),
    TestMove(f64, f64),
    Seen(Seen),
    Watch(String, String, Want),
    Unwatch(String, String),
    FrameAck(String, String),
    View(String, ViewInput),
    Agent(AgentCmd, Option<agent_impl::Reply>),
    Shutdown,
    /// `ultralinking probe`：对某台电脑的每条路每 20ms 发一个 Ping，测往返时间和抖动
    Probe { peer: String, ms: u64, watch: bool, reply: tokio::sync::oneshot::Sender<serde_json::Value> },
    ProbeTick,
    ProbeEnd,
    /// 总览：把文件放到那台电脑那块屏的 (nx, ny) 处
    DropFiles { dev: String, display: String, nx: f32, ny: f32, paths: Vec<PathBuf>, reply: tokio::sync::oneshot::Sender<serde_json::Value> },
    CancelXfer(u64),
    Transfers(tokio::sync::oneshot::Sender<serde_json::Value>),
    /// 本机剪贴板概况；put 不为空时先写入（测试用：像人在这台电脑上复制了这些）
    ClipInfo { put: Option<crate::clipboard::Content>, reply: tokio::sync::oneshot::Sender<serde_json::Value> },
    /// 截 dev 的一块屏放进本机剪贴板（save：另存一份）
    ShotClip { dev: String, display: Option<String>, save: Option<PathBuf>, agent: bool, reply: Option<tokio::sync::oneshot::Sender<serde_json::Value>> },
}

#[derive(Clone)]
pub struct Handle {
    tx: UnboundedSender<Ev>,
    shared: Arc<Mutex<Shared>>,
    platform: Arc<dyn Platform>,
    screen: Arc<dyn Screen>,
}

impl Handle {
    fn cmd(&self, c: Cmd) {
        let _ = self.tx.send(Ev::Cmd(c));
    }
    pub fn devices(&self) -> Vec<DeviceView> {
        self.shared.lock().unwrap().devices.clone()
    }
    pub fn found(&self) -> Vec<FoundView> {
        self.shared.lock().unwrap().found.clone()
    }
    pub fn layout(&self) -> Option<serde_json::Value> {
        self.shared.lock().unwrap().layout.clone()
    }
    pub fn status(&self) -> Status {
        let mut s = self.shared.lock().unwrap().status.clone();
        use std::sync::atomic::Ordering::Relaxed;
        s.hook = Some(serde_json::json!({
            "keys": crate::input::KEYS_SEEN.load(Relaxed),
            "revives": crate::input::HOOK_REVIVES.load(Relaxed),
            "esc": crate::input::ESC_SEEN.load(Relaxed),
            "escMods": crate::input::ESC_MODS.load(Relaxed),
            "escWatch": crate::input::ESC_WATCH.load(Relaxed),
            "lastRaw": crate::input::LAST_RAW.iter().map(|v| format!("{:x}", v.load(Relaxed))).collect::<Vec<_>>(),
        }));
        s.edge = Some(serde_json::json!({
            "last": crate::input::edge_reason(crate::input::EDGE_LAST.load(Relaxed)),
            "at": crate::input::EDGE_AT.load(Relaxed),
            "gameEdge": crate::input::GAME_EDGE.load(Relaxed),
        }));
        s
    }
    pub fn set_collab(&self, on: bool) {
        self.cmd(Cmd::SetCollab(on))
    }
    /// 把接着但没启用的显示器启用（Windows 扩展到它们）。做完发 Notice::IdleEnabled
    pub fn enable_idle_monitors(&self) {
        self.cmd(Cmd::EnableIdle(None))
    }
    /// 所有电脑共用的偏好（界面语言 "lang"）
    pub fn prefs(&self) -> serde_json::Value {
        self.shared.lock().unwrap().prefs.clone()
    }
    /// 「玩游戏时也能从屏边切走」（只存本机，默认关）
    pub fn game_edge(&self) -> bool {
        crate::input::GAME_EDGE.load(std::sync::atomic::Ordering::Relaxed)
    }
    /// 局域网为主时鼠标位移是否同时从蓝牙热备用发一份（测量对比用；默认开，不存盘）
    pub fn set_bt_race(&self, on: bool) {
        self.cmd(Cmd::BtRace(on))
    }
    /// 测试用：在本机和 other 之间接一条假的蓝牙链路（每个包晚 delay_ms 到），本机是去连的一方
    #[doc(hidden)]
    pub fn test_bluetooth_link(&self, other: &Handle, delay_ms: u64) {
        self.test_bluetooth_streams(other, bluetooth::fake_link(delay_ms));
    }
    /// 模拟器用：同上，链路由调用方给（bluetooth::fake_link_with 做的一对）
    #[doc(hidden)]
    pub fn test_bluetooth_streams(&self, other: &Handle, (a, b): (tokio::io::DuplexStream, tokio::io::DuplexStream)) {
        let _ = other.tx.send(Ev::Bt(BtEvent::Incoming(b)));
        self.cmd(Cmd::TestBtDial(a, other.status().id));
    }
    pub fn set_game_edge(&self, on: bool) {
        self.cmd(Cmd::GameEdge(on))
    }
    /// 改一项只属于本机的设置（不同步）：转给界面去存、去生效
    pub fn local_pref(&self, key: &str, value: serde_json::Value) {
        self.cmd(Cmd::LocalPref(key.into(), value))
    }
    /// 改一项共用偏好，同步给所有电脑
    pub fn set_pref(&self, key: &str, value: serde_json::Value) {
        {
            let mut s = self.shared.lock().unwrap();
            if let Some(o) = s.prefs.as_object_mut() {
                o.insert(key.into(), value.clone());
            }
        }
        self.cmd(Cmd::SetPref(key.into(), value))
    }
    /// 面板保存排列。引擎加上版本号、存盘、同步给其他电脑
    pub fn set_layout(&self, v: serde_json::Value) {
        self.shared.lock().unwrap().layout = Some(v.clone());
        self.cmd(Cmd::SetLayout(v))
    }
    /// 向附近的某台电脑发起配对（它的屏幕上会出现配对码）
    pub fn pair(&self, id: &str) {
        self.cmd(Cmd::Pair(id.into()))
    }
    pub fn pair_code(&self, code: &str) {
        self.cmd(Cmd::PairCode(code.chars().filter(|c| c.is_ascii_digit()).collect()))
    }
    pub fn pair_cancel(&self) {
        self.cmd(Cmd::PairCancel)
    }
    pub fn forget(&self, id: &str) {
        self.cmd(Cmd::Forget(id.into()))
    }
    /// 地图总览里直接操控某台电脑：键鼠直接跳过去，不管挨不挨着。Ctrl+Alt+Esc 回来
    pub fn take_control(&self, id: &str) {
        self.cmd(Cmd::TakeControl(id.into()))
    }
    /// 请求系统权限（Mac：辅助功能，会弹系统授权框）。第一次打开软件时调用
    pub fn request_permissions(&self) {
        self.cmd(Cmd::RequestPermissions)
    }
    /// 界面打开时调用：马上重新查一次本机权限（协同关着时平时不轮询）
    pub fn refresh_perms(&self) {
        self.cmd(Cmd::RefreshPerms)
    }
    /// 请某台电脑（可以是本机）弹出某项权限的系统授权框 / 打开设置页。kind 见 [`perms`]
    pub fn request_perm(&self, dev: &str, kind: &str) {
        self.cmd(Cmd::RequestPerm { dev: dev.into(), kind: kind.into() })
    }
    /// 手动告诉引擎某台电脑的地址（发现服务被网络拦住时，或测试）
    pub fn add_peer_address(&self, id: &str, name: &str, os: &str, addr: SocketAddr) {
        let b = Beacon { id: id.into(), name: name.into(), os: os.into(), port: addr.port() };
        self.cmd(Cmd::Seen(Seen { beacon: b, addrs: vec![addr] }))
    }
    pub fn shutdown(&self) {
        self.cmd(Cmd::Shutdown)
    }
    /// 把光标锁在它此刻所在的电脑上（推到屏边不走）/ 放开；None = 切换
    pub fn set_lock(&self, on: Option<bool>) {
        self.cmd(Cmd::Lock(on))
    }

    /// 热键编号（修饰键 + 数字 → 电脑 id）
    pub fn hotkeys(&self) -> Vec<(u8, String)> {
        let mut v: Vec<(u8, String)> = self.devices().into_iter().filter_map(|d| d.hotkey.map(|n| (n, d.id))).collect();
        v.sort();
        v
    }

    /// 和急停一样：键鼠回到本机
    pub fn release(&self) {
        self.cmd(Cmd::Release)
    }
    /// 本机现在通往别的电脑的边（诊断用：推边没反应时先看这里）
    pub fn edges(&self) -> Vec<serde_json::Value> {
        self.shared.lock().unwrap().edges.clone()
    }
    /// 本机光标位置（系统坐标）
    pub fn cursor(&self) -> (i32, i32) {
        self.platform.cursor()
    }
    // —— 看屏 ——
    /// 界面收画面的地方（每帧调用一次，在核心的线程里，要快）
    pub fn set_frame_sink(&self, sink: Option<FrameSink>) {
        self.shared.lock().unwrap().sink = sink;
    }
    /// 开始（或更新）看某台电脑的某块屏。本机的屏也可以看。重复调用只更新清晰度/区域/帧率
    pub fn watch(&self, dev: &str, display: &str, want: Want) {
        self.cmd(Cmd::Watch(dev.into(), display.into(), want))
    }
    pub fn unwatch(&self, dev: &str, display: &str) {
        self.cmd(Cmd::Unwatch(dev.into(), display.into()))
    }
    /// 界面画完了一帧，可以发下一帧了
    pub fn frame_ack(&self, dev: &str, display: &str) {
        self.cmd(Cmd::FrameAck(dev.into(), display.into()))
    }
    /// 在总览画面上直接操作那台电脑
    pub fn view_input(&self, dev: &str, input: ViewInput) {
        self.cmd(Cmd::View(dev.into(), input))
    }
    /// 测到某台电脑每条路的往返时间、抖动、丢包（ms 毫秒，每 5ms 一个）
    /// watch：测的同时看那台的第一块屏（制造实时画面的流量，和总览里看一样）
    pub fn probe(&self, peer: &str, ms: u64, watch: bool) -> tokio::sync::oneshot::Receiver<serde_json::Value> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.cmd(Cmd::Probe { peer: peer.into(), ms, watch, reply: tx });
        rx
    }
    /// AI 助手的请求（授权、截屏、键鼠、剪贴板）。回复是 JSON：{"ok":true,...} 或 {"ok":false,"error","hint"}
    pub fn agent(&self, c: AgentCmd) -> tokio::sync::oneshot::Receiver<serde_json::Value> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.cmd(Cmd::Agent(c, Some(tx)));
        rx
    }
    /// 本机能不能截屏（Mac：屏幕录制权限）。prompt=true 时请求（用户在总览里打开「实时画面」时）
    /// 总览：把文件放到 dev 的 display 上 (nx, ny)（0..1）处。dev 可以是 id 或名字
    pub fn drop_files(&self, dev: &str, display: &str, nx: f32, ny: f32, paths: Vec<PathBuf>) -> tokio::sync::oneshot::Receiver<serde_json::Value> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.cmd(Cmd::DropFiles { dev: dev.into(), display: display.into(), nx, ny, paths, reply: tx });
        rx
    }
    pub fn cancel_transfer(&self, id: u64) {
        self.cmd(Cmd::CancelXfer(id));
    }
    pub fn transfers(&self) -> tokio::sync::oneshot::Receiver<serde_json::Value> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.cmd(Cmd::Transfers(tx));
        rx
    }
    /// 截 dev（id 或名字，本机也行）的一块屏（None = 它的光标所在的那块），全分辨率放进本机剪贴板。
    /// save：另外存一份 PNG。回 {"ok":true,"width","height","file"} 或 {"ok":false,"error"}
    /// agent：经本机控制接口来的（AI 助手、命令行），要有「看」的授权
    pub fn shot_to_clipboard(&self, dev: &str, display: Option<String>, save: Option<PathBuf>, agent: bool) -> tokio::sync::oneshot::Receiver<serde_json::Value> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.cmd(Cmd::ShotClip { dev: dev.to_string(), display, save, agent, reply: Some(tx) });
        rx
    }
    /// 本机剪贴板上有什么（种类、大小、图片宽高、文件）；put：先写入这些
    pub fn clipboard_info(&self, put: Option<crate::clipboard::Content>) -> tokio::sync::oneshot::Receiver<serde_json::Value> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.cmd(Cmd::ClipInfo { put, reply: tx });
        rx
    }
    pub fn screen_permission(&self, prompt: bool) -> bool {
        self.screen.permitted(prompt)
    }

    /// 测试用：假装光标从本机某条通往别的电脑的边推出去（走和真实钩子相同的路径）
    pub fn test_push(&self, side: crate::geometry::Side) {
        self.cmd(Cmd::TestPush(side))
    }
    /// 测试用：键鼠在别的电脑上时，假装鼠标移动了 (dx, dy) 原生单位
    pub fn test_move(&self, dx: f64, dy: f64) {
        self.cmd(Cmd::TestMove(dx, dy))
    }
}

enum Ev {
    Cmd(Cmd),
    Seen(Seen),
    Input(Captured),
    Accepted(Wire),
    Bt(BtEvent),
    Up(Box<Up>),
    Failed { conn: u64, peer: Option<String>, reason: String, bt: bool },
    Msg { conn: u64, msg: Msg },
    Down { conn: u64 },
    /// 剪贴板线程打包好的本机剪贴板，要发给 peer
    ClipData { peer: String, data: Box<crate::proto::ClipData> },
    /// 剪贴板写好了（tag 是截屏请求的编号）
    ClipWritten { tag: u64, res: Result<(), String> },
    /// 本机截好了一块屏（for_peer：替别的电脑截的）
    ShotFile { req: u64, for_peer: Option<String>, res: Result<(PathBuf, u32, u32, String), String> },
    Fetched { peer: String, text: String },
    /// 剪贴板已经换好：按粘贴键
    PasteKeys { mac: bool },
    /// 局域网 UDP 快速通道收到的（已解密、只会是 Mv / Ping / Pong）
    Udp { conn: u64, msg: Msg },
    /// 取文件的进度
    Xfer(crate::files::Progress),
    /// 本机发起的系统拖放结束了
    DragEnded { id: u64, dropped: bool },
}

fn ev_kind(ev: &Ev) -> &'static str {
    match ev {
        Ev::Cmd(_) => "cmd",
        Ev::Seen(_) => "seen",
        Ev::Input(_) => "input",
        Ev::Accepted(_) => "accepted",
        Ev::Bt(_) => "bluetooth",
        Ev::Up(_) => "up",
        Ev::Failed { .. } => "failed",
        Ev::Msg { msg, .. } => match msg {
            Msg::Motion { .. } => "msg.motion",
            Msg::Button { .. } | Msg::Key { .. } | Msg::Wheel { .. } => "msg.input",
            Msg::Enter { .. } | Msg::EnterHere => "msg.enter",
            Msg::Frame { .. } => "msg.frame",
            Msg::Watch { .. } | Msg::Unwatch { .. } | Msg::FrameAck { .. } => "msg.watch",
            Msg::Displays(_) => "msg.displays",
            Msg::Layout { .. } => "msg.layout",
            Msg::Clipboard { .. } | Msg::Clip(_) => "msg.clipboard",
            _ => "msg",
        },
        Ev::Down { .. } => "down",
        Ev::ClipData { .. } => "clip",
        Ev::ClipWritten { .. } => "clipWritten",
        Ev::ShotFile { .. } => "shotFile",
        Ev::Fetched { .. } => "fetched",
        Ev::PasteKeys { .. } => "paste",
        Ev::Udp { .. } => "udp",
        Ev::Xfer(_) => "xfer",
        Ev::DragEnded { .. } => "dragEnded",
    }
}

struct Up {
    conn: u64,
    cipher: net::Cipher,
    udp: UdpSlot,
    mirror: MirrorSlot,
    public: Vec<u8>,
    hh: Vec<u8>,
    hello: Msg,
    tx: UnboundedSender<Msg>,
    dialed: bool,
    via: Via,
    pair: bool,
}

struct Conn {
    peer: String,
    tx: UnboundedSender<Msg>,
    task: tokio::task::AbortHandle,
    dialed: bool,
    pair: bool,
    last_rx: Instant,
    rtt: Option<f32>,
    via: Via,
    hh: Vec<u8>,
    public: Vec<u8>,
    name: String,
    os: String,
    displays: Vec<Display>,
    /// 对方的协议版本
    version: u16,
    cipher: net::Cipher,
    /// 往对方 UDP 快速通道发（对方发来 UdpHello 后才有）
    udp: UdpSlot,
    /// 本机给这条连接的 UDP 令牌（连接没了就注销）
    udp_token: Option<(UdpTokens, u64)>,
    /// 这条 TCP 连接上处理过的非 Mv 消息数（和对方的 Mv.b 对照）
    rx_ord: u32,
    /// 已经用过的位移：序号、累计 x、累计 y
    mv: (u32, f64, f64),
    /// 这条连接发出的每个 Mv 另抄一份（MvAlt）到这里：对方的蓝牙热备用连接
    mirror: MirrorSlot,
    /// mirror 现在抄到哪条连接（没变就不去碰锁）
    mirror_to: Option<u64>,
}

type UdpSlot = Arc<Mutex<Option<Arc<UdpOut>>>>;
type MirrorSlot = Arc<Mutex<Option<UnboundedSender<Msg>>>>;

/// 往对方的 UDP 快速通道发包
struct UdpOut {
    sock: Arc<tokio::net::UdpSocket>,
    to: SocketAddr,
    token: u64,
    cipher: net::Cipher,
    nonce: std::sync::atomic::AtomicU64,
}

impl UdpOut {
    fn send(&self, m: &Msg) {
        let n = net::UDP_NONCE_BASE + self.nonce.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(pkt) = self.cipher.seal(self.token, n, m) {
            let _ = self.sock.try_send_to(&pkt, self.to);
        }
    }
}

/// 本机的 UDP 快速通道：令牌 → (连接, 密钥)
type UdpTokens = Arc<Mutex<HashMap<u64, (u64, net::Cipher)>>>;

impl Drop for Conn {
    fn drop(&mut self) {
        self.task.abort();
        if let Some((tokens, t)) = &self.udp_token {
            tokens.lock().unwrap().remove(t);
        }
    }
}

struct Found {
    beacon: Beacon,
    addrs: Vec<SocketAddr>,
    seen: Instant,
    /// 局域网上最后一次看到
    lan_seen: Option<Instant>,
    /// 本机蓝牙给它的编号，和蓝牙上第一次 / 最后一次看到的时间
    bt: Option<(String, Instant, Instant)>,
}

impl Found {
    fn bt_dev(&self) -> Option<&str> {
        self.bt.as_ref().filter(|b| b.2.elapsed() < BT_FRESH).map(|b| b.0.as_str())
    }
}

/// 怎么去连
enum Dial {
    Tcp(Vec<SocketAddr>),
    Bt(String),
}

enum Focus {
    Local,
    Remote { peer: String, exit: (i32, i32) },
}

struct PairState {
    conn: Option<u64>,
    peer: String,
    peer_name: String,
    initiator: bool,
    code: Option<String>,
    /// 对方的 SPAKE2 消息（可能比用户输完码先到）
    their_spake: Option<Vec<u8>>,
    key: Option<Vec<u8>>,
    their_confirm: Option<Vec<u8>>,
    verified: bool,
    started: Instant,
    /// 被动方先生成的 SPAKE2 状态
    spake: Option<spake2::Spake2<spake2::Ed25519Group>>,
    /// 已经试过用蓝牙连
    tried_bt: bool,
}

struct Engine {
    cfg: Config,
    me: DeviceInfo,
    private: Arc<Vec<u8>>,
    store: Store,
    shared: Arc<Mutex<Shared>>,
    ev_tx: UnboundedSender<Ev>,
    port: u16,

    trusted: HashMap<String, PeerRecord>,
    conns: HashMap<u64, Conn>,
    sessions: HashMap<String, u64>,
    /// 另一条路上的连接（热备用）：主连接断了立刻顶上，不用重连
    standby: HashMap<String, u64>,
    dialing: HashSet<String>,
    bt_dialing: HashSet<String>,
    /// 下次什么时候试另一条路（主连接在走蓝牙时试局域网，在走局域网时补一条蓝牙备用）
    alt_try: HashMap<String, (Instant, Duration)>,
    bt: Option<bluetooth::Bluetooth>,
    /// 还没握手完成的连接任务
    tasks: HashMap<u64, tokio::task::AbortHandle>,
    next_try: HashMap<String, (Instant, Duration)>,
    found: HashMap<String, Found>,
    next_conn: u64,

    layout: serde_json::Value,
    rev: u64,
    /// 「给别的电脑用」、已经从本机桌面上摘掉的屏（记住它们原来的样子，排列里照常显示）
    parked: Parked,
    /// 每台电脑（含本机）报告的：哪些屏在显示自己、哪些在显示别人
    showing: HashMap<String, crate::monitor::Report>,
    /// 本机读输入源的线程该读哪些屏（别的电脑上有同型号显示器的屏）；空了它就睡着
    monitor_ids: Arc<Mutex<Vec<String>>>,
    monitor_thread: Option<std::thread::Thread>,
    /// 读输入源线程和引擎共用的：读得多快、每块屏最近读到什么
    mon: Arc<MonWatch>,
    /// 系统会在显示器变化时通知（不用靠轮询发现）
    display_events: bool,
    /// 收到系统通知后还要再看几次的时刻（系统往往分几步改完：先出现、再定分辨率、再挪位置）
    display_recheck: Vec<Instant>,
    /// 摘屏失败后过一会儿再试（Windows 正在自己改显示设置时常会失败），连续失败的次数
    park_retry: Option<(Instant, u32)>,
    /// 自动摘掉的屏 → 读出「在显示我」的那台电脑（那台掉线时照样摘着）
    auto_hold: Mutex<HashMap<String, String>>,
    /// 别的电脑报「这块显示器在显示我」从什么时候起一直这么报（"电脑/屏"）。读数一闪而过的（读不准的屏）不拿来摘本机的屏
    here_since: HashMap<String, Instant>,
    /// 本机 / 别的电脑每块屏的接口类型（读输入源的线程读到的；别的电脑发来的 Links）
    my_links: HashMap<String, crate::monitor::Link>,
    peer_links: HashMap<String, HashMap<String, crate::monitor::Link>>,
    /// 指定给别的电脑、却被用户亲手切回本机的屏（照用，不摘）
    pin_state: Mutex<PinState>,
    /// 到时候再算一遍边和摘屏（等读显示器的结果）
    zones_recheck: Mutex<Option<Instant>>,
    /// 上次记进 display-log 的系统屏单
    hub_real: Vec<Display>,
    display_event_count: u64,
    display_event_at: Option<Instant>,
    /// 最近一次发现屏幕列表真的变了，是谁发现的（event / poll）和时间
    display_change: Option<(&'static str, Instant)>,
    /// 系统最近一次报的显示器（不含摘掉的）。枚举显示器在 Windows 上偶尔要几百毫秒（CreateDC、读 EDID），
    /// 所以放到单独的线程里做，主循环只用这份结果，不能等（等的时候键鼠全卡住）
    real: Vec<Display>,
    /// 正在后台读显示器；读的时候又有人要读：读完再读一次（记下是谁要的）
    displays_busy: bool,
    displays_again: Option<&'static str>,
    /// 接着但没启用的显示器（后台读显示器时一起读）
    idle: Vec<crate::input::IdleMonitor>,
    /// 已经为它自动启用过的显示器（型号名）：条件不变时不再重复启用
    idle_woken: HashSet<String>,
    collab: bool,
    /// 协同开关最后一次改动的时间（毫秒）：所有电脑同步，大的为准
    collab_rev: u64,
    /// 所有电脑共用的偏好（prefs.json：{"rev":…, "lang":…}）
    prefs: serde_json::Value,
    /// 「忘掉」的电脑和时间：传给其他电脑，免得被别的电脑又介绍回来
    forgotten: HashMap<String, u64>,
    permission: bool,
    input_ok: bool,

    hub: Arc<Hub>,
    injector: Injector,
    focus: Focus,
    controlled_by: Option<String>,
    /// 热键、防误切、找光标的设置（共用偏好里来）
    switch: SwitchCfg,
    /// 本机的人把光标锁住了（锁在光标此刻所在的那台）
    locked: bool,
    /// 控制本机的那台说光标锁在这里（它的 id）：推到屏边不走
    lock_from: Option<String>,
    /// 别的电脑交过来的光标的防误切状态
    in_gate: EdgeGate,
    /// 亮过几次圈、最近一次的种类（诊断）
    rings: (u64, String),
    /// 本机键盘跟去了哪台（那台的人刚用它自己的鼠标点过；本机鼠标留在本机）
    kb_to: Option<String>,
    /// 只把键盘交给本机的电脑（它们的键打进本机；本机光标不归它们管），各自按着哪些键：
    /// 它走了只松开它自己按着的，正在这台上的鼠标那边按着的键不动
    kb_from: HashMap<String, HashSet<u16>>,
    /// Mac 键盘操作 Windows：⌘ 按下后还没配别的键（单按 ⌘ 松开 = 按一下 Win，开始菜单）
    cmd_tap: Option<u16>,
    /// 上次告诉别的电脑「这台刚点过」的时间：连点时不重复发
    click_said: Option<Instant>,
    /// 键鼠交出去以后本机光标该停在的位置（交出后第一次 tick 记下）。光标离开这里 = 冻结失效了
    /// （别的程序重新关联了光标、系统卸了钩子……），本机鼠标其实在本机上动：立刻收回
    park: Option<(i32, i32)>,
    /// 这次左键按着时已经查过「拖的不是文件」（拖窗口、选文字）：同一次按住不再查（每查一次卡主循环 250ms，还会挪动拖着的窗口）
    drag_none: bool,
    /// 这次键鼠交出去的时刻
    remote_at: Option<Instant>,
    /// 上次看到的 input::GRAB_DRIFTS
    drifts_seen: u64,

    pairing: Option<PairState>,
    clip: Option<std::sync::mpsc::Sender<ClipReq>>,
    /// 每台电脑已知的剪贴板内容（哈希），没变就不重复发
    clip_known: HashMap<String, u64>,
    /// 正在取的剪贴板内容、等着的截屏
    clipst: clip_impl::ClipState,
    epoch: Instant,
    discovery: Option<discovery::Discovery>,

    /// 本机正在发出的画面：(观看方 id，本机 = "")，屏 id
    streams: HashMap<(String, String), Stream>,
    /// 本机在看别的电脑的哪些屏（断线重连后重新请求）
    watching: HashMap<(String, String), Want>,
    /// 正在总览画面上直接操作的电脑
    view_ctl: Option<String>,
    /// 大图在「操作」模式的那台电脑（可能还没开始操作）
    view_armed: Option<String>,
    watched_names: Vec<String>,
    /// 每次运行只替用户弹一次屏幕录制授权框
    screen_asked: bool,
    my_perms: Vec<PermState>,
    peer_perms: HashMap<String, Vec<PermState>>,
    /// 别的电脑请求弹授权框：每项 10 秒内只弹一次，免得被连续弹框
    perm_asked: HashMap<String, Instant>,
    /// 别的电脑来配对、码却不对的时间：短时间内错太多次就暂停接受配对（防止有人在局域网里一遍遍猜码）
    pair_fails: Vec<Instant>,
    /// AI 助手：授权、正在操作哪台、等着的截图
    agent: agent_impl::AgentState,
    /// `ultralinking probe`：正在测的那台和每条路收到的往返时间
    probe: Option<ProbeRun>,
    /// 局域网 UDP 快速通道（绑不上端口时没有，只走 TCP）
    udp: Option<(Arc<tokio::net::UdpSocket>, u16)>,
    udp_tokens: UdpTokens,
    /// Windows：协同开着、有电脑连着时 Wi-Fi 低延迟（媒体流模式、暂停后台扫描）；试过一次失败就等条件变了再试
    wifi: Option<crate::wifi::LowLatency>,
    wifi_tried: bool,
    /// 引擎主循环有没有被慢操作卡住（键鼠事件都要排在它后面）
    loop_stats: LoopStats,
    /// 局域网为主、蓝牙热备用连着时，鼠标位移两条路同时发、用先到的（`ultralinking bt-race on|off`，默认开）
    bt_race: bool,
    /// 拖放传文件
    files: files_impl::FilesState,
    /// 保持唤醒、一起锁屏
    power: power_impl::PowerState,
    skip: skip_impl::SkipState,
}

struct ProbeRun {
    peer: String,
    /// 连接 → (路径, 发出几个, 往返毫秒)
    paths: HashMap<u64, (String, u32, Vec<f32>)>,
    /// 主连接上同一个 Ping（TCP、UDP 各一份）最先回来的那份：鼠标位移实际感受到的
    best: HashMap<u64, f32>,
    /// 蓝牙那条路（热备用或主连接）上每个 Ping 的往返：和 best 对照，算「两条路同时发、用先到的」
    bt: HashMap<u64, f32>,
    /// 往蓝牙发过 Ping 的那些 t
    bt_ticks: Vec<u64>,
    /// 测的时候在看的那块屏（结束时取消；帧直接回执，不给界面）
    watch: Option<String>,
    frames: u32,
    frame_bytes: u64,
    ticks: u32,
    /// 时间线（毫秒，从测量开始算）：主连接什么时候换了路，哪些包慢（> 100ms），方便看慢在哪一刻
    t0: u64,
    mains: Vec<(f32, &'static str)>,
    slow: Vec<(f32, &'static str, f32)>,
    reply: tokio::sync::oneshot::Sender<serde_json::Value>,
}

impl ProbeRun {
    fn note_slow(&mut self, t: u64, via: &'static str, ms: f32) {
        if ms > 100.0 && self.slow.len() < 300 {
            let at = (t & !PROBE_BIT).saturating_sub(self.t0) as f32 / 1000.0;
            self.slow.push(((at * 10.0).round() / 10.0, via, (ms * 10.0).round() / 10.0));
        }
    }
}

#[derive(Clone, Copy)]
enum MvPath {
    Tcp,
    Udp,
    Bt,
}

/// 蓝牙热备用上两条鼠标副本（MvAlt）之间至少隔多久。实测蓝牙来回 p50 27~30ms，一秒能稳稳送三四十个小包
const ALT_PACE: Duration = Duration::from_millis(25);

/// 测量用的 Ping：最高位做记号，回来的 Pong 归到 probe 里（老版本照样原样回 Pong）
const PROBE_BIT: u64 = 1 << 63;
/// probe 结果里 UDP 那条路的键：连接号加上这个
const UDP_KEY: u64 = 1 << 62;

#[derive(Default, Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoopStats {
    /// 处理一个事件 / 一次定时任务超过 4ms 的次数
    pub slow: u64,
    /// 最慢的一次（毫秒）和是什么
    pub max_ms: f32,
    pub max_what: String,
    /// 收到的鼠标位移之间隔了超过 40ms 的次数（被控时；对方在连续移动时说明路上卡了）
    pub gaps: u64,
    /// 后台读一次显示器最慢花了多少毫秒（不在主循环里，只是记下来）
    pub displays_max_ms: f32,
    /// 鼠标位移先从哪条路到的（另一份到了就丢掉）
    pub udp_first: u64,
    pub tcp_first: u64,
    /// 蓝牙热备用上的副本（MvAlt）先到
    pub bt_first: u64,
    /// UDP 先到、但前面的点击按键还没到，只好等 TCP 那份
    pub udp_held: u64,
    /// 蓝牙副本先到、但前面的点击按键还没到
    pub bt_held: u64,
    /// 蓝牙副本晚到（局域网那份已经用过了）
    pub bt_late: u64,
    #[serde(skip)]
    pub last_motion: Option<Instant>,
}

impl LoopStats {
    fn record(&mut self, what: &str, t: Instant) {
        let ms = t.elapsed().as_secs_f32() * 1000.0;
        if ms > 4.0 {
            self.slow += 1;
            if ms > self.max_ms {
                self.max_ms = ms;
                self.max_what = what.to_string();
            }
            log::debug!("引擎卡了 {ms:.1}ms：{what}");
        }
    }
}

/// 一组毫秒数的分位数
fn summary(v: &mut [f32], sent: u32) -> serde_json::Value {
    if v.is_empty() {
        return serde_json::json!({ "sent": sent, "received": 0 });
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let q = |p: f32| v[((v.len() - 1) as f32 * p).round() as usize];
    let mean = v.iter().sum::<f32>() / v.len() as f32;
    let sd = (v.iter().map(|x| (x - mean) * (x - mean)).sum::<f32>() / v.len() as f32).sqrt();
    let r = |x: f32| (x * 100.0).round() / 100.0;
    serde_json::json!({
        "sent": sent,
        "received": v.len(),
        "lossPct": r(100.0 * (1.0 - v.len() as f32 / sent.max(1) as f32)),
        "p50": r(q(0.5)), "p95": r(q(0.95)), "p99": r(q(0.99)), "max": r(v[v.len() - 1]),
        "jitterSd": r(sd),
        "over30ms": v.iter().filter(|&&x| x > 30.0).count(),
    })
}

fn text_hash(s: &str) -> u64 {
    let d = Sha256::digest(s.as_bytes());
    u64::from_le_bytes(d[..8].try_into().unwrap())
}

fn confirm(key: &[u8], hh: &[u8], role: &str) -> Vec<u8> {
    let mut h = Sha256::new();
    h.update(b"UltraLinking pair confirm");
    h.update(role.as_bytes());
    h.update(key);
    h.update(hh);
    h.finalize().to_vec()
}

/// 本机用户可以用命令行预先放一个配对码（`ultralinking pair preset <code>`），
/// 下一次别的电脑来配对时用它代替随机码，用过即删。码只能本机写入，等于本机用户事先同意。
fn preset_code(dir: &std::path::Path) -> Option<String> {
    let path = dir.join("pair-preset.json");
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).ok()?).ok()?;
    let _ = std::fs::remove_file(&path);
    let code = v.get("code")?.as_str()?.to_string();
    let until = v.get("untilMs")?.as_u64()?;
    (until > now_ms() && code.len() == 6 && code.chars().all(|c| c.is_ascii_digit())).then_some(code)
}

/// 别的电脑说「这块显示器在显示我」要连着说这么久，才据此把本机那份自动摘掉
const HERE_STEADY: Duration = Duration::from_secs(3);

/// 屏幕变化记录（display-log.jsonl，在数据文件夹里，常开）：每次系统里的屏变了、本软件摘 / 接 / 启用屏、
/// 哪台电脑读出哪块显示器在显示谁，各记一行，带 UTC 毫秒时间。超过 1MB 换成 .old 再重写，最多占 2MB
fn display_log(dir: &std::path::Path, mut v: serde_json::Value) {
    use std::io::Write;
    v["t"] = serde_json::json!(now_ms());
    let path = dir.join("display-log.jsonl");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1 << 20) {
        let _ = std::fs::rename(&path, dir.join("display-log.old.jsonl"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{v}");
    }
}

fn displays_brief(d: &[Display]) -> Vec<String> {
    d.iter().map(|d| format!("{} {} {}x{}@{},{}", d.id, d.name, d.width, d.height, d.x, d.y)).collect()
}

/// 先写临时文件再改名：写到一半断电或崩溃，原文件还是完整的
fn write_atomic(path: &std::path::Path, data: &[u8]) {
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, data).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

fn new_code() -> String {
    // 只在调试版里：真机自动化测试用固定的码，发布版忽略
    #[cfg(debug_assertions)]
    if let Ok(c) = std::env::var("ULTRALINKING_TEST_PAIR_CODE") {
        if c.len() == 6 && c.chars().all(|c| c.is_ascii_digit()) {
            return c;
        }
    }
    let mut b = [0u8; 4];
    getrandom::getrandom(&mut b).expect("随机数");
    format!("{:06}", u32::from_le_bytes(b) % 1_000_000)
}

/// 启动引擎（需要在 tokio 运行时里调用）
pub async fn start(cfg: Config) -> Result<Handle, String> {
    let store = Store::new(cfg.dir.clone());
    let (private, public) = store.identity();
    let id = device_id(&public);
    let parked = Parked::load(&cfg.dir);
    let real0 = cfg.platform.displays();
    display_log(&cfg.dir, serde_json::json!({ "kind": "start", "version": env!("CARGO_PKG_VERSION"), "displays": displays_brief(&real0), "parked": parked.list.lock().unwrap().iter().map(|d| d.id.clone()).collect::<Vec<_>>() }));
    let me = DeviceInfo { id: id.clone(), name: cfg.name.clone(), os: cfg.platform.os().into(), displays: parked.merge(real0.clone()) };

    let listener = match TcpListener::bind(("0.0.0.0", cfg.port)).await {
        Ok(l) => l,
        Err(_) => TcpListener::bind(("0.0.0.0", 0)).await.map_err(|e| format!("无法监听端口：{e}"))?,
    };
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();

    let (ev_tx, ev_rx) = unbounded_channel();
    let accept_tx = ev_tx.clone();
    tokio::spawn(async move {
        while let Ok((s, _)) = listener.accept().await {
            if accept_tx.send(Ev::Accepted(Wire::Tcp(s))).is_err() {
                break;
            }
        }
    });

    // 键鼠采集：钩子线程 → 这里
    let (in_tx, mut in_rx) = unbounded_channel();
    let hub = Hub::new(cfg.platform.clone(), in_tx);
    crate::input::GAME_EDGE.store(cfg.dir.join("game-edge-on").exists(), std::sync::atomic::Ordering::Relaxed);
    let fwd = ev_tx.clone();
    tokio::spawn(async move {
        while let Some(c) = in_rx.recv().await {
            if fwd.send(Ev::Input(c)).is_err() {
                break;
            }
        }
    });

    let layout = store.layout().unwrap_or(serde_json::Value::Null);
    let rev = layout.get("rev").and_then(|v| v.as_u64()).unwrap_or(0);
    let settings: serde_json::Value =
        std::fs::read_to_string(cfg.dir.join("settings.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let collab = settings.get("collab").and_then(|v| v.as_bool()).unwrap_or(false);
    let collab_rev = settings.get("collabRev").and_then(|v| v.as_u64()).unwrap_or(0);
    let read_json = |f: &str| std::fs::read(cfg.dir.join(f)).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
    let prefs = read_json("prefs.json").filter(|v| v.is_object()).unwrap_or_else(|| serde_json::json!({}));
    let forgotten: HashMap<String, u64> = read_json("forgotten.json").and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
    let trusted = store.peers().into_iter().map(|p| (p.id.clone(), p)).collect();

    let shared = Arc::new(Mutex::new(Shared::default()));
    let injector = Injector::new(cfg.platform.clone());
    let (platform, control, control_home, dir, scr) = (cfg.platform.clone(), cfg.control, cfg.control_home, cfg.dir.clone(), cfg.screen.clone());
    let mut e = Engine {
        me,
        private: Arc::new(private),
        store,
        shared: shared.clone(),
        ev_tx: ev_tx.clone(),
        port,
        trusted,
        conns: HashMap::new(),
        sessions: HashMap::new(),
        standby: HashMap::new(),
        dialing: HashSet::new(),
        bt_dialing: HashSet::new(),
        alt_try: HashMap::new(),
        bt: None,
        tasks: HashMap::new(),
        next_try: HashMap::new(),
        found: HashMap::new(),
        next_conn: 1,
        layout,
        rev,
        parked,
        showing: HashMap::new(),
        monitor_ids: Arc::default(),
        monitor_thread: None,
        mon: Arc::default(),
        display_events: false,
        display_recheck: Vec::new(),
        park_retry: None,
        auto_hold: Mutex::default(),
        here_since: HashMap::new(),
        my_links: HashMap::new(),
        peer_links: HashMap::new(),
        pin_state: Mutex::default(),
        zones_recheck: Mutex::default(),
        hub_real: real0.clone(),
        display_event_count: 0,
        display_event_at: None,
        display_change: None,
        real: real0,
        displays_busy: false,
        displays_again: None,
        idle: Vec::new(),
        idle_woken: HashSet::new(),
        collab,
        collab_rev,
        prefs,
        forgotten,
        permission: false,
        input_ok: false,
        hub,
        injector,
        focus: Focus::Local,
        controlled_by: None,
        switch: SwitchCfg::default(),
        locked: false,
        lock_from: None,
        in_gate: EdgeGate::default(),
        rings: (0, String::new()),
        kb_to: None,
        kb_from: HashMap::new(),
        cmd_tap: None,
        click_said: None,
        park: None,
        drag_none: false,
        remote_at: None,
        drifts_seen: 0,
        pairing: None,
        clip: None,
        clip_known: HashMap::new(),
        clipst: Default::default(),
        epoch: Instant::now(),
        discovery: None,
        streams: HashMap::new(),
        watching: HashMap::new(),
        view_ctl: None,
        view_armed: None,
        watched_names: Vec::new(),
        probe: None,
        udp: None,
        udp_tokens: Arc::default(),
        wifi: None,
        wifi_tried: false,
        loop_stats: LoopStats::default(),
        bt_race: true,
        files: files_impl::FilesState::new(),
        power: Default::default(),
        skip: Default::default(),
        screen_asked: false,
        my_perms: Vec::new(),
        peer_perms: HashMap::new(),
        perm_asked: HashMap::new(),
        pair_fails: Vec::new(),
        agent: agent_impl::AgentState::new(crate::agent::Access::load(&cfg.dir)),
        cfg,
    };
    e.apply_switch();
    if e.cfg.beacon_port != 0 || e.cfg.mdns {
        let (seen_tx, mut seen_rx) = unbounded_channel();
        let b = Beacon { id: e.me.id.clone(), name: e.me.name.clone(), os: e.me.os.clone(), port };
        e.discovery = Some(discovery::start(b, e.cfg.beacon_port, e.cfg.mdns, seen_tx));
        let fwd = ev_tx.clone();
        tokio::spawn(async move {
            while let Some(s) = seen_rx.recv().await {
                if fwd.send(Ev::Seen(s)).is_err() {
                    break;
                }
            }
        });
    }
    // 局域网 UDP 快速通道：和 TCP 同一个端口号（防火墙按程序放行，TCP、UDP 都通）
    let udp = match tokio::net::UdpSocket::bind(("0.0.0.0", port)).await {
        Ok(u) => Some(u),
        Err(_) => tokio::net::UdpSocket::bind(("0.0.0.0", 0)).await.ok(),
    };
    if let Some(u) = udp {
        let uport = u.local_addr().map(|a| a.port()).unwrap_or(0);
        let u = Arc::new(u);
        e.udp = Some((u.clone(), uport));
        let (tokens, fwd) = (e.udp_tokens.clone(), e.ev_tx.clone());
        tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            loop {
                let Ok((n, _)) = u.recv_from(&mut buf).await else {
                    // Windows 上对方端口不通时会收到 ICMP 导致的错误，忽略接着收
                    tokio::time::sleep(Duration::from_millis(1)).await;
                    continue;
                };
                let pkt = &buf[..n];
                let Some(token) = net::udp_token(pkt) else { continue };
                let Some((conn, cipher)) = tokens.lock().unwrap().get(&token).cloned() else { continue };
                let Some(msg) = cipher.open(pkt) else { continue };
                if matches!(msg, Msg::Mv { .. } | Msg::Ping { .. } | Msg::Pong { .. }) && fwd.send(Ev::Udp { conn, msg }).is_err() {
                    break;
                }
            }
        });
    }
    if e.cfg.bluetooth {
        let (bt_tx, mut bt_rx) = unbounded_channel();
        let b = Beacon { id: e.me.id.clone(), name: e.me.name.clone(), os: e.me.os.clone(), port };
        e.bt = Some(bluetooth::start(b, bt_tx));
        let fwd = ev_tx.clone();
        tokio::spawn(async move {
            while let Some(x) = bt_rx.recv().await {
                if fwd.send(Ev::Bt(x)).is_err() {
                    break;
                }
            }
        });
    }
    e.ensure_input(false);
    e.start_monitor_watch();
    e.start_display_events();
    // 启动时就在后台完整读一遍（含接着但没启用的屏），不等第一次通知或兜底轮询
    e.refresh_displays_from("start");
    e.files_sync_trusted();
    if e.cfg.clipboard {
        e.clip = Some(clip_impl::clipboard_thread(e.ev_tx.clone(), e.clip_ctx()));
    }
    {
        let d = e.cfg.dir.clone();
        std::thread::spawn(move || crate::files::cleanup(&d));
    }
    e.my_perms = e.compute_perms();
    e.publish();
    tokio::spawn(e.run(ev_rx));
    let h = Handle { tx: ev_tx, shared, platform, screen: scr };
    if control {
        if let Err(e) = crate::control::serve(h.clone(), &dir, control_home).await {
            log::warn!("本机控制接口没起来：{e}");
        }
    }
    Ok(h)
}

impl Engine {
    async fn run(mut self, mut rx: UnboundedReceiver<Ev>) {
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut n: u64 = 0;
        loop {
            tokio::select! {
                ev = rx.recv() => {
                    let Some(ev) = ev else { break };
                    if matches!(ev, Ev::Cmd(Cmd::Shutdown)) {
                        self.shutdown();
                        break;
                    }
                    self.timed(ev);
                    // 连续到达的事件一起处理完再更新快照
                    while let Ok(ev) = rx.try_recv() {
                        if matches!(ev, Ev::Cmd(Cmd::Shutdown)) {
                            self.shutdown();
                            return;
                        }
                        self.timed(ev);
                    }
                }
                _ = tick.tick() => {
                    n += 1;
                    self.tick(n);
                }
            }
        }
    }

    /// 被控方：一次鼠标位移（老版本的 Motion，或者新版本 Mv 算出来的差）
    fn motion_in(&mut self, peer: &str, dx: f32, dy: f32) {
        if self.controlled_by.as_deref() != Some(peer) {
            return;
        }
        let now = Instant::now();
        if self.loop_stats.last_motion.is_some_and(|t| (now - t) > Duration::from_millis(40) && (now - t) < Duration::from_millis(300)) {
            self.loop_stats.gaps += 1;
        }
        self.loop_stats.last_motion = Some(now);
        if self.drag_holding() {
            return; // 已经松手，正等文件取完在松手处放下：光标不动
        }
        let displays = self.hub.usable_displays();
        let push = self.injector.motion(&displays, dx, dy);
        let Some(push) = push else {
            let (x, y) = self.injector.pos();
            self.in_gate.moved(x, y);
            return;
        };
        {
            if self.lock_from.is_some() && self.lock_from == self.controlled_by {
                crate::input::note_edge(9);
                self.injector.stay();
                return;
            }
            // 这台电脑上在玩游戏（全屏游戏、光标被藏起或锁住）：别的电脑的键鼠推到屏边也不走，
            // 不然游戏里推屏边拖视角就回去了。要回去按急停键（设置里可以放开）
            if !self.hub.may_leave(push.x, push.y) {
                self.injector.stay();
                return;
            }
            self.push_out(peer, push, &displays);
        }
    }

    /// 别的电脑交过来的光标推到了本机屏边（游戏、锁已经查过）：防误切过了就交出去
    fn push_out(&mut self, peer: &str, push: crate::input::Push, displays: &[Display]) {
        if let Some(d) = displays.iter().find(|d| d.id == push.display) {
            // 这条边不通往别处时不用等（也不算「第一下」）
            let leads = self.world().cross(&self.me.id, &push.display, push.side, push.x, push.y, &|_| true).is_some();
            if leads {
                match self.in_gate.push(&self.switch, d, push.side, push.x, push.y, Instant::now()) {
                    Verdict::Go => {}
                    Verdict::Hold(code) => {
                        crate::input::note_edge(code);
                        self.injector.stay();
                        return;
                    }
                    Verdict::Wait(after) => {
                        crate::input::note_edge(10);
                        self.injector.stay();
                        let ev = self.ev_tx.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(after + Duration::from_millis(5)).await;
                            let _ = ev.send(Ev::Cmd(Cmd::DwellCheck));
                        });
                        return;
                    }
                }
            }
        }
        {
            let landing = self.world().cross(&self.me.id, &push.display, push.side, push.x, push.y, &|d| d == peer || self.available(d));
            match landing {
                Some(l) => {
                    // 拖着文件出去：本机这边的拖放先安全结束，文件清单随后交给控制方
                    let carry = self.drag_leaving_here();
                    self.send(peer, Msg::Leave { dev: l.dev, display: l.display, x: l.x, y: l.y });
                    if let Some(offer) = carry {
                        self.send(peer, Msg::DragOut { offer });
                    }
                    if let Some(c) = &self.clip {
                        let _ = c.send(ClipReq::Read { peer: peer.to_string() });
                    }
                }
                None => self.injector.stay(),
            }
        }
    }

    /// Mv：TCP、UDP 各到一份，只用序号更新的那份；丢了几个由累计值补上
    fn on_mv(&mut self, conn: u64, s: u32, x: f64, y: f64, path: MvPath) {
        let Some(c) = self.conns.get_mut(&conn) else { return };
        if s <= c.mv.0 {
            return;
        }
        let (dx, dy) = (x - c.mv.1, y - c.mv.2);
        c.mv = (s, x, y);
        let peer = c.peer.clone();
        match path {
            MvPath::Udp => self.loop_stats.udp_first += 1,
            MvPath::Tcp => self.loop_stats.tcp_first += 1,
            MvPath::Bt => self.loop_stats.bt_first += 1,
        }
        self.motion_in(&peer, dx as f32, dy as f32);
    }

    fn on_udp(&mut self, conn: u64, msg: Msg) {
        let Some(c) = self.conns.get(&conn) else { return };
        match msg {
            Msg::Mv { s, b, x, y } => {
                if self.sessions.get(&c.peer) != Some(&conn) {
                    return;
                }
                // 它前面的点击、按键还没从 TCP 到：先不用，等 TCP 那份（次序不能乱）
                if b > c.rx_ord {
                    if s > c.mv.0 {
                        self.loop_stats.udp_held += 1;
                    }
                    return;
                }
                self.on_mv(conn, s, x, y, MvPath::Udp);
            }
            Msg::Ping { t } => {
                if let Some(u) = c.udp.lock().unwrap().clone() {
                    u.send(&Msg::Pong { t });
                }
            }
            Msg::Pong { t } if t & PROBE_BIT != 0 => {
                let now = self.epoch.elapsed().as_micros() as u64;
                let ms = now.saturating_sub(t & !PROBE_BIT) as f32 / 1000.0;
                if let Some(p) = self.probe.as_mut() {
                    if let Some(e) = p.paths.get_mut(&(conn | UDP_KEY)) {
                        e.2.push(ms);
                    }
                    p.note_slow(t, "udp", ms);
                    let b = p.best.entry(t).or_insert(ms);
                    *b = b.min(ms);
                }
            }
            _ => {}
        }
    }


    fn probe_start(&mut self, peer: String, ms: u64, watch: bool, reply: tokio::sync::oneshot::Sender<serde_json::Value>) {
        let peer = self.agent_resolve(&peer).unwrap_or(peer);
        if !self.sessions.contains_key(&peer) {
            let _ = reply.send(serde_json::json!({ "ok": false, "error": "notConnected" }));
            return;
        }
        if self.probe.is_some() {
            let _ = reply.send(serde_json::json!({ "ok": false, "error": "busy" }));
            return;
        }
        self.loop_stats = LoopStats::default();
        let display = watch.then(|| self.sessions.get(&peer).and_then(|c| self.conns.get(c)).and_then(|c| c.displays.first()).map(|d| d.id.clone())).flatten();
        if let Some(d) = &display {
            if !self.watching.contains_key(&(peer.clone(), d.clone())) {
                self.watch(peer.clone(), d.clone(), Want { max_w: 2560, max_h: 1600, fps: 30, region: None });
            }
        }
        self.probe = Some(ProbeRun { peer, paths: HashMap::new(), best: HashMap::new(), bt: HashMap::new(), bt_ticks: Vec::new(), watch: display, frames: 0, frame_bytes: 0, ticks: 0, t0: self.epoch.elapsed().as_micros() as u64, mains: Vec::new(), slow: Vec::new(), reply });
        let ev = self.ev_tx.clone();
        tokio::spawn(async move {
            // 20ms 一个：5ms 一个（每秒几百包）会让正在用的鼠标卡（2026-12-11 真机上遇到过）
            let mut iv = tokio::time::interval(Duration::from_millis(20));
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                iv.tick().await;
                if ev.send(Ev::Cmd(Cmd::ProbeTick)).is_err() {
                    return;
                }
            }
            // 等最后几个回来
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let _ = ev.send(Ev::Cmd(Cmd::ProbeEnd));
        });
    }

    fn probe_tick(&mut self) {
        let Some(p) = self.probe.as_mut() else { return };
        let t = self.epoch.elapsed().as_micros() as u64 | PROBE_BIT;
        p.ticks += 1;
        let via: &'static str = match self.sessions.get(&p.peer).and_then(|c| self.conns.get(c)) {
            Some(c) if c.via.is_bluetooth() => "bluetooth",
            Some(_) => "lan",
            None => "none",
        };
        if p.mains.last().map(|m| m.1) != Some(via) {
            let at = (t & !PROBE_BIT).saturating_sub(p.t0) as f32 / 1000.0;
            p.mains.push(((at * 10.0).round() / 10.0, via));
        }
        for cid in [self.sessions.get(&p.peer), self.standby.get(&p.peer)].into_iter().flatten() {
            let Some(c) = self.conns.get(cid) else { continue };
            // 蓝牙一秒只传得动几十个小包：每 40ms 测一次，不然测的是自己堆出来的队列
            if c.via.is_bluetooth() && p.ticks % 2 != 1 {
                continue;
            }
            if c.via.is_bluetooth() {
                p.bt_ticks.push(t);
            }
            let e = p.paths.entry(*cid).or_insert_with(|| (if c.via.is_bluetooth() { "bluetooth".into() } else { "lan".into() }, 0, Vec::new()));
            e.1 += 1;
            let _ = c.tx.send(Msg::Ping { t });
            if let Some(u) = c.udp.lock().unwrap().clone() {
                let e = p.paths.entry(*cid | UDP_KEY).or_insert_with(|| ("udp".into(), 0, Vec::new()));
                e.1 += 1;
                u.send(&Msg::Ping { t });
            }
        }
    }

    fn probe_end(&mut self) {
        let Some(p) = self.probe.take() else { return };
        let main = self.sessions.get(&p.peer).copied();
        let paths: Vec<serde_json::Value> = p
            .paths
            .into_iter()
            .map(|(cid, (via, sent, mut v))| {
                let mut j = summary(&mut v, sent);
                j["via"] = via.into();
                j["main"] = (Some(cid) == main).into();
                j["conn"] = (cid & !UDP_KEY).into();
                j
            })
            .collect();
        // best 按每一拍记一份：发了几拍就是几个（中途换过路也不会算出负的丢包率）
        let sent = p.ticks;
        // 只在蓝牙也发了 Ping 的那些时刻对比：只走局域网（TCP+UDP 先到的） vs 再加上蓝牙、谁先到用谁
        let lan_main = main.and_then(|m| self.conns.get(&m)).is_some_and(|c| !c.via.is_bluetooth());
        let race = (lan_main && !p.bt_ticks.is_empty()).then(|| {
            let n = p.bt_ticks.len() as u32;
            let mut base: Vec<f32> = p.bt_ticks.iter().filter_map(|t| p.best.get(t).copied()).collect();
            let mut both: Vec<f32> = p
                .bt_ticks
                .iter()
                .filter_map(|t| match (p.best.get(t), p.bt.get(t)) {
                    (Some(a), Some(b)) => Some(a.min(*b)),
                    (a, b) => a.or(b).copied(),
                })
                .collect();
            let bt_won = p.bt_ticks.iter().filter(|t| match (p.best.get(t), p.bt.get(t)) {
                (Some(a), Some(b)) => b < a,
                (None, Some(_)) => true,
                _ => false,
            });
            serde_json::json!({ "lanOnly": summary(&mut base, n), "lanPlusBluetooth": summary(&mut both, n), "bluetoothWon": bt_won.count() })
        });
        if let Some(d) = &p.watch {
            if self.watching.remove(&(p.peer.clone(), d.clone())).is_some() {
                self.send(&p.peer, Msg::Unwatch { display: d.clone() });
            }
        }
        let watch = p.watch.as_ref().map(|d| serde_json::json!({ "display": d, "frames": p.frames, "mb": (p.frame_bytes as f64 / 1e5).round() / 10.0 }));
        let mut best: Vec<f32> = p.best.into_values().collect();
        let best = summary(&mut best, sent);
        let _ = p.reply.send(serde_json::json!({ "ok": true, "peer": p.peer, "paths": paths, "best": best, "race": race, "watch": watch, "timeline": { "mains": p.mains, "slow": p.slow }, "btRace": self.bt_race, "loop": self.loop_stats, "inject": self.injector.stats }));
    }

    /// 处理一个事件，顺便记下慢的（只在超过 4ms 时才格式化名字）
    fn timed(&mut self, ev: Ev) {
        let t = Instant::now();
        let kind = ev_kind(&ev);
        self.handle(ev);
        if t.elapsed() > Duration::from_millis(4) {
            self.loop_stats.record(kind, t);
        }
    }

    fn shutdown(&mut self) {
        self.power_shutdown();
        self.release_local(None);
        if let Some(p) = self.controlled_by.take() {
            self.injector.release_all();
            let _ = p;
        }
        self.streams.clear();
        self.end_view("quit");
        for (_, c) in self.conns.drain() {
            c.task.abort();
        }
    }

    /// 在光标周围亮一圈（记进 status，真机测试看亮在了哪台）
    fn ring(&mut self, x: i32, y: i32, kind: String) {
        self.rings.0 += 1;
        self.rings.1 = kind.clone();
        self.notify(Notice::Ring { x, y, kind });
    }

    fn notify(&self, n: Notice) {
        // 先把最新状态交给界面能读到的地方，再通知；否则界面收到通知立刻去读，读到的还是旧排列
        self.publish();
        (self.cfg.notify)(n)
    }

    fn name_of(&self, id: &str) -> String {
        if id == self.me.id {
            return self.me.name.clone();
        }
        self.trusted.get(id).map(|p| p.name.clone()).or_else(|| self.found.get(id).map(|f| f.beacon.name.clone())).unwrap_or_else(|| id.into())
    }

    // —— 权限 ——
    fn compute_perms(&self) -> Vec<PermState> {
        let mut v = Vec::new();
        if self.me.os == "macos" {
            v.push(PermState::new("accessibility", self.cfg.platform.trusted(false), true));
            v.push(PermState::new("screenRecording", self.cfg.screen.permitted(false), false));
        }
        v.extend(self.cfg.extra_perms.list());
        v
    }

    /// 权限变了：告诉界面和所有连着的电脑
    fn refresh_perms(&mut self) {
        // 协同关着时不轮询权限，界面要看时（打开面板）才查，顺便更新状态里的 permission
        if !self.input_ok {
            self.permission = self.cfg.platform.trusted(false);
        }
        let now = self.compute_perms();
        if now == self.my_perms {
            return;
        }
        self.my_perms = now;
        for &cid in self.sessions.values() {
            if let Some(c) = self.conns.get(&cid).filter(|c| c.version >= VERSION_PERMS) {
                let _ = c.tx.send(Msg::Perms(self.my_perms.clone()));
            }
        }
        self.notify(Notice::Perms { dev: self.me.id.clone() });
    }

    /// 在本机弹出某项授权。by = 请求的电脑（None = 本机界面点的）
    fn request_local(&mut self, kind: &str, by: Option<String>) {
        if by.is_some() {
            if self.perm_asked.get(kind).is_some_and(|t| t.elapsed() < Duration::from_secs(10)) {
                return;
            }
            self.perm_asked.insert(kind.to_string(), Instant::now());
        }
        match kind {
            "accessibility" => {
                // 没给过：弹系统授权框（会先清掉失效的旧条目）；同时打开设置页，弹框被关过也能直接开
                self.ensure_input(true);
                if !self.permission {
                    perms::open_settings(kind);
                }
                self.refresh_zones();
                self.notify(Notice::Permission { ok: self.permission });
            }
            "screenRecording" => {
                if !self.cfg.screen.permitted(true) {
                    perms::open_settings(kind);
                }
            }
            _ => {
                // 应用层的（比如 Windows 防火墙要弹管理员确认，会等用户点），放到别的线程
                let extra = self.cfg.extra_perms.clone();
                let k = kind.to_string();
                let tx = self.ev_tx.clone();
                std::thread::spawn(move || {
                    extra.request(&k);
                    let _ = tx.send(Ev::Cmd(Cmd::RefreshPerms));
                });
            }
        }
        if let Some(p) = by {
            self.notify(Notice::PermRequested { by: self.name_of(&p), kind: kind.into() });
        }
        self.refresh_perms();
    }

    // —— 快照给界面 ——
    fn publish(&self) {
        self.shared.lock().unwrap().prefs = self.prefs.clone();
        let mut devices = vec![DeviceView {
            id: self.me.id.clone(),
            name: self.me.name.clone(),
            os: self.me.os.clone(),
            online: true,
            local: true,
            displays: self.me.displays.clone(),
            rtt_ms: None,
            addr: None,
            link: None,
            backup: false,
            last_seen: None,
            perms: self.my_perms.clone(),
            elsewhere: Vec::new(),
            hotkey: None,
            idle: self.idle_views(),
            absent: None,
        }];
        let mut peers: Vec<&PeerRecord> = self.trusted.values().collect();
        peers.sort_by_key(|p| p.paired_at);
        for p in peers {
            let c = self.sessions.get(&p.id).and_then(|c| self.conns.get(c));
            devices.push(DeviceView {
                id: p.id.clone(),
                name: p.name.clone(),
                os: p.os.clone(),
                online: c.is_some(),
                local: false,
                displays: p.displays.clone(),
                rtt_ms: c.and_then(|c| c.rtt),
                addr: c.and_then(|c| match c.via {
                    Via::Lan(a) => Some(a.ip().to_string()),
                    Via::Bluetooth => None,
                }),
                link: c.map(|c| if c.via.is_bluetooth() { "bluetooth" } else { "lan" }),
                backup: c.is_some() && self.standby.get(&p.id).is_some_and(|s| self.conns.contains_key(s)),
                last_seen: (c.is_none() && p.last_seen > 0).then_some(p.last_seen),
                perms: if c.is_some() { self.peer_perms.get(&p.id).cloned().unwrap_or_default() } else { Vec::new() },
                elsewhere: Vec::new(),
                hotkey: None,
                idle: Vec::new(),
                absent: None,
            });
        }
        let nums = self.numbers();
        let away = self.elsewhere();
        for d in devices.iter_mut() {
            d.hotkey = nums.iter().find(|(_, id)| *id == d.id).map(|(n, _)| *n);
            d.absent = self.absent(&d.id).filter(|&w| w != "offline");
            let prefix = format!("{}/", d.id);
            d.elsewhere = d.displays.iter().filter(|s| away.contains(&format!("{prefix}{}", s.id))).map(|s| s.id.clone()).collect();
        }
        let mut found: Vec<FoundView> = self
            .found
            .values()
            .filter(|f| !self.trusted.contains_key(&f.beacon.id) && f.seen.elapsed() < FOUND_TTL)
            .map(|f| FoundView {
                id: f.beacon.id.clone(),
                name: f.beacon.name.clone(),
                os: f.beacon.os.clone(),
                bluetooth: f.bt_dev().is_some() && f.lan_seen.is_none_or(|t| t.elapsed() > FOUND_TTL),
            })
            .collect();
        found.sort_by(|a, b| a.name.cmp(&b.name));
        let status = Status {
            id: self.me.id.clone(),
            collab: self.collab,
            permission: self.permission,
            input: self.input_ok,
            focus: match &self.focus {
                Focus::Local => None,
                Focus::Remote { peer, .. } => Some(peer.clone()),
            },
            controlled_by: self.controlled_by.clone(),
            locked: self.locked,
            rings: self.rings.0,
            last_ring: self.rings.1.clone(),
            keyboard: self.kb_to.clone(),
            port: self.port,
            pairing: self.pairing.as_ref().map(|p| p.peer.clone()),
            hook: None,
            edge: None,
            bluetooth: self.bt.as_ref().map(|b| b.state()),
            inject: self.injector.stats,
            loop_stats: self.loop_stats.clone(),
            bt_race: self.bt_race,
            power: self.power_status(),
            skip: self.skip_status(),
            wifi_low_latency: self.wifi.as_ref().map(|w| w.interfaces),
            drag: self.files.trace.iter().cloned().collect(),
            monitors: Some(self.monitors_status()),
        };
        let mut s = self.shared.lock().unwrap();
        s.devices = devices;
        s.found = found;
        s.layout = (!self.layout.is_null()).then(|| self.layout.clone());
        s.status = status;
    }

    fn device_infos(&self) -> Vec<DeviceInfo> {
        let mut v = vec![self.me.clone()];
        v.extend(self.trusted.values().map(|p| DeviceInfo { id: p.id.clone(), name: p.name.clone(), os: p.os.clone(), displays: p.displays.clone() }));
        v
    }

    fn world(&self) -> World {
        let mut w = World::new(&self.layout, &self.device_infos());
        let away = self.elsewhere();
        let pins: Vec<(String, String)> =
            self.layout.get("pinned").and_then(|p| p.as_object()).map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect()).unwrap_or_default();
        let infos = self.device_infos();
        let name = |dev: &str, id: &str| infos.iter().find(|d| d.id == dev).and_then(|d| d.displays.iter().find(|s| s.id == id)).map(|s| s.name.clone()).unwrap_or_default();
        for r in w.rects.iter_mut() {
            if away.contains(&format!("{}/{}", r.dev, r.display)) {
                r.away = true;
            }
            let n = name(&r.dev, &r.display);
            let pinned_here = pins.iter().any(|(k, dev)| *dev == r.dev && crate::geometry::same_monitor(k, &n));
            r.shows = pinned_here || self.showing.get(&r.dev).is_some_and(|s| s.here.contains(&r.display));
        }
        w
    }

    /// 此刻在显示别的电脑的屏（"电脑/屏"），按各台电脑读到的显示器输入源算（只算在线的）
    fn elsewhere(&self) -> HashSet<String> {
        if self.showing.is_empty() {
            return HashSet::new();
        }
        let infos = self.device_infos();
        let online: Vec<(&str, &[Display])> =
            infos.iter().filter(|d| d.id == self.me.id || self.sessions.contains_key(&d.id)).map(|d| (d.id.as_str(), d.displays.as_slice())).collect();
        let mut out = crate::monitor::elsewhere(&online, &self.showing);
        // 用户在面板里设成「仅某台电脑」的显示器：听用户的，不按读到的输入源算
        let pins: Vec<&str> = self.layout.get("pinned").and_then(|p| p.as_object()).map(|m| m.keys().map(|k| k.as_str()).collect()).unwrap_or_default();
        if !pins.is_empty() {
            out.retain(|k| {
                let Some((dev, id)) = k.split_once('/') else { return true };
                let name = infos.iter().find(|d| d.id == dev).and_then(|d| d.displays.iter().find(|s| s.id == id)).map(|s| s.name.as_str()).unwrap_or("");
                !pins.iter().any(|p| crate::geometry::same_monitor(p, name))
            });
        }
        out
    }

    /// 读显示器输入源的线程（只有能读 DDC/CI 的系统有）。没有要读的屏时一直睡着，不花任何开销。
    ///
    /// 显示器切了输入，系统一般什么都不说（线还插着），只能问显示器。协同开着每秒问一次；
    /// 刚有动静（屏幕变了、读到的变了）的几秒里每 300 毫秒问一次，切换在一秒内就能反映出来；
    /// 读不出所以然的屏（外星人那种固定回 0x1111 的）连续几次后改成 15 秒才问一次，不白占总线；
    /// 根本不回话的屏连续 10 次后一分钟才问一次，屏幕有变化马上再问
    fn start_monitor_watch(&mut self) {
        if !self.cfg.platform.can_read_input() {
            return;
        }
        let (ids, p, ev, inputs, mon) = (self.monitor_ids.clone(), self.cfg.platform.clone(), self.ev_tx.clone(), self.parked.inputs.clone(), self.mon.clone());
        let shared = self.parked.shared_links.clone();
        mon.collab.store(self.collab, std::sync::atomic::Ordering::Relaxed);
        let h = std::thread::Builder::new()
            .name("monitor-input".into())
            .spawn(move || {
                let mut last: Option<crate::monitor::Report> = None;
                let mut links: HashMap<String, crate::monitor::Link> = HashMap::new();
                // 每块屏：连续读不出结论的次数、下次该读的时刻
                let mut dull: HashMap<String, (u32, Instant)> = HashMap::new();
                // 回过话的屏：以后读不到多半是正在切输入，不按「根本不回话」那样一分钟才问一次
                let mut answered: HashSet<String> = HashSet::new();
                loop {
                    let want = ids.lock().unwrap().clone();
                    if want.is_empty() {
                        if last.take().is_some_and(|l| l != crate::monitor::Report::default()) {
                            let _ = ev.send(Ev::Cmd(Cmd::Showing(Default::default())));
                        }
                        mon.readings.lock().unwrap().clear();
                        std::thread::park();
                        continue;
                    }
                    let kicked = mon.kick.swap(false, std::sync::atomic::Ordering::AcqRel);
                    if kicked {
                        // 屏幕刚变过：读不出的屏也重新给机会
                        dull.clear();
                        mon.burst(Duration::from_secs(5));
                    }
                    let learned = inputs.lock().unwrap().clone();
                    let mut r = last.clone().unwrap_or_default();
                    r.here.retain(|i| want.contains(i));
                    r.away.retain(|i| want.contains(i));
                    let now = Instant::now();
                    for id in &want {
                        if dull.get(id).is_some_and(|(_, next)| now < *next) {
                            continue;
                        }
                        let e = learned.get(id).copied().unwrap_or_default();
                        // 偶尔读错一次（显示器回的消息不对），读不到就再读一次
                        let t = Instant::now();
                        let a = p.ddc_input(id);
                        let code = if a.is_some() { a } else { p.ddc_input(id) };
                        let link = p.monitor_link(id);
                        if let Some(l) = link {
                            if links.insert(id.clone(), l) != Some(l) {
                                let _ = ev.send(Ev::Cmd(Cmd::Links(links.clone())));
                            }
                        }
                        let v = crate::monitor::verdict(link, code, e.here, e.away, shared.lock().unwrap().contains(id));
                        r.here.remove(id);
                        r.away.remove(id);
                        match v {
                            Some(true) => {
                                r.here.insert(id.clone());
                            }
                            Some(false) => {
                                r.away.insert(id.clone());
                            }
                            None => {}
                        }
                        if code.is_some() {
                            answered.insert(id.clone());
                        }
                        if v.is_some() {
                            dull.remove(id);
                        } else {
                            let n = dull.get(id).map_or(0, |d| d.0) + 1;
                            // 根本不回话的屏（Mac 的 HDMI 口经转换芯片接的那种）：每次白等半秒多，
                            // 连续 10 次后改成一分钟问一次；屏幕一变（插拔、换输入、开协同）马上再问
                            let next = if code.is_none() && n >= 10 && !answered.contains(id) {
                                now + Duration::from_secs(60)
                            } else if n >= 5 {
                                now + Duration::from_secs(15)
                            } else {
                                now
                            };
                            dull.insert(id.clone(), (n, next));
                        }
                        mon.readings.lock().unwrap().insert(
                            id.clone(),
                            MonReading { code, link: link.map(|l| format!("{l:?}").to_lowercase()), verdict: v, ms: t.elapsed().as_millis() as u32, at: Instant::now() },
                        );
                    }
                    mon.readings.lock().unwrap().retain(|k, _| want.contains(k));
                    if last.as_ref() != Some(&r) {
                        if last.is_some() {
                            // 刚切了输入：接下来几秒读快点，显示器常常要过一会儿才报稳定的值
                            mon.burst(Duration::from_secs(5));
                        }
                        last = Some(r.clone());
                        if ev.send(Ev::Cmd(Cmd::Showing(r))).is_err() {
                            return;
                        }
                    }
                    std::thread::park_timeout(mon.interval());
                }
            })
            .ok();
        self.monitor_thread = h.map(|h| h.thread().clone());
    }

    /// 屏幕刚变过：让读输入源的线程马上读一遍
    fn kick_monitor_watch(&self) {
        if let Some(t) = &self.monitor_thread {
            self.mon.kick.store(true, std::sync::atomic::Ordering::Release);
            t.unpark();
        }
    }

    /// 请系统在显示器变化时通知（Windows WM_DISPLAYCHANGE/设备通知，Mac 显示器重新配置回调）。
    /// 通知只是叫醒引擎去看一眼，真正的变化照旧由 refresh_displays 比出来
    fn start_display_events(&mut self) {
        let tx = self.ev_tx.clone();
        self.display_events = self.cfg.platform.watch_displays(Arc::new(move || {
            let _ = tx.send(Ev::Cmd(Cmd::DisplaysChanged));
        }));
        if !self.display_events {
            log::info!("这个系统不会通知显示器变化，靠轮询");
        }
    }

    fn on_displays_changed(&mut self) {
        let now = Instant::now();
        self.display_event_count += 1;
        self.display_event_at = Some(now);
        self.refresh_displays_from("event");
        // 系统往往分几步改完，过一会儿再看几次
        self.display_recheck = [300u64, 1000, 2500].iter().map(|&ms| now + Duration::from_millis(ms)).collect();
        self.kick_monitor_watch();
    }

    /// 接着但没启用的显示器给界面看。摘掉的屏（「给别的电脑用」）是本软件有意关的，排列里已经有它，不再提
    fn idle_views(&self) -> Vec<IdleView> {
        let parked = self.parked.list.lock().unwrap().clone();
        self.idle
            .iter()
            .filter(|m| !parked.iter().any(|p| crate::geometry::same_monitor(&p.name, &m.name)))
            .map(|m| IdleView {
                name: m.name.clone(),
                used_on: self
                    .trusted
                    .values()
                    .filter(|p| self.sessions.contains_key(&p.id))
                    .find(|p| p.displays.iter().any(|d| crate::geometry::same_monitor(&d.name, &m.name)))
                    .map(|p| p.name.clone()),
            })
            .collect()
    }

    fn monitors_status(&self) -> serde_json::Value {
        let ago = |t: Option<Instant>| t.map(|t| t.elapsed().as_millis() as u64);
        let readings: serde_json::Map<String, serde_json::Value> = self
            .mon
            .readings
            .lock()
            .unwrap()
            .iter()
            .map(|(id, r)| {
                (
                    id.clone(),
                    serde_json::json!({
                        "code": r.code.map(|c| format!("0x{c:02X}")),
                        "link": r.link,
                        "showingHere": r.verdict,
                        "readMs": r.ms,
                        "agoMs": r.at.elapsed().as_millis() as u64,
                    }),
                )
            })
            .collect();
        serde_json::json!({
            "watch": if self.display_events { "events" } else { "poll" },
            "events": self.display_event_count,
            "lastEventAgoMs": ago(self.display_event_at),
            "lastChange": self.display_change.map(|(by, t)| serde_json::json!({ "by": by, "agoMs": t.elapsed().as_millis() as u64 })),
            "ddc": self.cfg.platform.can_read_input(),
            "ddcEveryMs": self.monitor_thread.as_ref().map(|_| self.mon.interval().as_millis() as u64),
            "reading": readings,
            "ports": self.cfg.platform.monitor_diag(),
            "idle": self.idle.iter().map(|m| serde_json::json!({ "name": m.name, "link": m.link.map(|l| format!("{l:?}").to_lowercase()) })).collect::<Vec<_>>(),
            "auto": self.parked.flap.lock().unwrap().json(),
        })
    }

    /// 更新读输入源线程的屏单（显示器或配对的电脑变了时）
    fn refresh_monitor_ids(&self) {
        self.refresh_shared_links();
        let Some(t) = &self.monitor_thread else { return };
        let others: Vec<&[Display]> = self.trusted.values().map(|p| p.displays.as_slice()).collect();
        // 同型号出现在别的电脑上的先读；另外本机所有屏也读：别的电脑可能把同一块屏「接着没启用」，
        // 它的屏单里看不到，但本机读出切走了，它才知道该把那块屏启用起来。读不出结论的屏会自己退到 15 秒
        let mut ids = crate::monitor::shared_candidates(&self.me.displays, &others);
        if !self.trusted.is_empty() {
            for d in &self.me.displays {
                if !ids.contains(&d.id) {
                    ids.push(d.id.clone());
                }
            }
        }
        let mut cur = self.monitor_ids.lock().unwrap();
        if *cur != ids {
            let wake = cur.is_empty() && !ids.is_empty();
            *cur = ids;
            if wake {
                t.unpark();
            }
        }
    }

    fn links_msg(&self) -> Msg {
        let mut v: Vec<(String, String)> = self.my_links.iter().map(|(id, l)| (id.clone(), crate::monitor::link_name(*l).to_string())).collect();
        v.sort();
        Msg::Links(v)
    }

    /// 重算本机哪些屏的接口类型和在线的别的电脑撞了
    fn refresh_shared_links(&self) {
        let empty = HashMap::new();
        let peers: Vec<(&[Display], &HashMap<String, crate::monitor::Link>)> = self
            .trusted
            .values()
            .filter(|p| self.sessions.contains_key(&p.id))
            .map(|p| (p.displays.as_slice(), self.peer_links.get(&p.id).unwrap_or(&empty)))
            .collect();
        let s = crate::monitor::shared_links(&self.me.displays, &self.my_links, &peers);
        let mut cur = self.parked.shared_links.lock().unwrap();
        if *cur != s {
            log::info!("接口类型和别的电脑撞了的屏：{s:?}");
            *cur = s;
        }
    }

    fn showing_msg(&self) -> Option<Msg> {
        let r = self.showing.get(&self.me.id)?;
        let v = |s: &HashSet<String>| {
            let mut v: Vec<String> = s.iter().cloned().collect();
            v.sort();
            v
        };
        Some(Msg::Showing { here: v(&r.here), away: v(&r.away) })
    }

    fn on_showing(&mut self, dev: String, r: crate::monitor::Report) {
        let changed = if r == crate::monitor::Report::default() { self.showing.remove(&dev).is_some() } else { self.showing.insert(dev.clone(), r.clone()).as_ref() != Some(&r) };
        if !changed {
            return;
        }
        if dev != self.me.id {
            let now = Instant::now();
            let prefix = format!("{dev}/");
            self.here_since.retain(|k, _| !k.starts_with(&prefix) || r.here.contains(&k[prefix.len()..]));
            for id in &r.here {
                self.here_since.entry(format!("{dev}/{id}")).or_insert(now);
            }
        }
        {
            let mut h: Vec<&String> = r.here.iter().collect();
            let mut a: Vec<&String> = r.away.iter().collect();
            h.sort();
            a.sort();
            display_log(&self.cfg.dir, serde_json::json!({ "kind": "showing", "dev": dev, "here": h, "away": a }));
        }
        if dev == self.me.id {
            let m = self.showing_msg().unwrap_or(Msg::Showing { here: vec![], away: vec![] });
            for &cid in self.sessions.values() {
                if let Some(c) = self.conns.get(&cid).filter(|c| c.version >= VERSION_SHOWING) {
                    let _ = c.tx.send(m.clone());
                }
            }
        }
        self.refresh_zones();
        self.notify(Notice::Devices);
    }

    /// 重新计算本机通往别的电脑的边，交给钩子
    fn refresh_zones(&self) {
        let away = crate::geometry::away_displays(&self.layout, &self.me.id);
        let claimed = self.claimed_displays(&away);
        // Windows 给同一块显示器重新编号（DISPLAY5 → DISPLAY7）时，新编号也算「给别的电脑用」
        let mut away_now = away.clone();
        away_now.extend(self.parked.aliases().into_iter().filter(|(_, old)| away.contains(old)).map(|(new, _)| new));
        // 指定了「仅别的电脑」的屏，用户又按显示器按钮切回本机（Windows 收到信号自己启用了它、或本机把它启用了，
        // 本机读出在显示本机）：听显示器的，先给本机用；读出又切走了，或者用户刚改了指定，再照指定摘。
        // 自己冒出来的这种屏先读一下再决定（最多等 2 秒），免得还没读就摘掉一块正在看的屏
        let user;
        {
            let mine = self.showing.get(&self.me.id).cloned().unwrap_or_default();
            let now = Instant::now();
            let real_ids: HashSet<String> = self.real.iter().map(|d| d.id.clone()).collect();
            let mut st = self.pin_state.lock().unwrap();
            let fresh: HashSet<String> = match &st.prev {
                Some(prev) => away_now.difference(prev).cloned().collect(),
                None => HashSet::new(),
            };
            // 用户刚改了「给谁用」（标走或取消）：照办，不受防来回摘接限制
            user = st.prev.as_ref().is_some_and(|prev| *prev != away_now);
            st.prev = Some(away_now.clone());
            st.seen.retain(|id, _| real_ids.contains(id));
            for id in away_now.iter().filter(|id| real_ids.contains(*id)) {
                st.seen.entry(id.clone()).or_insert(now);
            }
            let parked: Vec<String> = self.parked.list.lock().unwrap().iter().map(|d| d.id.clone()).collect();
            // 别的电脑亲自读出这块显示器在显示它（本机这边常常要过一会儿才读得到）也算切走了
            let theirs = self.elsewhere_by_others();
            st.keep.retain(|id| away_now.contains(id) && !mine.away.contains(id) && !theirs.contains(id) && !fresh.contains(id));
            // 别的电脑读出它那一份「不在显示我」，而本机也接着这块显示器：多半就是在显示本机（本机这一路刚启用时常常一时读不到）
            let shown_here = self.shown_here_by_others();
            // 摘掉了的屏本机读不到，只能听别的电脑的：它读出切走了，就把这块屏接回来给本机用
            for id in away_now.iter().filter(|id| {
                !fresh.contains(*id) && ((real_ids.contains(*id) && mine.here.contains(*id)) || ((real_ids.contains(*id) || parked.contains(*id)) && shown_here.contains(*id)))
            }) {
                st.keep.insert(id.clone());
            }
            let wait: Vec<String> = away_now
                .iter()
                .filter(|id| !fresh.contains(*id) && !st.keep.contains(*id) && !parked.contains(*id) && !mine.away.contains(*id))
                .filter(|id| st.seen.get(*id).is_some_and(|t| now.duration_since(*t) < Duration::from_secs(2)))
                .cloned()
                .collect();
            if !wait.is_empty() {
                *self.zones_recheck.lock().unwrap() = Some(now + Duration::from_millis(2100));
            }
            away_now.retain(|id| !st.keep.contains(id) && !wait.contains(id));
        }
        // 别的电脑亲自读出这块显示器正在显示它：本机这一份自动从桌面上摘掉（Windows），切回来时自动恢复
        let auto = self.auto_away(&away_now);
        away_now.extend(auto.iter().cloned());
        self.parked.sync(&self.cfg.platform, &self.real, &self.cfg.dir, &away_now, &auto, &claimed, user, &self.ev_tx);
        if self.parked.flap.lock().unwrap().paused() {
            // 停的这阵过了再看一次
            let mut r = self.zones_recheck.lock().unwrap();
            if r.is_none() {
                *r = Some(Instant::now() + Duration::from_secs(10));
            }
        }
        self.wake_idle();
        self.refresh_monitor_ids();
        // 本机自己读出「在显示别的电脑」的屏：光标也不进去（推出来的只影响连接，不挡本机光标，免得推错了挡住看得见的屏）
        if let Some(r) = self.showing.get(&self.me.id) {
            away_now.extend(r.away.iter().cloned());
        }
        self.hub.set_away(away_now);
        if !self.collab || !self.input_ok || !self.permission {
            self.shared.lock().unwrap().edges.clear();
            self.hub.set_zones(vec![]);
            return;
        }
        let z = self.world().zones(&self.me.id, &|d| self.available(d));
        self.shared.lock().unwrap().edges = z
            .iter()
            .map(|z| serde_json::json!({ "display": z.display, "side": format!("{:?}", z.side).to_lowercase(), "from": z.from, "to": z.to, "at": z.at, "to_dev": z.target_dev, "via": z.via }))
            .collect();
        self.hub.set_zones(z);
    }

    /// 本机接着但没启用的显示器，别的在线电脑亲自读出「它切走了、不在显示我」：多半是切到了本机这一路，
    /// 自动启用（Windows 扩展到它），用户不用再按 Win+P。协同开着才做；同一次切换只启用一次
    fn wake_idle(&self) {
        let want = self.idle_to_wake();
        let fresh: Vec<&String> = want.iter().filter(|n| !self.idle_woken.contains(*n)).collect();
        if !fresh.is_empty() && self.parked.flap.lock().unwrap().paused() {
            return; // 防来回摘接停着：先不启用，停完了下一次看到还是这样再启用
        }
        if !fresh.is_empty() {
            log::info!("别的电脑读出显示器切走了，在本机启用：{fresh:?}");
            let why = serde_json::json!({ "awayByOthers": self.showing.iter().filter(|(d, _)| **d != self.me.id).map(|(d, r)| (d.clone(), r.away.iter().cloned().collect::<Vec<_>>())).collect::<HashMap<_, _>>() });
            self.parked.flap.lock().unwrap().record_why("enable", fresh.iter().map(|s| s.to_string()).collect(), why);
            let _ = self.ev_tx.send(Ev::Cmd(Cmd::EnableIdle(Some(want.iter().cloned().collect()))));
        }
        let _ = self.ev_tx.send(Ev::Cmd(Cmd::IdleWoken(want)));
    }

    fn idle_to_wake(&self) -> HashSet<String> {
        if !self.collab || self.idle.is_empty() || !self.cfg.platform.can_detach() {
            return HashSet::new();
        }
        let parked = self.parked.list.lock().unwrap().clone();
        self.idle
            .iter()
            .filter(|m| !parked.iter().any(|p| crate::geometry::same_monitor(&p.name, &m.name)))
                        .filter(|m| {
                self.trusted.values().filter(|p| self.sessions.contains_key(&p.id)).any(|p| {
                    let away = self.showing.get(&p.id).map(|r| &r.away);
                    p.displays.iter().any(|d| crate::geometry::same_monitor(&d.name, &m.name) && away.is_some_and(|a| a.contains(&d.id)))
                })
            })
            .map(|m| m.name.clone())
            .collect()
    }

    /// 本机该自动摘掉的屏：另一台在线电脑自己读出「这块显示器在显示我」，本机同型号的那一份就是看不见的。
    /// 只信别的电脑亲自读到的（本机自己读到的只挡光标：摘掉以后本机就读不到了，会摘了又放）。
    /// 协同开着才做；用户在面板里指定过「给谁用」的显示器听用户的
    /// 别的在线电脑亲自读出它那一份「不在显示我」的显示器，本机同型号的屏（本机屏 id）
    fn shown_here_by_others(&self) -> HashSet<String> {
        self.me
            .displays
            .iter()
            .filter(|m| {
                self.trusted.values().filter(|p| self.sessions.contains_key(&p.id)).any(|p| {
                    let away = self.showing.get(&p.id).map(|r| &r.away);
                    p.displays.iter().any(|d| crate::geometry::same_monitor(&d.name, &m.name) && away.is_some_and(|a| a.contains(&d.id)))
                })
            })
            .map(|m| m.id.clone())
            .collect()
    }

    /// 别的在线电脑亲自读出「在显示我」，推出来本机上不在显示的屏（本机屏 id）
    fn elsewhere_by_others(&self) -> HashSet<String> {
        let mut others = self.showing.clone();
        others.remove(&self.me.id);
        if others.values().all(|r| r.here.is_empty()) {
            return HashSet::new();
        }
        let infos = self.device_infos();
        let online: Vec<(&str, &[Display])> =
            infos.iter().filter(|d| d.id == self.me.id || self.sessions.contains_key(&d.id)).map(|d| (d.id.as_str(), d.displays.as_slice())).collect();
        let prefix = format!("{}/", self.me.id);
        crate::monitor::elsewhere(&online, &others).into_iter().filter_map(|k| k.strip_prefix(&prefix).map(str::to_string)).collect()
    }

    fn auto_away(&self, already: &HashSet<String>) -> HashSet<String> {
        let mut hold = self.auto_hold.lock().unwrap();
        if !self.collab || !self.cfg.platform.can_detach() {
            hold.clear();
            return HashSet::new();
        }
        // 本机自己读出在显示本机的：两边说法矛盾，不摘
        let mine_here = self.showing.get(&self.me.id).map(|r| r.here.clone()).unwrap_or_default();
        // 让本机摘掉它的那台电脑掉线了（退出软件、睡眠、断网、关机）：显示器多半还在显示它，先不接回来，
        // 免得光标和窗口跑进看不见的屏。显示器真的切过来时 Windows 会自己启用它，本机读到「在显示本机」就放开
        // 那台电脑还在线也一样：它的读数时有时无（读不出来≠切走了），只有它亲自读出切走了、或本机读出在显示本机才接回来，
        // 不然读数一闪就摘一次接一次，桌面跟着来回重排
        let name_of = |id: &str| self.me.displays.iter().find(|d| d.id == id).map(|d| d.name.clone()).unwrap_or_default();
        let peer_away = |peer: &str, id: &str| {
            let name = name_of(id);
            let away = self.showing.get(peer).map(|r| &r.away);
            self.trusted.get(peer).is_some_and(|p| p.displays.iter().any(|d| crate::geometry::same_monitor(&d.name, &name) && away.is_some_and(|a| a.contains(&d.id))))
        };
        hold.retain(|id, peer| !mine_here.contains(id) && !peer_away(peer, id));
        let mut out: HashSet<String> = hold.keys().filter(|id| !already.contains(*id)).cloned().collect();
        let mut others = self.showing.clone();
        others.remove(&self.me.id);
        // 「在显示我」要连着报够 3 秒才算：读不准的屏（比如 Mac 经转接芯片读 ASUS）偶尔冒一下的读数不拿来摘本机的屏
        let now = Instant::now();
        let mut young = false;
        for (dev, r) in others.iter_mut() {
            r.here.retain(|id| {
                let ok = self.here_since.get(&format!("{dev}/{id}")).is_some_and(|t| now.duration_since(*t) >= HERE_STEADY);
                young |= !ok;
                ok
            });
        }
        if young {
            let mut r = self.zones_recheck.lock().unwrap();
            if r.is_none_or(|t| t > now + HERE_STEADY) {
                *r = Some(now + HERE_STEADY + Duration::from_millis(100));
            }
        }
        if others.values().all(|r| r.here.is_empty()) {
            return out;
        }
        let infos = self.device_infos();
        let online: Vec<(&str, &[Display])> =
            infos.iter().filter(|d| d.id == self.me.id || self.sessions.contains_key(&d.id)).map(|d| (d.id.as_str(), d.displays.as_slice())).collect();
        let pins: Vec<String> = self.layout.get("pinned").and_then(|p| p.as_object()).map(|m| m.keys().cloned().collect()).unwrap_or_default();
        let prefix = format!("{}/", self.me.id);
        let fresh: Vec<String> = crate::monitor::elsewhere(&online, &others)
            .into_iter()
            .filter_map(|k| k.strip_prefix(&prefix).map(str::to_string))
            .filter(|id| !already.contains(id) && !mine_here.contains(id))
            .filter(|id| !pins.iter().any(|p| crate::geometry::same_monitor(p, &name_of(id))))
            .collect();
        for id in fresh {
            let name = name_of(&id);
            let cause = online.iter().find(|(dev, ds)| {
                *dev != self.me.id && others.get(*dev).is_some_and(|r| ds.iter().any(|d| r.here.contains(&d.id) && crate::geometry::same_monitor(&d.name, &name)))
            });
            if let Some((dev, _)) = cause {
                hold.insert(id.clone(), dev.to_string());
            }
            out.insert(id);
        }
        out
    }

    /// 本机没标、但别的电脑上同一块显示器（型号名一样）被标成「给别的电脑用」的屏：它该给本机用了
    fn claimed_displays(&self, away: &HashSet<String>) -> HashSet<String> {
        let all = crate::geometry::away_list(&self.layout);
        let theirs: Vec<&str> = self
            .trusted
            .values()
            .flat_map(|p| p.displays.iter().filter(|d| all.contains(&format!("{}/{}", p.id, d.id))).map(|d| d.name.as_str()))
            .collect();
        self.me.displays.iter().filter(|d| !away.contains(&d.id) && theirs.iter().any(|n| crate::geometry::same_monitor(n, &d.name))).map(|d| d.id.clone()).collect()
    }

    /// 显示器变化（插拔、改分辨率、改缩放、摘掉 / 恢复）
    fn refresh_displays(&mut self) {
        self.refresh_displays_from("poll");
    }

    fn refresh_displays_from(&mut self, by: &'static str) {
        if self.displays_busy {
            // 系统通知优先：记成 event，读完马上再读一次
            if self.displays_again != Some("event") {
                self.displays_again = Some(by);
            }
            return;
        }
        self.displays_busy = true;
        let (p, tx) = (self.cfg.platform.clone(), self.ev_tx.clone());
        let spawned = std::thread::Builder::new().name("ulpc-displays".into()).spawn(move || {
            let t = Instant::now();
            let real = p.displays();
            let ms = t.elapsed().as_secs_f32() * 1000.0;
            // 接着但没启用的显示器：只在能读的系统上读，很快（CCD 查询，不开设备）
            let idle = p.idle_monitors();
            let _ = tx.send(Ev::Cmd(Cmd::DisplaysRead(real, by, ms, idle)));
        });
        if spawned.is_err() {
            self.displays_busy = false;
        }
    }

    fn on_displays_read(&mut self, real: Vec<Display>, by: &'static str, ms: f32, idle: Vec<crate::input::IdleMonitor>) {
        self.displays_busy = false;
        if idle != self.idle {
            log::info!("接着但没启用的显示器：{:?}", idle.iter().map(|m| m.name.as_str()).collect::<Vec<_>>());
            self.idle = idle;
            self.notify(Notice::Devices);
            self.wake_idle();
        }
        if ms > 50.0 {
            log::info!("读显示器花了 {ms:.0}ms（{by}，在后台线程，没卡键鼠）");
        }
        self.loop_stats.displays_max_ms = self.loop_stats.displays_max_ms.max(ms);
        if !real.is_empty() {
            self.real = real.clone();
        }
        self.apply_displays(real, by);
        if let Some(again) = self.displays_again.take() {
            self.refresh_displays_from(again);
        }
    }

    fn apply_displays(&mut self, real: Vec<Display>, by: &'static str) {
        let d = self.parked.merge(real.clone());
        if d != self.me.displays && !real.is_empty() {
            display_log(&self.cfg.dir, serde_json::json!({ "kind": "displays", "by": by, "before": displays_brief(&self.hub_real), "after": displays_brief(&real), "parked": self.parked.list.lock().unwrap().iter().map(|d| d.id.clone()).collect::<Vec<_>>() }));
            self.hub_real = real.clone();
            self.display_change = Some((by, Instant::now()));
            // 系统说会通知、却是轮询先看到的（比如 Mac 上没有主运行循环）：不再信通知，回到勤快的轮询
            if by == "poll" && self.display_events && self.display_event_at.is_none_or(|t| t.elapsed() > Duration::from_secs(3)) {
                log::info!("屏幕变了但系统没通知，改回轮询");
                self.display_events = false;
            }
            // 换了屏、分辨率或位置：共享屏可能也换了输入，马上读一遍
            self.kick_monitor_watch();
            self.me.displays = d.clone();
            self.hub.set_displays(real);
            for &cid in self.sessions.values() {
                if let Some(c) = self.conns.get(&cid) {
                    let _ = c.tx.send(Msg::Displays(d.clone()));
                }
            }
            self.refresh_zones();
            self.notify(Notice::Devices);
        } else if !real.is_empty() && !self.parked.aliases().is_empty() {
            // 摘掉的屏换了编号又接回来：排列里看不出变化，但要再摘一次
            self.hub.set_displays(real);
            self.refresh_zones();
        }
    }

    fn save_settings(&self) {
        write_atomic(&self.cfg.dir.join("settings.json"), serde_json::json!({ "collab": self.collab, "collabRev": self.collab_rev }).to_string().as_bytes());
    }

    /// 检查权限，有权限就装钩子（协同模式关着时钩子不吞任何事件）。prompt=true 时弹系统授权框
    /// 检查权限；协同模式开着才装钩子（关着时完全不挂钩子，不耗性能）。prompt=true 时弹系统授权框
    fn ensure_input(&mut self, prompt: bool) {
        let p = self.cfg.platform.clone();
        self.permission = p.trusted(prompt);
        if !self.input_ok && self.permission && self.collab {
            match p.start(self.hub.clone()) {
                Ok(()) => self.input_ok = true,
                Err(e) => log::warn!("键鼠钩子装不上：{e}"),
            }
        }
    }

    fn send(&self, peer: &str, m: Msg) -> bool {
        match self.sessions.get(peer).and_then(|c| self.conns.get(c)) {
            Some(c) => c.tx.send(m).is_ok(),
            None => false,
        }
    }

    /// 鼠标位移要不要从蓝牙热备用再抄一份：主连接走局域网、备用是蓝牙、对方认 MvAlt、开关开着
    fn sync_mirror(&mut self, peer: &str) {
        let Some(&main) = self.sessions.get(peer) else { return };
        let want = self.standby.get(peer).copied().filter(|sb| {
            self.bt_race
                && self.conns.get(&main).is_some_and(|c| !c.via.is_bluetooth())
                && self.conns.get(sb).is_some_and(|c| c.via.is_bluetooth() && c.version >= VERSION_RACE)
        });
        let tx = want.and_then(|sb| self.conns.get(&sb)).map(|c| c.tx.clone());
        let Some(c) = self.conns.get_mut(&main) else { return };
        if c.mirror_to != want {
            c.mirror_to = want;
            *c.mirror.lock().unwrap() = tx;
        }
    }

    fn handle(&mut self, ev: Ev) {
        match ev {
            Ev::Input(c) => self.on_input(c),
            Ev::Msg { conn, msg } => self.on_msg(conn, msg),
            Ev::Udp { conn, msg } => self.on_udp(conn, msg),
            Ev::Cmd(c) => self.on_cmd(c),
            Ev::Seen(s) => self.on_seen(s),
            Ev::Accepted(s) => self.spawn_conn(Some(s), None, false, None, false),
            Ev::Bt(b) => self.on_bt(b),
            Ev::Up(up) => self.on_up(*up),
            Ev::Failed { conn, peer, reason, bt } => {
                self.tasks.remove(&conn);
                log::debug!("连接 {conn}{} 失败：{reason}", if bt { "（蓝牙）" } else { "" });
                if let Some(p) = peer {
                    if bt {
                        self.bt_dialing.remove(&p);
                    } else {
                        self.dialing.remove(&p);
                    }
                    if self.pairing.as_ref().is_some_and(|ps| ps.peer == p && ps.conn.is_none()) {
                        // 局域网连不上：还能在蓝牙上看到它就用蓝牙再试一次
                        let dev = self.found.get(&p).and_then(|f| f.bt_dev()).map(str::to_string);
                        match (&mut self.pairing, dev) {
                            (Some(ps), Some(dev)) if !ps.tried_bt => {
                                ps.tried_bt = true;
                                self.spawn_conn(None, Some(Dial::Bt(dev)), true, Some(p), true);
                            }
                            _ => self.pair_fail(Some(reason)),
                        }
                    }
                }
            }
            Ev::Down { conn } => self.on_down(conn),
            Ev::Xfer(p) => self.on_xfer(p),
            Ev::DragEnded { id, dropped } => self.on_drag_ended(id, dropped),
            Ev::Fetched { peer, text } => {
                if peer.is_empty() {
                    self.agent_clip_text("", text);
                } else {
                    self.send(&peer, Msg::ClipboardText { text });
                }
            }
            Ev::PasteKeys { mac } => {
                let m = if mac { keymap::L_GUI } else { keymap::L_CTRL };
                self.injector.key(m, true);
                self.injector.key(0x19, true);
                self.injector.key(0x19, false);
                self.injector.key(m, false);
            }
            Ev::ClipData { peer, data } => self.on_clip_data(peer, *data),
            Ev::ClipWritten { tag, res } => self.on_clip_written(tag, res),
            Ev::ShotFile { req, for_peer, res } => self.on_shot_file(req, for_peer, res),
        }
        self.publish();
    }

    fn hello(&self, pair: bool) -> Msg {
        Msg::Hello { id: self.me.id.clone(), name: self.me.name.clone(), os: self.me.os.clone(), displays: self.me.displays.clone(), version: VERSION, pair }
    }

    fn spawn_conn(&mut self, stream: Option<Wire>, dial: Option<Dial>, initiator: bool, expect: Option<String>, pair: bool) {
        let id = self.next_conn;
        self.next_conn += 1;
        let ev = self.ev_tx.clone();
        let private = self.private.clone();
        let hello = self.hello(pair);
        let reg = self.files.reg.clone();
        let bt = matches!(dial, Some(Dial::Bt(_))) || matches!(stream, Some(Wire::Bluetooth(_)));
        let radio = if matches!(dial, Some(Dial::Bt(_))) { self.bt.as_ref().map(|b| b.handle()) } else { None };
        let h = tokio::spawn(async move {
            let fail = |reason: &str| {
                let _ = ev.send(Ev::Failed { conn: id, peer: expect.clone(), reason: reason.into(), bt });
            };
            let stream = match (stream, dial) {
                (Some(s), _) => s,
                (None, Some(Dial::Tcp(addrs))) => match connect_any(addrs).await {
                    Some(s) => Wire::Tcp(s),
                    None => return fail("unreachable"),
                },
                (None, Some(Dial::Bt(dev))) => match radio {
                    Some(r) => match r.connect(&dev).await {
                        Ok(s) => Wire::Bluetooth(s),
                        Err(e) => return fail(&e),
                    },
                    None => return fail("bluetoothUnavailable"),
                },
                (None, None) => return fail("unreachable"),
            };
            run_conn(ev, id, stream, private, initiator, expect, hello, pair, reg).await
        });
        self.tasks.insert(id, h.abort_handle());
    }

    fn dial(&mut self, peer: String, addrs: Vec<SocketAddr>) {
        if addrs.is_empty() || !self.dialing.insert(peer.clone()) {
            return;
        }
        self.spawn_conn(None, Some(Dial::Tcp(addrs)), true, Some(peer), false);
    }

    fn dial_bt(&mut self, peer: String, dev: String) {
        if self.bt.is_none() || !self.bt_dialing.insert(peer.clone()) {
            return;
        }
        log::info!("用蓝牙连 {}", self.name_of(&peer));
        self.spawn_conn(None, Some(Dial::Bt(dev)), true, Some(peer), false);
    }

    /// 和这台电脑现在走哪条路
    fn via(&self, peer: &str) -> Option<Via> {
        self.sessions.get(peer).and_then(|c| self.conns.get(c)).map(|c| c.via)
    }

    /// 和 peer 之间改走蓝牙了：实时画面停掉（蓝牙传不动），告诉看着的界面原因
    fn went_bluetooth(&mut self, peer: &str) {
        let before = self.streams.len();
        self.streams.retain(|(v, _), _| v != peer);
        if self.streams.len() != before {
            self.refresh_watched();
        }
        let ds: Vec<String> = self.watching.keys().filter(|(d, _)| d == peer).map(|(_, x)| x.clone()).collect();
        for display in ds {
            self.notify(Notice::WatchError { dev: peer.into(), display, reason: "bluetooth".into() });
        }
    }

    fn on_bt(&mut self, b: BtEvent) {
        match b {
            BtEvent::Seen { beacon, dev } => {
                let id = beacon.id.clone();
                self.on_seen(Seen { beacon, addrs: vec![] });
                if let Some(f) = self.found.get_mut(&id) {
                    let now = Instant::now();
                    let first = match &f.bt {
                        Some((d, first, last)) if *d == dev && last.elapsed() < BT_FRESH => *first,
                        _ => now,
                    };
                    f.bt = Some((dev, first, now));
                }
            }
            BtEvent::Incoming(s) => self.spawn_conn(Some(Wire::Bluetooth(s)), None, false, None, false),
            BtEvent::State(st) => {
                log::info!("蓝牙：{st:?}");
                self.notify(Notice::Devices);
            }
        }
    }

    fn close(&mut self, conn: u64) {
        if let Some(c) = self.conns.remove(&conn) {
            c.task.abort();
            if self.standby.get(&c.peer) == Some(&conn) {
                self.standby.remove(&c.peer);
                self.notify(Notice::Devices);
                return;
            }
            if self.sessions.get(&c.peer) == Some(&conn) {
                // 另一条路还连着：立刻换过去，键鼠不断
                if let Some(alt) = self.standby.remove(&c.peer).filter(|a| self.conns.contains_key(a)) {
                    self.sessions.insert(c.peer.clone(), alt);
                    let via = self.conns[&alt].via;
                    log::info!("{} 换到{}", self.name_of(&c.peer), if via.is_bluetooth() { "蓝牙" } else { "局域网" });
                    if via.is_bluetooth() {
                        self.went_bluetooth(&c.peer);
                    }
                    self.alt_try.insert(c.peer.clone(), (Instant::now() + Duration::from_secs(1), Duration::from_secs(2)));
                    self.notify(Notice::Devices);
                    return;
                }
                self.sessions.remove(&c.peer);
                self.peer_perms.remove(&c.peer);
                self.showing.remove(&c.peer);
                if let Some(p) = self.trusted.get_mut(&c.peer) {
                    p.last_seen = now_ms();
                    self.save_peers();
                }
                self.lost_peer(&c.peer);
            }
        }
    }

    fn lost_peer(&mut self, peer: &str) {
        self.power_lost(peer);
        self.skip_lost(peer);
        self.drop_kb_from(peer);
        if self.kb_to.as_deref() == Some(peer) {
            self.kb_to = None;
            self.hub.set_kb_follow(false);
            self.notify(Notice::Keyboard { dev: None, name: None });
        }
        if matches!(&self.focus, Focus::Remote { peer: p, .. } if p == peer) {
            let exit = match &self.focus {
                Focus::Remote { exit, .. } => *exit,
                _ => unreachable!(),
            };
            self.release_local(Some(exit));
        }
        if self.controlled_by.as_deref() == Some(peer) {
            self.injector.release_all();
            self.controlled_by = None;
            self.notify(Notice::ControlledBy { dev: None, name: None });
        }
        self.streams.retain(|(v, _), _| v != peer);
        self.refresh_watched();
        if self.view_ctl.as_deref() == Some(peer) {
            self.view_ctl = None;
            self.hub.set_esc_watch(false);
            self.notify(Notice::ViewEnded { dev: peer.into(), reason: "offline".into() });
        }
        self.agent_lost_peer(peer);
        self.next_try.insert(peer.into(), (Instant::now(), Duration::from_millis(250)));
        self.refresh_zones();
        self.notify(Notice::Devices);
    }

    /// 被控方：别的电脑来接管本机键鼠，光标放到 (x, y)
    fn accept_control(&mut self, peer: &str, x: i32, y: i32) {
        if !self.collab || !self.input_ok {
            self.send(peer, Msg::Reject);
            return;
        }
        // 重新接管时锁的状态由控制方随后再说（Lock 跟在 Enter 后面）
        self.lock_from = None;
        self.in_gate.reset();
        log::info!("{peer} 开始控制本机（进来在 {x},{y}）");
        if let Some(old) = self.controlled_by.replace(peer.to_string()) {
            if old != peer {
                self.injector.release_all();
                self.send(&old, Msg::Reject);
            }
        }
        // 自己正在控制别人时被接管：先把自己的键鼠收回来。只交出去的键盘也回来：指针到了这台，这台的键盘就该打在这台
        if !matches!(self.focus, Focus::Local) {
            self.release_local(None);
        }
        self.kb_back();
        self.injector.enter(x, y);
        let name = self.name_of(peer);
        self.notify(Notice::ControlledBy { dev: Some(peer.to_string()), name: Some(name) });
    }

    // —— 键盘跟着最后一次点击走 ——
    // 规则只有一条：键盘打在「最后一次真的点击发生的那台电脑」上，不管那一下是哪只鼠标点的。
    // - 一台电脑上发生了点击（本机鼠标点本机，或者别的电脑的鼠标过来点的）：这台自己的键盘回到本机，
    //   并告诉所有连着的电脑（PointerHere）
    // - 收到 PointerHere 的电脑：自己的鼠标在本机（没交出去）时，键盘跟过去（KeyboardHere + Key）；
    //   自己的鼠标正在别的电脑上时，键盘跟着鼠标走，不动
    // - 只交键盘不占用对方的「被控制」：对方身上正在动的别的鼠标不受影响
    // AI 的点击不算（不该把人的键盘拉走）

    /// 本机物理鼠标在本机点了一下
    fn on_local_click(&mut self) {
        self.drag_none = false;
        if matches!(self.focus, Focus::Local) {
            self.clicked_here();
        }
    }

    /// 本机上刚有一次真的点击：本机键盘回本机，告诉别的电脑
    fn clicked_here(&mut self) {
        if !self.collab {
            return;
        }
        self.kb_back();
        if self.click_said.is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
            return;
        }
        self.click_said = Some(Instant::now());
        for peer in self.kb_peers() {
            self.send(&peer, Msg::PointerHere);
        }
    }

    /// 连着、认 PointerHere 的电脑（不限于排列里挨着的：键盘可以跟到任何一台被点过的电脑）
    fn kb_peers(&self) -> Vec<String> {
        let mut v: Vec<String> = self.sessions.keys().filter(|d| self.peer_version(d).is_some_and(|v| v >= VERSION_KB_FOLLOW)).cloned().collect();
        v.sort();
        v
    }

    /// 那台刚被点过：本机鼠标在本机时，本机键盘跟过去（本机鼠标不动）
    fn on_pointer_here(&mut self, peer: &str) {
        if !self.collab || !self.input_ok || !matches!(self.focus, Focus::Local) || self.kb_to.as_deref() == Some(peer) {
            return;
        }
        // 总览里正在「操作」那台：按键由面板转过去，不另外跟
        if self.view_ctl.as_deref() == Some(peer) {
            return;
        }
        self.kb_back();
        let legacy = self.peer_version(peer).is_none_or(|v| v < VERSION_KB_ONLY);
        if !self.send(peer, if legacy { Msg::EnterHere } else { Msg::KeyboardHere }) {
            return;
        }
        self.kb_to = Some(peer.to_string());
        self.hub.set_kb_follow(true);
        let name = self.name_of(peer);
        self.notify(Notice::Keyboard { dev: Some(peer.to_string()), name: Some(name) });
    }

    /// 别的电脑只把键盘交过来了 / 收回去了
    fn on_keyboard_from(&mut self, peer: &str, on: bool) {
        if on {
            if self.collab && self.input_ok {
                self.kb_from.entry(peer.to_string()).or_default();
            }
        } else {
            self.drop_kb_from(peer);
        }
    }

    /// 别的电脑的键盘按了一个键：Mac 和 Windows 之间 ⌘/Ctrl 对调（复制粘贴同一个手势）。
    /// Mac 键盘操作 Windows 时 Win 键：Mac 的 Control = Win（Control+P 投屏、Control+D 桌面……），
    /// 单按一下 ⌘ = 按一下 Win（开始菜单）。Win+L 系统不让模拟，直接锁屏
    fn peer_key(&mut self, peer: &str, other_os: &str, raw: u16, down: bool) {
        let swap = other_os != self.me.os && (other_os == "macos" || self.me.os == "macos");
        let hid = if swap { keymap::swap_cmd_ctrl(raw) } else { raw };
        let mac_on_win = other_os == "macos" && self.me.os == "windows";
        let is_cmd = raw == keymap::L_GUI || raw == keymap::R_GUI;
        if mac_on_win {
            if down {
                self.cmd_tap = if is_cmd { Some(raw) } else { None };
            }
            if down && hid == keymap::L_KEY && (self.injector.holds(keymap::L_GUI) || self.injector.holds(keymap::R_GUI)) {
                log::info!("Win+L：锁屏");
                self.cfg.platform.lock_screen();
                return;
            }
        }
        if let Some(held) = self.kb_from.get_mut(peer) {
            if down {
                held.insert(hid);
            } else {
                held.remove(&hid);
            }
        }
        self.injector.key(hid, down);
        if mac_on_win && !down && is_cmd && self.cmd_tap.take() == Some(raw) {
            self.injector.key(keymap::L_GUI, true);
            self.injector.key(keymap::L_GUI, false);
        }
    }

    /// 那台不再只把键盘交给本机：松开它按着、还没抬起的键（只它的）
    fn drop_kb_from(&mut self, peer: &str) {
        if let Some(held) = self.kb_from.remove(peer) {
            for hid in held {
                self.injector.key(hid, false);
            }
        }
    }

    /// 状态自检（每 0.25 秒，只在键鼠交出去时做事）：显示「在别的电脑上」，但本机光标其实在本机动了，
    /// 或者钩子已经不拦了，就收回来，状态、键盘、对方的提示一起回到本机，不卡在错的那台上
    fn check_handoff(&mut self) {
        if !matches!(self.focus, Focus::Remote { .. }) {
            self.park = None;
            return;
        }
        if !self.hub.grabbed() {
            log::warn!("显示键鼠在别的电脑上，但本机已经不拦键鼠了：收回");
            self.park = None;
            self.release_local(None);
            return;
        }
        let c = self.cfg.platform.cursor();
        // 屏刚变过（插拔、摘 / 接屏、分辨率）：系统自己会挪光标，不是人在本机动鼠标。重新停好，不收回
        // （交出去之前很久的变化不算，比如刚启动时第一次读到屏）
        let since = self.remote_at.map(|t| t.checked_sub(Duration::from_millis(500)).unwrap_or(t));
        let recent = |t: Instant| t.elapsed() < Duration::from_secs(3) && since.is_some_and(|s| t >= s);
        let settling = self.display_change.is_some_and(|(_, t)| recent(t)) || self.display_event_at.is_some_and(recent) || self.parked.busy();
        if settling {
            if self.park.is_some_and(|p| p != c) {
                log::info!("键鼠交出期间屏变了，光标被系统从 {:?} 挪到 {c:?}：重新停好", self.park);
                self.cfg.platform.grab(c.0, c.1);
                self.park = None;
            }
            return;
        }
        // 钩子当场冻住过本机光标（Mac 上系统把鼠标重新关联了）：键鼠一直在给别的电脑，换个停放点就好
        let drifts = crate::input::GRAB_DRIFTS.load(std::sync::atomic::Ordering::Relaxed);
        if drifts != self.drifts_seen {
            self.drifts_seen = drifts;
            log::warn!("交出期间本机光标被系统放开、已当场冻住（第 {drifts} 次）");
            self.park = Some(c);
            return;
        }
        match self.park {
            None => self.park = Some(c),
            Some(p) if (c.0 - p.0).abs() > 40 || (c.1 - p.1).abs() > 40 => {
                log::warn!("键鼠交出去了，本机光标却从 {p:?} 动到了 {c:?}：本机鼠标在本机用，收回");
                crate::input::note_edge(5);
                self.park = None;
                self.release_local(None);
            }
            _ => {}
        }
    }

    /// 只交出去的键盘收回本机
    fn kb_back(&mut self) {
        let Some(p) = self.kb_to.take() else { return };
        self.hub.set_kb_follow(false);
        let legacy = self.peer_version(&p).is_none_or(|v| v < VERSION_KB_ONLY);
        self.send(&p, if legacy { Msg::Release } else { Msg::KeyboardGone });
        self.notify(Notice::Keyboard { dev: None, name: None });
    }

    /// 键鼠直接跳到那台（地图总览「操控」、热键），不管挨不挨着
    fn cmd_take_control(&mut self, id: String) {
        if !self.collab || !self.input_ok || !self.sessions.contains_key(&id) {
            return;
        }
        let Some(d) = self.trusted.get(&id).and_then(|p| p.displays.first().cloned()) else { return };
        if let Focus::Remote { peer, .. } = &self.focus {
            let p = peer.clone();
            self.send(&p, Msg::Release);
        } else if !self.hub.force_grab() {
            return;
        }
        let exit = self.cfg.platform.cursor();
        let (x, y) = (d.x + d.width as i32 / 2, d.y + d.height as i32 / 2);
        self.enter_remote(id, d.id, x, y, exit);
    }

    // —— 热键切电脑、防误切、找光标 ——

    fn apply_switch(&mut self) {
        self.switch = SwitchCfg::from_prefs(&self.prefs);
        self.hub.set_switch(self.switch.clone());
        self.in_gate.reset();
    }

    fn peer_has(&self, peer: &str, v: u16) -> bool {
        self.sessions.get(peer).and_then(|c| self.conns.get(c)).is_some_and(|c| c.version >= v)
    }

    /// 热键编号（1..9 → 电脑 id）：所有电脑按同一份排列和偏好算，同一个数字在每台上都指同一台
    fn numbers(&self) -> Vec<(u8, String)> {
        let w = World::new(&self.layout, &self.device_infos());
        let mut pos: HashMap<&str, (i64, i64)> = HashMap::new();
        for r in &w.rects {
            let e = pos.entry(r.dev.as_str()).or_insert((r.x, r.y));
            *e = (e.0.min(r.x), e.1.min(r.y));
        }
        let mut ids: Vec<(&str, &str)> = vec![(self.me.id.as_str(), self.me.name.as_str())];
        ids.extend(self.trusted.values().map(|p| (p.id.as_str(), p.name.as_str())));
        // 不在排列里的按名字排（每台电脑算出来一样）
        ids.sort_by(|a, b| a.1.cmp(b.1).then(a.0.cmp(b.0)));
        let devs: Vec<(String, Option<(i64, i64)>)> = ids.iter().map(|(id, _)| (id.to_string(), pos.get(id).copied())).collect();
        crate::switch::numbering(&devs, self.prefs.get("switchNums").unwrap_or(&serde_json::Value::Null))
    }

    /// 修饰键 + 数字：键鼠直接去那台（不管挨不挨着），到了亮一圈告诉人光标在哪
    fn switch_to(&mut self, n: u8) {
        let Some((_, id)) = self.numbers().into_iter().find(|(k, _)| *k == n) else { return };
        if id == self.me.id {
            self.release_local(None);
            self.end_view("released");
            let (x, y) = self.cfg.platform.cursor();
            self.ring(x, y, "here".into());
            return;
        }
        if matches!(&self.focus, Focus::Remote { peer, .. } if *peer == id) {
            self.find_cursor("here");
            return;
        }
        if !self.collab || !self.input_ok || !self.sessions.contains_key(&id) {
            log::info!("热键切到 {id}：没开协同或对方不在线");
            return;
        }
        self.end_view("released");
        self.cmd_take_control(id.clone());
        if matches!(&self.focus, Focus::Remote { peer, .. } if *peer == id) && self.peer_has(&id, VERSION_SWITCH) {
            self.send(&id, Msg::Switch(SwitchMsg::FindCursor));
        }
    }

    fn set_lock(&mut self, on: bool) {
        self.locked = on;
        self.hub.set_locked(on);
        match &self.focus {
            Focus::Remote { peer, .. } if self.peer_has(peer, VERSION_SWITCH) => {
                let p = peer.clone();
                self.send(&p, Msg::Switch(SwitchMsg::Lock(on)));
            }
            _ => {
                let (x, y) = self.cfg.platform.cursor();
                self.ring(x, y, if on { "lock" } else { "unlock" }.into());
            }
        }
        self.notify(Notice::Locked { on });
        self.publish();
    }

    /// 光标在哪台就在哪台亮一圈
    fn find_cursor(&mut self, kind: &str) {
        if let Focus::Remote { peer, .. } = &self.focus {
            if self.peer_has(peer, VERSION_SWITCH) {
                let p = peer.clone();
                self.send(&p, Msg::Switch(SwitchMsg::FindCursor));
            }
            return;
        }
        let (x, y) = if self.controlled_by.is_some() { self.injector.pos() } else { self.cfg.platform.cursor() };
        self.ring(x, y, kind.into());
    }

    fn on_switch_msg(&mut self, peer: &str, m: SwitchMsg) {
        let mine = self.controlled_by.as_deref() == Some(peer);
        let (x, y) = if mine { self.injector.pos() } else { self.cfg.platform.cursor() };
        match m {
            SwitchMsg::FindCursor => self.ring(x, y, "find".into()),
            SwitchMsg::Lock(on) => {
                if !mine {
                    return;
                }
                let was = self.lock_from.as_deref() == Some(peer);
                self.lock_from = on.then(|| peer.to_string());
                if was != on {
                    self.ring(x, y, if on { "lock" } else { "unlock" }.into());
                }
            }
        }
    }

    /// 别的电脑交过来的光标在边上停够了：还在那条边上就交出去
    fn dwell_check(&mut self) {
        let Some(peer) = self.controlled_by.clone() else { return };
        let Some((display, side)) = self.in_gate.due(&self.switch, Instant::now()) else { return };
        let displays = self.hub.usable_displays();
        let Some(d) = displays.iter().find(|d| d.id == display) else { return };
        let (x, y) = self.injector.pos();
        let on_edge = match side {
            crate::geometry::Side::Left => x <= d.x,
            crate::geometry::Side::Right => x >= d.x + d.width as i32 - 1,
            crate::geometry::Side::Top => y <= d.y,
            crate::geometry::Side::Bottom => y >= d.y + d.height as i32 - 1,
        };
        if !on_edge || (self.lock_from.is_some() && self.lock_from == self.controlled_by) || !self.hub.may_leave(x, y) {
            return;
        }
        let push = crate::input::Push { display, side, x, y };
        self.push_out(&peer, push, &displays);
    }

    fn release_local(&mut self, warp: Option<(i32, i32)>) {
        if let Focus::Remote { peer, .. } = &self.focus {
            log::info!("键鼠从 {peer} 收回本机（落在 {warp:?}，左键{}）", if self.hub.is_down(0) { "按着" } else { "没按" });
        }
        self.kb_back();
        if let Focus::Remote { peer, .. } = std::mem::replace(&mut self.focus, Focus::Local) {
            self.send(&peer, Msg::Release);
            self.notify(Notice::Focus { dev: None, name: None });
        }
        self.hub.release(warp);
    }

    fn on_seen(&mut self, s: Seen) {
        let id = s.beacon.id.clone();
        if id == self.me.id {
            return;
        }
        let fresh = !self.found.contains_key(&id);
        let f = self.found.entry(id.clone()).or_insert(Found { beacon: s.beacon.clone(), addrs: vec![], seen: Instant::now(), lan_seen: None, bt: None });
        f.beacon = s.beacon;
        f.seen = Instant::now();
        if !s.addrs.is_empty() {
            f.lan_seen = Some(Instant::now());
        }
        for a in s.addrs {
            if !f.addrs.contains(&a) {
                f.addrs.insert(0, a);
            }
        }
        f.addrs.truncate(4);
        if let Some(p) = self.trusted.get_mut(&id) {
            // 名字可能改过
            if p.name != f.beacon.name {
                p.name = f.beacon.name.clone();
            }
            // 听到了就立刻试着连（刚唤醒、刚插网线）
            if !self.sessions.contains_key(&id) {
                self.next_try.insert(id.clone(), (Instant::now(), Duration::from_millis(250)));
            }
        } else if fresh {
            self.notify(Notice::Found);
        }
    }

    fn tick(&mut self, n: u64) {
        let now = Instant::now();
        let t = Instant::now();
        self.agent_tick();
        self.clip_tick();
        self.loop_stats.record("tick.agent", t);
        self.check_handoff();
        self.files_sync_trusted();
        // 断线检测和测延迟
        if n.is_multiple_of(4) {
            let t = self.epoch.elapsed().as_micros() as u64;
            let dead: Vec<u64> = self.conns.iter().filter(|(_, c)| now - c.last_rx > DEAD_AFTER).map(|(&id, _)| id).collect();
            for id in dead {
                log::info!("连接 {id} 超时");
                self.close(id);
            }
            for (&cid, c) in &self.conns {
                if self.sessions.get(&c.peer) == Some(&cid) || self.standby.get(&c.peer) == Some(&cid) {
                    let _ = c.tx.send(Msg::Ping { t });
                }
            }
        }
        // 重连
        let want: Vec<String> = self.trusted.keys().filter(|id| !self.sessions.contains_key(*id) && !self.dialing.contains(*id)).cloned().collect();
        for id in want {
            let (at, backoff) = self.next_try.get(&id).copied().unwrap_or((now, Duration::from_millis(500)));
            if now < at {
                continue;
            }
            let mut addrs: Vec<SocketAddr> = self.found.get(&id).map(|f| f.addrs.clone()).unwrap_or_default();
            for a in self.trusted[&id].addrs.iter().filter_map(|a| a.parse().ok()) {
                if !addrs.contains(&a) {
                    addrs.push(a);
                }
            }
            self.next_try.insert(id.clone(), (now + backoff, (backoff * 2).min(Duration::from_secs(4))));
            // 蓝牙上看得到：两边都会去连，id 小的马上连，id 大的等一会儿（对方可能不能被连）再连，免得撞车
            let bt = self.found.get(&id).and_then(|f| {
                let dev = f.bt_dev()?;
                let since = f.bt.as_ref()?.1;
                (self.me.id < id || since.elapsed() > Duration::from_secs(8)).then(|| dev.to_string())
            });
            let lan_fresh = self.found.get(&id).and_then(|f| f.lan_seen).is_some_and(|t| t.elapsed() < FOUND_TTL);
            self.dial(id.clone(), addrs);
            // 局域网上刚看到它就先等局域网的结果
            if let Some(dev) = bt.filter(|_| !lan_fresh && !self.bt_dialing.contains(&id)) {
                self.dial_bt(id, dev);
            }
        }
        // 已经连着的：补上另一条路。走蓝牙的试局域网（换回更快的路），走局域网的补一条蓝牙热备用
        if n.is_multiple_of(4) {
            let peers: Vec<String> = self.sessions.keys().filter(|p| !self.standby.contains_key(*p)).cloned().collect();
            for id in peers {
                let Some(via) = self.via(&id) else { continue };
                let (at, backoff) = self.alt_try.get(&id).copied().unwrap_or((now, Duration::from_secs(2)));
                if now < at {
                    continue;
                }
                if via.is_bluetooth() {
                    if self.dialing.contains(&id) {
                        continue;
                    }
                    let mut addrs: Vec<SocketAddr> = self.found.get(&id).map(|f| f.addrs.clone()).unwrap_or_default();
                    if let Some(p) = self.trusted.get(&id) {
                        addrs.extend(p.addrs.iter().filter_map(|a| a.parse::<SocketAddr>().ok()).filter(|a| !addrs.contains(a)).collect::<Vec<_>>());
                    }
                    if addrs.is_empty() {
                        continue;
                    }
                    self.alt_try.insert(id.clone(), (now + backoff, (backoff * 2).min(Duration::from_secs(15))));
                    self.dial(id, addrs);
                } else {
                    let Some(dev) = self.found.get(&id).and_then(|f| f.bt_dev()).map(str::to_string) else { continue };
                    if self.bt_dialing.contains(&id) || !(self.me.id < id || self.found.get(&id).and_then(|f| f.bt.as_ref()).is_some_and(|b| b.1.elapsed() > Duration::from_secs(20))) {
                        continue;
                    }
                    self.alt_try.insert(id.clone(), (now + backoff, (backoff * 2).min(Duration::from_secs(30))));
                    self.dial_bt(id, dev);
                }
            }
        }
        if n.is_multiple_of(4) {
            let t = Instant::now();
            self.power_tick();
            self.skip_tick();
            self.loop_stats.record("tick.power", t);
        }
        // 显示器变化（插拔、改分辨率、改缩放）
        // 协同开着每 5 秒看一次权限；关着时 30 秒一次（界面打开时会主动刷新）
        if (self.collab && n % 20 == 4) || n % 120 == 4 {
            let t = Instant::now();
            self.refresh_perms();
            self.loop_stats.record("tick.perms", t);
        }
        if self.zones_recheck.lock().unwrap().is_some_and(|t| now >= t) {
            *self.zones_recheck.lock().unwrap() = None;
            self.refresh_zones();
        }
        if self.park_retry.is_some_and(|(t, _)| now >= t) {
            if let Some((_, n)) = self.park_retry {
                self.park_retry = Some((now + Duration::from_secs(3600 * 24 * 365), n));
            }
            *self.parked.failed.lock().unwrap() = None;
            self.refresh_zones();
        }
        // 收到系统通知后的几次复查
        if self.display_recheck.first().is_some_and(|t| now >= *t) {
            self.display_recheck.remove(0);
            self.refresh_displays_from("event");
        }
        // 屏幕变化：系统会通知时只是兜底（协同开着 10 秒、关着 30 秒看一次）；
        // 不会通知时协同开着每 2 秒看一次，关着 8 秒一次（枚举显示器在 Mac 上不算便宜）
        let (on, off) = if self.display_events { (40, 120) } else { (8, 32) };
        if (self.collab && n.is_multiple_of(on)) || n.is_multiple_of(off) {
            let t = Instant::now();
            self.refresh_displays();
            self.loop_stats.record("tick.displays", t);
        }
        if n % 8 == 0 {
            // 附近的电脑过期
            let before = self.found.len();
            self.found.retain(|id, f| f.seen.elapsed() < FOUND_TTL * 10 || self.trusted.contains_key(id));
            if self.found.iter().any(|(id, f)| !self.trusted.contains_key(id) && f.seen.elapsed() > FOUND_TTL) || before != self.found.len() {
                self.notify(Notice::Found);
            }
            // Mac：用户在系统设置里关掉了辅助功能。钩子还在但已经收不到事件，界面要提示，键鼠先收回本机（每 4 秒查一次）
            let check = n % 16 == 0;
            if check && self.collab && self.input_ok && self.permission && !self.cfg.platform.trusted(false) {
                self.permission = false;
                self.release_local(None);
                self.refresh_zones();
                self.notify(Notice::Permission { ok: false });
            } else if check && self.collab && self.input_ok && !self.permission && self.cfg.platform.trusted(false) {
                self.permission = true;
                self.refresh_zones();
                self.notify(Notice::Permission { ok: true });
            }
            // Mac：用户可能刚在系统设置里给了权限（协同关着时不轮询）
            if !self.input_ok && self.collab {
                self.ensure_input(false);
                if self.input_ok {
                    self.refresh_zones();
                    self.notify(Notice::Permission { ok: true });
                }
            }
            if let Some(ps) = &self.pairing {
                if ps.started.elapsed() > PAIR_TTL {
                    self.pair_fail(Some("timeout".into()));
                }
            }
        }
        if n % 8 == 2 {
            let want = self.collab && !self.sessions.is_empty();
            if !want {
                self.wifi = None;
                self.wifi_tried = false;
            } else if self.wifi.is_none() && !self.wifi_tried {
                self.wifi_tried = true;
                self.wifi = crate::wifi::low_latency();
            }
        }
        // 状态快照（给命令行和界面读）：有变化时 notify 已经立刻更新，这里只是让延迟这类数字跟上
        if n % 8 == 0 {
            let t = Instant::now();
            self.publish();
            self.loop_stats.record("tick.publish", t);
        }
    }

    fn on_cmd(&mut self, c: Cmd) {
        match c {
            Cmd::SetCollab(on) => self.set_collab_everywhere(on),
            Cmd::Probe { peer, ms, watch, reply } => self.probe_start(peer, ms, watch, reply),
            Cmd::ProbeTick => self.probe_tick(),
            Cmd::DropFiles { dev, display, nx, ny, paths, reply } => {
                let dev = self.agent_resolve(&dev).unwrap_or(dev);
                let r = self.drop_files(dev, display, nx, ny, paths);
                let _ = reply.send(r);
            }
            Cmd::CancelXfer(id) => self.cancel_xfer(id, None),
            Cmd::ShotClip { dev, display, save, agent, reply } => self.shot_clip(dev, display, save, agent, reply),
            Cmd::ClipInfo { put, reply } => match &self.clip {
                Some(c) => {
                    if let Some(content) = put {
                        let sum = content.sum();
                        let _ = c.send(ClipReq::Write { content, parts: vec![], sum, guard: None, tag: 0 });
                    }
                    let _ = c.send(ClipReq::Info(reply));
                }
                None => {
                    let _ = reply.send(serde_json::json!({ "ok": false, "error": "noClipboard" }));
                }
            },
            Cmd::Transfers(reply) => {
                let _ = reply.send(self.transfers());
            }
            Cmd::ProbeEnd => self.probe_end(),
            Cmd::Lock(on) => self.set_lock(on.unwrap_or(!self.locked)),
            Cmd::DwellCheck => self.dwell_check(),
            Cmd::SkipTick => self.skip_tick(),
            Cmd::LocalPref(key, value) => self.notify(Notice::LocalPref { key, value }),
            Cmd::TestBtDial(s, peer) => self.spawn_conn(Some(Wire::Bluetooth(s)), None, true, Some(peer), false),
            Cmd::BtRace(on) => {
                self.bt_race = on;
                let peers: Vec<String> = self.sessions.keys().cloned().collect();
                for p in peers {
                    self.sync_mirror(&p);
                }
                self.publish();
            }
            Cmd::GameEdge(on) => {
                crate::input::GAME_EDGE.store(on, std::sync::atomic::Ordering::Relaxed);
                let f = self.cfg.dir.join("game-edge-on");
                let _ = if on { std::fs::write(&f, b"1") } else { std::fs::remove_file(&f) };
                self.notify(Notice::LocalPref { key: "gameEdge".into(), value: serde_json::Value::Bool(on) });
            }
            Cmd::SetPref(k, v) => {
                let rev = now_ms().max(self.prefs.get("rev").and_then(|r| r.as_u64()).unwrap_or(0) + 1);
                if let Some(o) = self.prefs.as_object_mut() {
                    o.insert(k, v);
                    o.insert("rev".into(), rev.into());
                }
                self.save_prefs();
                self.apply_switch();
                let m = Msg::Prefs { rev, json: self.prefs.to_string() };
                self.broadcast(VERSION_COLLAB, m);
                self.publish();
                // 本机界面也按新值走（命令行改的设置，面板和边框要跟上）
                self.notify(Notice::Prefs);
            }
            Cmd::SetLayout(mut v) => {
                self.rev = now_ms().max(self.rev + 1);
                if let Some(o) = v.as_object_mut() {
                    o.insert("rev".into(), self.rev.into());
                }
                self.layout = v;
                self.store.save_layout(&self.layout);
                let json = self.layout.to_string();
                for &cid in self.sessions.values() {
                    if let Some(c) = self.conns.get(&cid) {
                        let _ = c.tx.send(Msg::Layout { rev: self.rev, json: json.clone() });
                    }
                }
                self.refresh_zones();
            }
            Cmd::Pair(id) => {
                self.pair_cancel_inner();
                let Some(f) = self.found.get(&id) else {
                    self.notify(Notice::PairDone { ok: false, peer: id, reason: Some("notFound".into()) });
                    return;
                };
                let addrs = f.addrs.clone();
                let bt_dev = f.bt_dev().map(str::to_string);
                let lan_fresh = f.lan_seen.is_some_and(|t| t.elapsed() < FOUND_TTL);
                let name = f.beacon.name.clone();
                self.pairing = Some(PairState {
                    conn: None,
                    peer: id.clone(),
                    peer_name: name,
                    initiator: true,
                    code: None,
                    their_spake: None,
                    key: None,
                    their_confirm: None,
                    verified: false,
                    started: Instant::now(),
                    spake: None,
                    tried_bt: false,
                });
                match bt_dev {
                    // 只在蓝牙上看得到（不在同一个网络里）：直接走蓝牙
                    Some(dev) if !lan_fresh || addrs.is_empty() => {
                        if let Some(ps) = &mut self.pairing {
                            ps.tried_bt = true;
                        }
                        self.spawn_conn(None, Some(Dial::Bt(dev)), true, Some(id), true);
                    }
                    _ => self.dial_pair(id, addrs),
                }
            }
            Cmd::PairCode(code) => self.pair_enter_code(code),
            Cmd::PairCancel => self.pair_cancel_inner(),
            Cmd::Forget(id) => {
                // 记下来并告诉其他电脑：它们也一起忘掉，也不会再把它介绍回来
                self.forgotten.insert(id.clone(), now_ms());
                self.save_forgotten();
                self.share_peers();
                if self.trusted.remove(&id).is_some() {
                    self.save_peers();
                    if let Some(c) = self.sessions.get(&id).copied() {
                        self.close(c);
                    }
                    self.notify(Notice::Devices);
                }
            }
            Cmd::TakeControl(id) => self.cmd_take_control(id),
            Cmd::RequestPermissions => {
                self.ensure_input(true);
                self.refresh_zones();
                self.notify(Notice::Permission { ok: self.permission });
                self.refresh_perms();
            }
            Cmd::RefreshPerms => self.refresh_perms(),
            Cmd::InputLearn { display, done } => self.notify(Notice::InputLearn { display, done }),
            Cmd::Showing(r) => {
                let me = self.me.id.clone();
                self.on_showing(me, r);
            }
            Cmd::Links(l) => {
                if l != self.my_links {
                    self.my_links = l;
                    let m = self.links_msg();
                    for &cid in self.sessions.values() {
                        if let Some(c) = self.conns.get(&cid).filter(|c| c.version >= crate::proto::VERSION_LINKS) {
                            let _ = c.tx.send(m.clone());
                        }
                    }
                    self.refresh_shared_links();
                }
            }
            Cmd::DisplaysChanged => self.on_displays_changed(),
            Cmd::DisplaysRead(real, by, ms, idle) => self.on_displays_read(real, by, ms, idle),
            Cmd::EnableIdle(only) => {
                let (p, tx) = (self.cfg.platform.clone(), self.ev_tx.clone());
                std::thread::spawn(move || {
                    let before: Vec<String> = p.displays().into_iter().map(|d| d.id).collect();
                    let mut r = p.enable_idle_monitors();
                    // Windows 只能「全部扩展」：顺带启用了的别的屏（比如正在显示别的电脑的 ASUS）再放回去
                    if let (Ok(()), Some(names)) = (&r, &only) {
                        std::thread::sleep(Duration::from_millis(800));
                        r = undo_extra(&*p, &before, names);
                    }
                    let _ = tx.send(Ev::Cmd(Cmd::EnableIdleDone(r)));
                });
            }
            Cmd::IdleWoken(w) => self.idle_woken = w,
            Cmd::EnableIdleDone(r) => {
                if let Err(e) = &r {
                    log::warn!("启用显示器失败：{e}");
                }
                self.notify(Notice::IdleEnabled { ok: r.is_ok() });
                self.refresh_displays_from("event");
            }
            Cmd::ParkDone { failed } => {
                let bad = failed.is_some();
                // 失败了 5 秒、20 秒、60 秒后各再试一次；成功了就清零
                let tries = self.park_retry.map_or(0, |(_, n)| n);
                self.park_retry = match (bad, tries) {
                    (true, n) if n < 3 => Some((Instant::now() + Duration::from_secs([5, 20, 60][n as usize]), n + 1)),
                    (true, n) => Some((Instant::now() + Duration::from_secs(3600 * 24 * 365), n)),
                    (false, _) => None,
                };
                *self.parked.failed.lock().unwrap() = failed;
                self.refresh_displays();
                // 摘 / 接的那一阵里来的变化（比如刚接回来别的电脑就读出又切走了）当时没处理（正忙），现在补上
                self.refresh_zones();
                if bad {
                    self.notify(Notice::ParkFailed);
                }
            }
            Cmd::RequestPerm { dev, kind } => {
                if dev == self.me.id {
                    self.request_local(&kind, None);
                } else if self.sessions.get(&dev).and_then(|c| self.conns.get(c)).is_some_and(|c| c.version >= VERSION_PERMS) {
                    self.send(&dev, Msg::PermRequest { kind });
                }
            }
            Cmd::Release => {
                self.release_local(None);
                self.end_view("released");
                // 急停=全部还原：锁着也一起解开（钩子坏了时的兜底）
                if self.locked {
                    self.set_lock(false);
                }
            }
            Cmd::Watch(dev, display, want) => self.watch(dev, display, want),
            Cmd::Unwatch(dev, display) => {
                if dev == self.me.id {
                    self.streams.remove(&(String::new(), display));
                } else if self.watching.remove(&(dev.clone(), display.clone())).is_some() {
                    self.send(&dev, Msg::Unwatch { display });
                }
            }
            Cmd::FrameAck(dev, display) => {
                if dev == self.me.id {
                    if let Some(s) = self.streams.get(&(String::new(), display)) {
                        s.ack();
                    }
                } else {
                    self.send(&dev, Msg::FrameAck { display });
                }
            }
            Cmd::View(dev, input) => self.view_input(dev, input),
            Cmd::Agent(c, reply) => self.agent_cmd(c, reply),
            Cmd::TestPush(side) => {
                if let Some(z) = self.hub.zones().into_iter().find(|z| z.side == side) {
                    let along = (z.from + z.to) / 2;
                    let (x, y) = match side {
                        crate::geometry::Side::Left | crate::geometry::Side::Right => (z.at, along),
                        _ => (along, z.at),
                    };
                    let (dx, dy) = match side {
                        crate::geometry::Side::Left => (-4.0, 0.0),
                        crate::geometry::Side::Right => (4.0, 0.0),
                        crate::geometry::Side::Top => (0.0, -4.0),
                        crate::geometry::Side::Bottom => (0.0, 4.0),
                    };
                    self.hub.on_motion(x, y, dx, dy);
                }
            }
            Cmd::TestMove(dx, dy) => {
                if self.hub.grabbed() {
                    self.hub.on_motion(0, 0, dx, dy);
                }
            }
            Cmd::Seen(s) => self.on_seen(s),
            Cmd::Shutdown => {}
        }
    }

    fn broadcast(&self, min_version: u16, m: Msg) {
        for &cid in self.sessions.values() {
            if let Some(c) = self.conns.get(&cid).filter(|c| c.version >= min_version) {
                let _ = c.tx.send(m.clone());
            }
        }
    }

    fn save_prefs(&self) {
        write_atomic(&self.cfg.dir.join("prefs.json"), self.prefs.to_string().as_bytes());
    }

    fn save_forgotten(&self) {
        write_atomic(&self.cfg.dir.join("forgotten.json"), &serde_json::to_vec(&self.forgotten).unwrap_or_default());
    }

    fn peers_msg(&self) -> Msg {
        let peers = self
            .trusted
            .values()
            .map(|p| crate::proto::PeerIntro { id: p.id.clone(), name: p.name.clone(), os: p.os.clone(), public: p.public.clone(), addrs: p.addrs.clone(), paired_at: p.paired_at })
            .collect();
        Msg::Peers { peers, forgotten: self.forgotten.iter().map(|(k, v)| (k.clone(), *v)).collect() }
    }

    /// 把本机认识的电脑告诉所有连着的电脑
    fn share_peers(&self) {
        self.broadcast(VERSION_COLLAB, self.peers_msg());
    }

    /// 别的电脑介绍来的电脑：公钥和 id 对得上才收；本机忘掉过的（比介绍的那次配对更晚）不收
    fn on_peers(&mut self, from: &str, peers: Vec<crate::proto::PeerIntro>, forgotten: Vec<(String, u64)>) {
        let mut changed = false;
        for (id, t) in forgotten {
            if id == self.me.id {
                continue;
            }
            if self.forgotten.get(&id).is_none_or(|&mine| t > mine) {
                self.forgotten.insert(id.clone(), t);
                self.save_forgotten();
            }
            if self.trusted.get(&id).is_some_and(|p| p.paired_at < t) {
                self.trusted.remove(&id);
                if let Some(c) = self.sessions.get(&id).copied() {
                    self.close(c);
                }
                changed = true;
            }
        }
        for p in peers {
            if p.id == self.me.id || p.id == from || self.trusted.contains_key(&p.id) {
                continue;
            }
            match self.forgotten.get(&p.id) {
                Some(&t) if t >= p.paired_at => continue,
                Some(_) => {
                    // 忘掉之后又重新配对过
                    self.forgotten.remove(&p.id);
                    self.save_forgotten();
                }
                None => {}
            }
            let Some(key) = crate::store::unhex(&p.public) else { continue };
            if device_id(&key) != p.id {
                continue;
            }
            log::info!("{} 介绍了 {}", self.name_of(from), p.name);
            self.trusted.insert(
                p.id.clone(),
                PeerRecord { id: p.id.clone(), name: p.name, os: p.os, public: p.public, displays: vec![], addrs: p.addrs, paired_at: p.paired_at.max(1), last_seen: 0 },
            );
            self.next_try.insert(p.id, (Instant::now(), Duration::from_millis(250)));
            changed = true;
        }
        if changed {
            self.save_peers();
            self.share_peers();
            self.refresh_zones();
            self.notify(Notice::Devices);
        }
    }

    /// 用户在这台电脑上开 / 关协同：所有连着的电脑一起开关，离线的连上时补上
    fn set_collab_everywhere(&mut self, on: bool) {
        // 低 10 位放本机 id 的一段：两台在同一毫秒里改，也分得出先后，所有电脑结论一致
        let salt = u64::from_str_radix(self.me.id.get(..4).unwrap_or("0"), 16).unwrap_or(0) & 0x3ff;
        self.collab_rev = ((now_ms() << 10) | salt).max(self.collab_rev + 1);
        self.set_collab(on, true);
        let m = Msg::Collab { on, rev: self.collab_rev };
        for &cid in self.sessions.values() {
            if let Some(c) = self.conns.get(&cid).filter(|c| c.version >= VERSION_COLLAB) {
                let _ = c.tx.send(m.clone());
            }
        }
    }

    /// prompt：本机用户亲手开的才弹系统授权框；别的电脑同步过来的只检查，不弹框、不动系统设置
    fn set_collab(&mut self, on: bool, prompt: bool) {
        self.collab = on;
        self.mon.collab.store(on, std::sync::atomic::Ordering::Relaxed);
        if on {
            self.kick_monitor_watch();
        }
        self.save_settings();
        if on {
            self.ensure_input(prompt);
            if self.input_ok {
                self.cfg.platform.set_active(true);
            }
            self.notify(Notice::Permission { ok: self.permission });
        } else {
            self.release_local(None);
            // 只交过来键盘的电脑也断开：就算对方的 KeyboardGone 丢了，它的键也不再打进来
            let from: Vec<String> = self.kb_from.keys().cloned().collect();
            for p in from {
                self.drop_kb_from(&p);
            }
            // 停用钩子：系统不再把每个键鼠事件送进本程序
            if self.input_ok {
                self.cfg.platform.set_active(false);
            }
            self.end_view("collabOff");
            self.streams.retain(|(v, _), _| v.is_empty());
            self.refresh_watched();
            if let Some(p) = self.controlled_by.take() {
                self.injector.release_all();
                self.send(&p, Msg::Reject);
                self.notify(Notice::ControlledBy { dev: None, name: None });
            }
        }
        self.refresh_zones();
    }

    fn save_peers(&self) {
        let v: Vec<PeerRecord> = self.trusted.values().cloned().collect();
        self.store.save_peers(&v);
    }

    // —— 连接建立 ——
    fn on_up(&mut self, up: Up) {
        let peer = device_id(&up.public);
        let Msg::Hello { id, name, os, displays, version, .. } = up.hello else { return };
        if version != VERSION {
            log::warn!("{name} 的版本不同（{version}），先连上试试");
        }
        if up.dialed {
            if up.via.is_bluetooth() {
                self.bt_dialing.remove(&peer);
            } else {
                self.dialing.remove(&peer);
            }
        }
        let Some(task) = self.tasks.remove(&up.conn) else { return };
        if id != peer {
            task.abort();
            return;
        }
        let conn = Conn {
            peer: peer.clone(),
            tx: up.tx,
            task,
            dialed: up.dialed,
            pair: up.pair,
            last_rx: Instant::now(),
            rtt: None,
            via: up.via,
            hh: up.hh,
            public: up.public.clone(),
            name: name.clone(),
            os: os.clone(),
            displays: displays.clone(),
            version,
            cipher: up.cipher,
            udp: up.udp,
            udp_token: None,
            rx_ord: 0,
            mv: (0, 0.0, 0.0),
            mirror: up.mirror,
            mirror_to: None,
        };
        if up.pair {
            self.conns.insert(up.conn, conn);
            self.pair_up(up.conn, peer, name, displays);
            return;
        }
        let Some(rec) = self.trusted.get(&peer) else {
            log::info!("拒绝未配对的 {name}");
            return; // conn 被丢掉，发送端关闭，连接断开
        };
        if rec.public != hex(&up.public) {
            return;
        }
        // 两边同时互拨时只留一条：留「id 小的一方拨出」的那条，两边算出来一样
        let preferred = |dialed: bool| dialed == (self.me.id < peer);
        let bt = up.via.is_bluetooth();
        let same_kind = |e: &Self, c: u64| e.conns.get(&c).is_some_and(|c| c.via.is_bluetooth() == bt);
        // 已经有另一条路的主连接：局域网当主、蓝牙当热备用
        if let Some(&old) = self.sessions.get(&peer).filter(|&&o| self.conns.contains_key(&o) && !same_kind(self, o)) {
            if bt {
                // 新来的蓝牙当备用（已有的同类备用按同样的规则留一条）
                if let Some(&sb) = self.standby.get(&peer) {
                    if self.conns.get(&sb).is_some_and(|c| preferred(c.dialed)) && !preferred(up.dialed) {
                        return;
                    }
                    self.conns.remove(&sb);
                }
                log::info!("{} 的蓝牙备用连上了", name);
                self.conns.insert(up.conn, conn);
                self.standby.insert(peer.clone(), up.conn);
                self.alt_try.remove(&peer);
                self.notify(Notice::Devices);
                return;
            }
            // 新来的局域网当主，原来走蓝牙的降为备用
            if let Some(sb) = self.standby.insert(peer.clone(), old) {
                self.conns.remove(&sb);
            }
            self.sessions.remove(&peer);
            log::info!("{} 换回局域网，蓝牙留作备用", name);
        }
        if let Some(&old) = self.sessions.get(&peer) {
            let old_pref = self.conns.get(&old).map(|c| preferred(c.dialed)).unwrap_or(false);
            if old_pref && !preferred(up.dialed) {
                return;
            }
            self.conns.remove(&old);
        }
        let rec = self.trusted.get_mut(&peer).expect("上面查过");
        rec.name = name;
        rec.os = os;
        rec.displays = displays;
        if let (true, Via::Lan(addr)) = (up.dialed, up.via) {
            let a = addr.to_string();
            rec.addrs.retain(|x| *x != a);
            rec.addrs.insert(0, a);
            rec.addrs.truncate(3);
        }
        self.save_peers();
        if !self.layout.is_null() {
            let _ = conn.tx.send(Msg::Layout { rev: self.rev, json: self.layout.to_string() });
        }
        // 断线前在看它的屏：重新请求
        for ((d, display), want) in &self.watching {
            if *d == peer && conn.version >= VERSION_WATCH {
                let _ = conn.tx.send(Msg::Watch { display: display.clone(), want: want.clone() });
            }
        }
        if conn.version >= VERSION_PERMS {
            let _ = conn.tx.send(Msg::Perms(self.my_perms.clone()));
        }
        if conn.version >= VERSION_COLLAB {
            if self.collab_rev > 0 {
                let _ = conn.tx.send(Msg::Collab { on: self.collab, rev: self.collab_rev });
            }
            if let Some(rev) = self.prefs.get("rev").and_then(|r| r.as_u64()) {
                let _ = conn.tx.send(Msg::Prefs { rev, json: self.prefs.to_string() });
            }
            let _ = conn.tx.send(self.peers_msg());
        }
        // 刚连上（或刚装好新版重启）的电脑：这台正有人在用就马上说一声，不等下一个 20 秒
        self.skip_hello(&conn);
        if conn.version >= crate::proto::VERSION_POWER && self.power_using() {
            let _ = conn.tx.send(Msg::Power(crate::proto::PowerMsg::Active));
        }
        if conn.version >= VERSION_SHOWING {
            if let Some(m) = self.showing_msg() {
                let _ = conn.tx.send(m);
            }
        }
        if conn.version >= crate::proto::VERSION_LINKS && !self.my_links.is_empty() {
            let _ = conn.tx.send(self.links_msg());
        }
        let mut conn = conn;
        if let (Some((_, port)), false, true) = (&self.udp, bt, conn.version >= VERSION_UDP) {
            let mut b = [0u8; 8];
            if getrandom::getrandom(&mut b).is_ok() {
                let token = u64::from_le_bytes(b);
                self.udp_tokens.lock().unwrap().insert(token, (up.conn, conn.cipher.clone()));
                conn.udp_token = Some((self.udp_tokens.clone(), token));
                let _ = conn.tx.send(Msg::UdpHello { token, port: self.cfg.udp_announce.unwrap_or(*port) });
            }
        }
        self.conns.insert(up.conn, conn);
        self.sessions.insert(peer.clone(), up.conn);
        self.next_try.remove(&peer);
        self.alt_try.remove(&peer);
        log::info!("已连上 {}（{}）", self.name_of(&peer), if bt { "蓝牙" } else { "局域网" });
        // 早就配对过但排列里没有的电脑（比如当时排列被旧数据挡住）：补放进去。
        // 刚配对的由发起方负责放，这里不插手，免得两边同时放、位置来回跳
        if self.trusted.get(&peer).is_some_and(|p| now_ms().saturating_sub(p.paired_at) > 30_000) {
            self.place_new(&peer);
        }
        self.refresh_zones();
        self.notify(Notice::Devices);
    }

    fn on_down(&mut self, conn: u64) {
        let pairing_conn = self.pairing.as_ref().and_then(|p| p.conn) == Some(conn);
        if pairing_conn && !self.pairing.as_ref().is_some_and(|p| p.verified) {
            self.pair_fail(Some("disconnected".into()));
        }
        self.close(conn);
    }

    // —— 消息 ——
    fn on_msg(&mut self, conn: u64, msg: Msg) {
        let Some(c) = self.conns.get_mut(&conn) else { return };
        c.last_rx = Instant::now();
        let peer = c.peer.clone();
        // 次序只数会和鼠标位移抢先后的消息。版本 12 起心跳（Ping/Pong）不算：Wi-Fi 卡住时心跳到不了，
        // 不该把 UDP / 蓝牙先到的位移一直扣着
        let beat = c.version >= VERSION_RACE && matches!(msg, Msg::Ping { .. } | Msg::Pong { .. });
        if !matches!(msg, Msg::Mv { .. } | Msg::MvAlt { .. }) && !beat {
            c.rx_ord = c.rx_ord.wrapping_add(1);
        }
        if c.pair {
            return self.pair_msg(conn, msg);
        }
        // 热备用连接上也回 Pong：probe 要分别测每条路
        match msg {
            Msg::UdpHello { token, port } => {
                if let (Via::Lan(a), Some((sock, _))) = (c.via, &self.udp) {
                    let ip = match a.ip() {
                        std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped().map(std::net::IpAddr::V4),
                        v4 => Some(v4),
                    };
                    if let Some(ip) = ip.filter(|_| port != 0) {
                        let out = UdpOut { sock: sock.clone(), to: SocketAddr::new(ip, port), token, cipher: c.cipher.clone(), nonce: Default::default() };
                        *c.udp.lock().unwrap() = Some(Arc::new(out));
                    }
                }
                return;
            }
            Msg::Ping { t } => {
                let _ = c.tx.send(Msg::Pong { t });
                return;
            }
            Msg::MvAlt { s, b, x, y } => {
                // 只认热备用连接上来的副本；它已经升成主连接时（局域网断了），副本里的序号属于旧连接，不能用
                if self.standby.get(&peer) != Some(&conn) {
                    return;
                }
                let Some(&main) = self.sessions.get(&peer) else { return };
                let Some(m) = self.conns.get(&main) else { return };
                if s <= m.mv.0 {
                    self.loop_stats.bt_late += 1;
                    return;
                }
                if b > m.rx_ord {
                    self.loop_stats.bt_held += 1;
                    return;
                }
                self.on_mv(main, s, x, y, MvPath::Bt);
                return;
            }
            Msg::Pong { t } => {
                let now = self.epoch.elapsed().as_micros() as u64;
                let ms = now.saturating_sub(t & !PROBE_BIT) as f32 / 1000.0;
                if t & PROBE_BIT == 0 {
                    c.rtt = Some(ms);
                } else if let Some(p) = self.probe.as_mut() {
                    if let Some(e) = p.paths.get_mut(&conn) {
                        e.2.push(ms);
                    }
                    p.note_slow(t, if c.via.is_bluetooth() { "bluetooth" } else { "lan" }, ms);
                    if c.via.is_bluetooth() {
                        p.bt.insert(t, ms);
                    }
                    if self.sessions.get(&p.peer) == Some(&conn) {
                        let b = p.best.entry(t).or_insert(ms);
                        *b = b.min(ms);
                    }
                }
                return;
            }
            _ => {}
        }
        // 对方已经把这条热备用当成主连接在用了（它那边的主连接先断了），而本机的主连接也 1 秒多没收到东西：
        // 本机也马上换过来，不等自己这边 3.5 秒超时，免得这段时间对方发来的键鼠都被丢掉。
        // 主连接还在收东西时不换（两条路刚重新连上那几毫秒，两边看法会短暂不一致，换了会来回跳）
        let main_quiet = self.sessions.get(&peer).and_then(|m| self.conns.get(m)).is_none_or(|m| m.last_rx.elapsed() > Duration::from_secs(1));
        if main_quiet && self.standby.get(&peer) == Some(&conn) && self.conns.get(&conn).is_some_and(|c| c.version >= VERSION_RACE) {
            if let Some(old) = self.sessions.insert(peer.clone(), conn) {
                self.standby.insert(peer.clone(), old);
            }
            let bt = self.conns.get(&conn).is_some_and(|c| c.via.is_bluetooth());
            log::info!("{} 那边已换路，跟着换到{}", self.name_of(&peer), if bt { "蓝牙" } else { "局域网" });
            if bt {
                self.went_bluetooth(&peer);
            }
            self.notify(Notice::Devices);
        }
        if self.sessions.get(&peer) != Some(&conn) {
            // 换路的那一瞬间，对方还在把这条当主连接发鼠标位移：按这条连接自己的序号用上（只有这一份，不会重复），
            // 不然这几下移动就丢了，光标会差几个像素
            if let (Msg::Mv { s, x, y, .. }, true) = (&msg, self.standby.get(&peer) == Some(&conn)) {
                self.on_mv(conn, *s, *x, *y, MvPath::Tcp);
            }
            return;
        }
        match msg {
            Msg::Ping { .. } | Msg::Pong { .. } | Msg::UdpHello { .. } | Msg::MvAlt { .. } => {}
            Msg::Prefs { rev, json } => {
                let mine = self.prefs.get("rev").and_then(|r| r.as_u64()).unwrap_or(0);
                if rev > mine {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&json) {
                        if v.is_object() {
                            self.prefs = v;
                            self.save_prefs();
                            self.apply_switch();
                            self.publish();
                            self.notify(Notice::Prefs);
                        }
                    }
                }
            }
            Msg::Peers { peers, forgotten } => self.on_peers(&peer, peers, forgotten),
            Msg::Links(l) => {
                let m: HashMap<String, crate::monitor::Link> = l.into_iter().filter_map(|(id, n)| Some((id, crate::monitor::link_from_name(&n)?))).collect();
                self.peer_links.insert(peer.clone(), m);
                self.refresh_shared_links();
                self.refresh_zones();
            }
            Msg::Showing { here, away } => self.on_showing(peer.clone(), crate::monitor::Report { here: here.into_iter().collect(), away: away.into_iter().collect() }),
            Msg::Collab { on, rev } => {
                if rev > self.collab_rev {
                    self.collab_rev = rev;
                    if on != self.collab {
                        self.set_collab(on, false);
                        self.notify(Notice::Collab { on });
                    } else {
                        self.save_settings();
                    }
                }
            }
            Msg::Layout { rev, json } => {
                if rev > self.rev {
                    if let Ok(v) = serde_json::from_str(&json) {
                        let old = std::mem::replace(&mut self.layout, v);
                        self.rev = rev;
                        self.store.save_layout(&self.layout);
                        self.keep_missing(&old);
                        self.refresh_zones();
                        self.notify(Notice::Layout);
                    }
                }
            }
            Msg::Displays(d) => {
                if let Some(p) = self.trusted.get_mut(&peer) {
                    p.displays = d;
                    self.save_peers();
                    self.refresh_zones();
                    self.notify(Notice::Devices);
                }
            }
            Msg::Perms(v) => {
                if self.peer_perms.get(&peer) != Some(&v) {
                    self.peer_perms.insert(peer.clone(), v);
                    self.notify(Notice::Perms { dev: peer });
                }
            }
            Msg::PermRequest { kind } => self.request_local(&kind, Some(peer)),
            Msg::Clip(m) => self.on_clip_msg(peer, m),
            Msg::Clipboard { text } => {
                // 协同关着时不让别的电脑改本机剪贴板
                if !self.collab {
                    return;
                }
                self.clip_known.insert(peer, text_hash(&text));
                if let Some(c) = &self.clip {
                    let _ = c.send(ClipReq::Set(text));
                }
            }
            // —— 被控方 ——
            Msg::Enter { display: _, x, y } => self.accept_control(&peer, x, y),
            Msg::Motion { dx, dy } => self.motion_in(&peer, dx, dy),
            Msg::Mv { s, x, y, .. } => self.on_mv(conn, s, x, y, MvPath::Tcp),
            Msg::Button { b, down } => {
                if down {
                    self.cmd_tap = None; // ⌘+点击不是单按 ⌘
                    if b == 0 {
                        self.drag_none = false;
                    }
                }
                if self.controlled_by.as_deref() == Some(&peer) && !(b == 0 && !down && self.drag_button_up()) {
                    self.injector.button(b, down);
                    // 别的电脑的鼠标过来在本机点了一下（越边过来的，或总览里点的）：也算本机被点。AI 的点击不算
                    if down && self.agent.here.as_deref() != Some(peer.as_str()) {
                        self.clicked_here();
                    }
                }
            }
            Msg::Wheel { dx, dy } => {
                if self.controlled_by.as_deref() == Some(&peer) {
                    self.injector.wheel(dx, dy);
                }
            }
            Msg::Key { hid, down } => {
                let mine = self.controlled_by.as_deref() == Some(&peer);
                if mine || self.kb_from.contains_key(&peer) {
                    let other_os = self.trusted.get(&peer).map(|p| p.os.clone()).unwrap_or_default();
                    self.peer_key(&peer, &other_os, hid, down);
                }
            }
            Msg::PointerHere => self.on_pointer_here(&peer),
            Msg::KeyboardHere => self.on_keyboard_from(&peer, true),
            Msg::KeyboardGone => self.on_keyboard_from(&peer, false),
            Msg::Switch(m) => self.on_switch_msg(&peer, m),
            // —— 拖放传文件 ——
            Msg::DragIn { offer } => {
                let ok = self.controlled_by.as_deref() == Some(&peer);
                self.dtrace(format!("got DragIn {} from {peer}{}", offer.id, if ok { "" } else { " (ignored: not controlled by it)" }));
                if ok {
                    self.begin_incoming(offer, false);
                }
            }
            Msg::DragOut { offer } => self.on_drag_out(&peer, offer),
            Msg::DropAt { offer, display: _, x, y } => self.begin_overview(offer, peer.clone(), x, y),
            Msg::XferState { id, done, total, state, reason } => self.on_xfer_state(&peer, id, done, total, state, reason),
            Msg::XferCancel { id } => self.cancel_xfer(id, Some(&peer)),
            Msg::FileGet { .. } | Msg::FileHead { .. } | Msg::FileData(_) | Msg::FileErr { .. } => {}
            Msg::Release => {
                if self.controlled_by.as_deref() == Some(&peer) {
                    self.drag_abort_on_release();
                    self.injector.release_all();
                    self.controlled_by = None;
                    log::info!("{peer} 不再控制本机");
                    self.notify(Notice::ControlledBy { dev: None, name: None });
                }
            }
            // —— 控制方 ——
            Msg::Leave { dev, display, x, y } => {
                let Focus::Remote { peer: cur, exit } = &self.focus else { return };
                if *cur != peer || self.locked {
                    return; // 锁着：老版本的对方不认 Lock，光标照样推出来，这里不接
                }
                let exit = *exit;
                if dev == self.me.id {
                    self.release_local(Some((x, y)));
                } else if self.sessions.contains_key(&dev) {
                    self.send(&peer, Msg::Release);
                    self.enter_remote(dev, display, x, y, exit);
                }
            }
            Msg::Reject => {
                self.agent_rejected(&peer);
                if self.view_ctl.as_deref() == Some(&peer) {
                    self.view_ctl = None;
                    self.hub.set_esc_watch(false);
                    self.notify(Notice::ViewEnded { dev: peer.clone(), reason: "collabOff".into() });
                }
                if let Focus::Remote { peer: cur, exit } = &self.focus {
                    if *cur == peer {
                        let exit = *exit;
                        self.focus = Focus::Local;
                        self.hub.bumped();
                        self.hub.release(Some(exit));
                        self.notify(Notice::Focus { dev: None, name: None });
                    }
                }
            }
            // —— 看屏：被看方 ——
            Msg::Watch { display, want } => self.serve_watch(peer, display, want),
            Msg::Unwatch { display } => {
                self.streams.remove(&(peer, display));
                self.refresh_watched();
            }
            Msg::FrameAck { display } => {
                if let Some(s) = self.streams.get(&(peer, display)) {
                    s.ack();
                }
            }
            Msg::Point { x, y } => {
                if self.controlled_by.as_deref() == Some(&peer) {
                    self.injector.point(x, y);
                }
            }
            // —— 看屏：观看方 ——
            Msg::Frame { display, seq, w, h, region, cursor, jpeg } => {
                if !self.watching.contains_key(&(peer.clone(), display.clone())) {
                    return; // 已经不看了，迟到的帧
                }
                if let Some(p) = self.probe.as_mut().filter(|p| p.peer == peer && p.watch.as_ref() == Some(&display)) {
                    p.frames += 1;
                    p.frame_bytes += jpeg.len() as u64;
                    self.send(&peer, Msg::FrameAck { display });
                    return;
                }
                let frame = Frame { seq, w, h, region, cursor, jpeg };
                if self.agent_frame(&peer, &display, &frame) {
                    return;
                }
                let sink = self.shared.lock().unwrap().sink.clone();
                match sink {
                    Some(f) => f(FrameOut { dev: &peer, display: &display, frame: &frame }),
                    None => {
                        self.send(&peer, Msg::FrameAck { display });
                    }
                }
            }
            Msg::WatchDenied { display, reason } => {
                if self.agent_watch_denied(&peer, &display, &reason) {
                    return;
                }
                self.watching.remove(&(peer.clone(), display.clone()));
                self.notify(Notice::WatchError { dev: peer, display, reason });
            }
            m @ (Msg::Agent { .. } | Msg::AgentStop | Msg::EnterHere | Msg::Paste { .. } | Msg::ClipboardGet | Msg::ClipboardText { .. } | Msg::AsciiInput { .. }) => self.agent_msg(peer, m),
            Msg::Power(m) => self.power_msg(peer, m),
            Msg::Presence(p) => self.presence_msg(peer, p),
            Msg::Hello { .. } | Msg::PairShowing | Msg::PairSpake(_) | Msg::PairConfirm(_) | Msg::PairResult { .. } => {}
        }
    }

    // —— 看屏 ——
    fn watch(&mut self, dev: String, display: String, want: Want) {
        if dev == self.me.id {
            let key = (String::new(), display.clone());
            if let Some(s) = self.streams.get(&key).filter(|s| s.alive()) {
                s.update(want);
                return;
            }
            if !self.cfg.screen.permitted(false) {
                self.notify(Notice::WatchError { dev, display, reason: "permission".into() });
                return;
            }
            let sink = self.shared.clone();
            let me = self.me.id.clone();
            let d2 = display.clone();
            let send = Box::new(move |f: Frame| {
                let s = sink.lock().unwrap().sink.clone();
                if let Some(s) = s {
                    s(FrameOut { dev: &me, display: &d2, frame: &f });
                }
                true
            });
            let s = self.start_stream(display.clone(), want, send);
            s.set_label(&format!("本机 → 本机屏 {display}"));
            self.streams.insert(key, s);
            return;
        }
        let Some((ver, via)) = self.sessions.get(&dev).and_then(|c| self.conns.get(c)).map(|c| (c.version, c.via)) else {
            self.notify(Notice::WatchError { dev, display, reason: "offline".into() });
            return;
        };
        if via.is_bluetooth() {
            // 蓝牙传不动画面：记下来，换回局域网时自动接着看
            self.watching.insert((dev.clone(), display.clone()), want);
            self.notify(Notice::WatchError { dev, display, reason: "bluetooth".into() });
            return;
        }
        if ver < VERSION_WATCH {
            // 对方还是不支持看屏的旧版：不发（旧版收到不认识的消息会断线），请用户更新那台
            self.notify(Notice::WatchError { dev, display, reason: "oldVersion".into() });
            return;
        }
        let key = (dev.clone(), display.clone());
        if self.watching.get(&key) == Some(&want) {
            return;
        }
        self.watching.insert(key, want.clone());
        self.send(&dev, Msg::Watch { display, want });
    }

    fn start_stream(&self, display: String, want: Want, send: Box<dyn Fn(Frame) -> bool + Send>) -> Stream {
        let hub = self.hub.clone();
        let p = self.cfg.platform.clone();
        Stream::start(
            self.cfg.screen.clone(),
            want,
            Box::new(move || hub.displays().into_iter().find(|d| d.id == display)),
            Box::new(move || p.cursor()),
            send,
        )
    }

    /// 别的电脑要看本机的屏
    fn serve_watch(&mut self, peer: String, display: String, want: Want) {
        let deny = |e: &Self, reason: &str| {
            e.send(&peer, Msg::WatchDenied { display: display.clone(), reason: reason.into() });
        };
        if !self.collab {
            return deny(self, "collabOff");
        }
        if self.via(&peer).is_some_and(|v| v.is_bluetooth()) {
            return deny(self, "bluetooth");
        }
        if !self.me.displays.iter().any(|d| d.id == display) {
            return deny(self, "noDisplay");
        }
        if !self.cfg.screen.permitted(false) {
            // 有人要看 = 用户在那边打开了这个功能：在本机弹一次系统授权框，并告诉本机界面
            if !self.screen_asked {
                self.screen_asked = true;
                let ok = self.cfg.screen.permitted(true);
                let by = self.name_of(&peer);
                self.notify(Notice::ScreenPermissionNeeded { by });
                if !ok {
                    return deny(self, "permission");
                }
            } else {
                return deny(self, "permission");
            }
        }
        let key = (peer.clone(), display.clone());
        if let Some(s) = self.streams.get(&key).filter(|s| s.alive()) {
            s.update(want);
            return;
        }
        let Some(tx) = self.sessions.get(&peer).and_then(|c| self.conns.get(c)).map(|c| c.tx.clone()) else { return };
        let d2 = display.clone();
        let send = Box::new(move |f: Frame| {
            tx.send(Msg::Frame { display: d2.clone(), seq: f.seq, w: f.w, h: f.h, region: f.region, cursor: f.cursor, jpeg: f.jpeg }).is_ok()
        });
        let s = self.start_stream(display.clone(), want, send);
        s.set_label(&format!("{} → 本机屏 {display}", self.name_of(&peer)));
        self.streams.insert(key, s);
        self.refresh_watched();
    }

    fn refresh_watched(&mut self) {
        let mut names: Vec<String> = self.streams.keys().filter(|(v, _)| !v.is_empty()).map(|(v, _)| self.name_of(v)).collect();
        names.sort();
        names.dedup();
        if names != self.watched_names {
            self.watched_names = names.clone();
            self.notify(Notice::Watched { names });
        }
    }

    /// 总览画面上直接操作
    fn view_input(&mut self, dev: String, input: ViewInput) {
        if dev == self.me.id {
            return; // 在画面上操作自己没有意义（会无限套娃），界面也不允许
        }
        match input {
            ViewInput::Point { display, nx, ny } => {
                let Some(d) = self.trusted.get(&dev).and_then(|p| p.displays.iter().find(|d| d.id == display).cloned()) else { return };
                let x = d.x + (nx.clamp(0.0, 0.9999) * d.width as f32) as i32;
                let y = d.y + (ny.clamp(0.0, 0.9999) * d.height as f32) as i32;
                if self.view_ctl.as_deref() == Some(&dev) {
                    self.send(&dev, Msg::Point { x, y });
                    return;
                }
                // 接管：先收回别处的键鼠
                if let Some(old) = self.view_ctl.take() {
                    self.hub.set_esc_watch(false);
                    self.send(&old, Msg::Release);
                }
                self.release_local(None);
                if self.send(&dev, Msg::Enter { display, x, y }) {
                    self.view_ctl = Some(dev);
                    self.hub.set_esc_watch(true);
                } else {
                    self.notify(Notice::ViewEnded { dev, reason: "offline".into() });
                }
            }
            ViewInput::Arm { on } => {
                if on {
                    self.view_armed = Some(dev);
                    self.hub.set_esc_watch(true);
                } else if self.view_armed.as_deref() == Some(&dev) {
                    self.view_armed = None;
                    if self.view_ctl.is_none() {
                        self.hub.set_esc_watch(false);
                    }
                }
            }
            ViewInput::End => {
                if self.view_ctl.as_deref() == Some(&dev) {
                    // 窗口失焦等：收回键鼠，但大图还在「操作」，急停照样要认
                    let armed = self.view_armed.clone();
                    self.end_view("ended");
                    if armed.is_some() {
                        self.view_armed = armed;
                        self.hub.set_esc_watch(true);
                    }
                }
            }
            other => {
                if self.view_ctl.as_deref() != Some(&dev) {
                    return;
                }
                let m = match other {
                    ViewInput::Button { b, down } => Msg::Button { b, down },
                    ViewInput::Wheel { dx, dy } => Msg::Wheel { dx, dy },
                    ViewInput::Key { hid, down } => Msg::Key { hid, down },
                    _ => unreachable!(),
                };
                self.send(&dev, m);
            }
        }
    }

    fn end_view(&mut self, reason: &str) {
        // AI 助手还在操作（本机或别的电脑）时急停照样要认
        self.hub.set_esc_watch(self.agent.ctl.is_some() || self.agent.here.is_some());
        let armed = self.view_armed.take();
        if let Some(dev) = self.view_ctl.take() {
            self.send(&dev, Msg::Release);
            self.notify(Notice::ViewEnded { dev, reason: reason.into() });
        } else if let Some(dev) = armed {
            // 还没开始操作：界面也要切回「查看」
            self.notify(Notice::ViewEnded { dev, reason: reason.into() });
        }
    }

    fn enter_remote(&mut self, peer: String, display: String, x: i32, y: i32, exit: (i32, i32)) {
        // 整套键鼠过去了：只交键盘的那种先收回来（同一台也要先 Release，再 Enter 重新接管并挪光标）
        self.kb_back();
        if !self.send(&peer, Msg::Enter { display, x, y }) {
            // 交接到第三台失败：之前若在别的电脑上，界面和屏顶提示也要跟着回来
            let was_remote = matches!(self.focus, Focus::Remote { .. });
            self.focus = Focus::Local;
            self.hub.release(Some(exit));
            if was_remote {
                self.notify(Notice::Focus { dev: None, name: None });
            }
            return;
        }
        log::info!("键鼠交给 {peer}（从 {exit:?} 出去，左键{}）", if self.hub.is_down(0) { "按着" } else { "没按" });
        self.focus = Focus::Remote { peer: peer.clone(), exit };
        self.remote_at = Some(Instant::now());
        if self.locked && self.peer_has(&peer, VERSION_SWITCH) {
            self.send(&peer, Msg::Switch(SwitchMsg::Lock(true)));
        }
        if let Some(c) = &self.clip {
            let _ = c.send(ClipReq::Read { peer: peer.clone() });
        }
        let name = self.name_of(&peer);
        self.notify(Notice::Focus { dev: Some(peer), name: Some(name) });
    }

    // —— 本机采集到的键鼠 ——
    fn on_input(&mut self, c: Captured) {
        self.power_input();
        match c {
            Captured::Cross { display, side, x, y } => {
                if !self.collab {
                    self.hub.release(None);
                    return;
                }
                match self.world().cross(&self.me.id, &display, side, x, y, &|d| self.available(d)) {
                    Some(l) => {
                        self.enter_remote(l.dev, l.display, l.x, l.y, (x, y));
                        self.drag_crossed_local();
                    }
                    None => self.hub.release(None),
                }
            }
            Captured::LocalClick => self.on_local_click(),
            Captured::DropRelease => self.local_drop_release(),
            Captured::SwitchTo(n) => self.switch_to(n),
            Captured::ToggleLock => self.set_lock(!self.locked),
            Captured::FindCursor => self.find_cursor("find"),
            Captured::Key { hid, down } if matches!(self.focus, Focus::Local) && self.kb_to.is_some() => {
                let p = self.kb_to.clone().unwrap();
                if !self.send(&p, Msg::Key { hid, down }) {
                    self.kb_back();
                }
            }
            Captured::Escape => {
                self.release_local(None);
                self.end_view("released");
                if self.locked {
                    self.set_lock(false);
                }
                self.agent_escape();
            }
            other => {
                let Focus::Remote { peer, .. } = &self.focus else {
                    // 钩子以为交出去了，其实没有：收回
                    self.hub.release(None);
                    return;
                };
                let m = match other {
                    Captured::Motion { dx, dy } => Msg::Motion { dx, dy },
                    Captured::Button { b, down } => Msg::Button { b, down },
                    Captured::Wheel { dx, dy } => Msg::Wheel { dx, dy },
                    Captured::Key { hid, down } => Msg::Key { hid, down },
                    _ => unreachable!(),
                };
                let p = peer.clone();
                if matches!(m, Msg::Motion { .. }) {
                    self.sync_mirror(&p);
                }
                if !self.send(&p, m) {
                    self.release_local(None);
                }
            }
        }
    }

    // —— 配对 ——
    // 发起方（要输入码的这台）拨过去，在 Hello 里带 pair=true。
    // 对方生成 6 位码显示在它自己的屏幕上，并先发出自己的 SPAKE2 消息（不泄露码）。
    // 用户在发起方输入码 → 双方用码 + 握手哈希跑 SPAKE2 → 互发确认值 → 都对上才互相记住公钥。
    // 握手哈希绑定了这条加密连接，中间人替换了任一方的钥匙，两边的确认值就对不上。
    // 码只能试一次，错了要重新发起。

    fn dial_pair(&mut self, peer: String, addrs: Vec<SocketAddr>) {
        self.spawn_conn(None, Some(Dial::Tcp(addrs)), true, Some(peer), true);
    }

    fn pair_up(&mut self, conn: u64, peer: String, name: String, _displays: Vec<Display>) {
        let dialed = self.conns.get(&conn).map(|c| c.dialed).unwrap_or(false);
        if dialed {
            // 本机发起的
            match &mut self.pairing {
                Some(ps) if ps.initiator && ps.peer == peer && ps.conn.is_none() => ps.conn = Some(conn),
                _ => {
                    self.conns.remove(&conn);
                }
            }
            return;
        }
        // 对方发起：同一时间只接一个
        if self.pairing.is_some() {
            self.conns.remove(&conn);
            return;
        }
        // 10 分钟里别的电脑输错 5 次码：先停一停，不再弹码（每次猜中的机会只有百万分之一，但不能让人无限次地试）
        self.pair_fails.retain(|t| t.elapsed() < PAIR_LOCKOUT);
        if self.pair_fails.len() >= PAIR_MAX_FAILS {
            log::warn!("配对码错得太多，暂停接受 {name} 的配对");
            self.conns.remove(&conn);
            return;
        }
        let code = preset_code(&self.cfg.dir).unwrap_or_else(new_code);
        let hh = self.conns[&conn].hh.clone();
        let (spake, msg) = spake2::Spake2::<spake2::Ed25519Group>::start_symmetric(&spake2::Password::new(code.as_bytes()), &spake2::Identity::new(&hh));
        let c = &self.conns[&conn];
        let _ = c.tx.send(Msg::PairShowing);
        let _ = c.tx.send(Msg::PairSpake(msg));
        self.pairing = Some(PairState {
            conn: Some(conn),
            peer: peer.clone(),
            peer_name: name.clone(),
            initiator: false,
            code: Some(code.clone()),
            their_spake: None,
            key: None,
            their_confirm: None,
            verified: false,
            started: Instant::now(),
            spake: Some(spake),
            tried_bt: false,
        });
        self.notify(Notice::PairCode { code, peer: name });
    }

    fn pair_msg(&mut self, conn: u64, msg: Msg) {
        let Some(ps) = self.pairing.as_mut() else { return };
        if ps.conn != Some(conn) {
            return;
        }
        match msg {
            Msg::PairShowing => {
                let peer = ps.peer_name.clone();
                self.notify(Notice::PairWaiting { peer });
            }
            Msg::PairSpake(m) => {
                if ps.initiator {
                    ps.their_spake = Some(m);
                    if ps.code.is_some() {
                        self.pair_progress();
                    }
                } else {
                    // 对方输完码了：用我们的状态算出密钥
                    let Some(spake) = ps.spake.take() else { return };
                    match spake.finish(&m) {
                        Ok(k) => ps.key = Some(k),
                        Err(_) => return self.pair_fail(Some("wrongCode".into())),
                    }
                    self.pair_progress();
                }
            }
            Msg::PairConfirm(v) => {
                ps.their_confirm = Some(v);
                self.pair_progress();
            }
            Msg::PairResult { ok } => {
                if !ok {
                    self.pair_fail(Some("wrongCode".into()));
                } else if ps.verified {
                    self.pair_finish();
                }
            }
            _ => {}
        }
    }

    fn pair_enter_code(&mut self, code: String) {
        let Some(ps) = self.pairing.as_mut() else { return };
        if !ps.initiator || ps.code.is_some() || code.len() != 6 {
            return;
        }
        ps.code = Some(code);
        if ps.their_spake.is_some() {
            self.pair_progress();
        }
    }

    /// 能往下走就往下走：算密钥、发确认、核对确认
    fn pair_progress(&mut self) {
        let Some(ps) = self.pairing.as_mut() else { return };
        let Some(conn) = ps.conn else { return };
        let Some(c) = self.conns.get(&conn) else { return };
        let hh = c.hh.clone();
        let tx = c.tx.clone();
        if ps.initiator && ps.key.is_none() {
            let (Some(code), Some(theirs)) = (ps.code.clone(), ps.their_spake.clone()) else { return };
            let (spake, mine) = spake2::Spake2::<spake2::Ed25519Group>::start_symmetric(&spake2::Password::new(code.as_bytes()), &spake2::Identity::new(&hh));
            let _ = tx.send(Msg::PairSpake(mine));
            match spake.finish(&theirs) {
                Ok(k) => ps.key = Some(k),
                Err(_) => return self.pair_fail(Some("wrongCode".into())),
            }
            let _ = tx.send(Msg::PairConfirm(confirm(ps.key.as_ref().unwrap(), &hh, "I")));
        }
        let (Some(key), Some(theirs)) = (ps.key.clone(), ps.their_confirm.clone()) else { return };
        if ps.verified {
            return;
        }
        let expect = confirm(&key, &hh, if ps.initiator { "R" } else { "I" });
        if expect != theirs {
            let _ = tx.send(Msg::PairResult { ok: false });
            return self.pair_fail(Some("wrongCode".into()));
        }
        ps.verified = true;
        if !ps.initiator {
            let _ = tx.send(Msg::PairConfirm(confirm(&key, &hh, "R")));
        }
        let _ = tx.send(Msg::PairResult { ok: true });
        self.pair_finish();
    }

    /// 双方都核对通过：记住对方的公钥，关掉配对连接，正常的连接随后自动建立
    fn pair_finish(&mut self) {
        let Some(ps) = self.pairing.take() else { return };
        let Some(conn) = ps.conn else { return };
        let Some(mut c) = self.conns.remove(&conn) else { return };
        let old = self.trusted.get(&ps.peer);
        let rec = PeerRecord {
            id: ps.peer.clone(),
            name: c.name.clone(),
            os: c.os.clone(),
            public: hex(&c.public),
            displays: c.displays.clone(),
            addrs: match (c.dialed, c.via) {
                (true, Via::Lan(a)) => vec![a.to_string()],
                _ => old.map(|o| o.addrs.clone()).unwrap_or_default(),
            },
            paired_at: old.map(|o| o.paired_at).unwrap_or_else(now_ms),
            last_seen: now_ms(),
        };
        self.trusted.insert(ps.peer.clone(), rec);
        self.save_peers();
        // 重新配对过的电脑不再算「忘掉」；告诉其他电脑多了一台
        if self.forgotten.remove(&ps.peer).is_some() {
            self.save_forgotten();
        }
        self.share_peers();
        // 只由发起方（用户正坐在前面输码的那台）摆放新电脑，避免两边各摆一次、互相覆盖
        if ps.initiator {
            self.place_new(&ps.peer);
        }
        self.next_try.insert(ps.peer.clone(), (Instant::now(), Duration::from_millis(250)));
        // 让连接把剩下的消息发完再关
        let task = std::mem::replace(&mut c.task, tokio::spawn(async {}).abort_handle());
        drop(c);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            task.abort();
        });
        if !self.collab {
            self.set_collab_everywhere(true);
        }
        self.notify(Notice::PairDone { ok: true, peer: ps.peer_name, reason: None });
        self.notify(Notice::Devices);
    }

    /// 新配对的电脑还不在排列里：贴着本机放一个不重叠的位置（右、左、下、上）
    /// 排列里要有本机。没有排列、或者排列里一台认识的电脑都没有（比如旧版原型留下的示例数据）
    /// 就从本机重新开始；已经有别的真电脑但缺本机，就把本机放在空的地方
    fn ensure_me_in_layout(&mut self) {
        let ids: Vec<String> = self
            .layout
            .get("devices")
            .and_then(|d| d.as_array())
            .map(|a| a.iter().filter_map(|p| p.get("id").and_then(|v| v.as_str()).map(String::from)).collect())
            .unwrap_or_default();
        if ids.contains(&self.me.id) {
            return;
        }
        let known = ids.iter().any(|i| self.trusted.contains_key(i));
        if !known {
            self.layout = serde_json::json!({ "version": 3, "devices": [{ "id": self.me.id, "x": 0, "y": 0, "pose": null }], "displays": [], "links": { "disabled": [] } });
            return;
        }
        let w = self.world();
        let right = w.rects.iter().map(|r| r.x + r.w).max().unwrap_or(0);
        if let Some(list) = self.layout.get_mut("devices").and_then(|d| d.as_array_mut()) {
            list.push(serde_json::json!({ "id": self.me.id, "x": right, "y": 0, "pose": null }));
        }
    }

    /// 收到别的电脑的新排列时，它可能不认识我配对过的某台电脑（比如第三台只和我配了对），
    /// 新排列里就没有那台。把它按原来相对本机的位置补回去；补回去会压到别的屏就重新找空位。
    fn keep_missing(&mut self, old: &serde_json::Value) {
        let entries = |l: &serde_json::Value| -> Vec<serde_json::Value> { l.get("devices").and_then(|d| d.as_array()).cloned().unwrap_or_default() };
        let pos = |e: &serde_json::Value| (e.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0), e.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0));
        let id_of = |e: &serde_json::Value| e.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let (olds, news) = (entries(old), entries(&self.layout));
        let missing: Vec<serde_json::Value> =
            olds.iter().filter(|e| self.trusted.contains_key(&id_of(e)) && !news.iter().any(|n| id_of(n) == id_of(e))).cloned().collect();
        if missing.is_empty() || self.layout.get("devices").is_none() {
            return;
        }
        let me_old = olds.iter().find(|e| id_of(e) == self.me.id).map(pos);
        let me_new = news.iter().find(|e| id_of(e) == self.me.id).map(pos);
        let mut redo = Vec::new();
        for mut e in missing {
            let id = id_of(&e);
            if let (Some((ox, oy)), Some((nx, ny))) = (me_old, me_new) {
                let (x, y) = pos(&e);
                e["x"] = (x - ox + nx).into();
                e["y"] = (y - oy + ny).into();
            }
            if let Some(list) = self.layout.get_mut("devices").and_then(|d| d.as_array_mut()) {
                list.push(e);
            }
            let w = self.world();
            let overlaps = w.rects.iter().filter(|a| a.dev == id).any(|a| {
                w.rects.iter().any(|b| b.dev != id && a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y)
            });
            if overlaps {
                if let Some(list) = self.layout.get_mut("devices").and_then(|d| d.as_array_mut()) {
                    list.retain(|x| id_of(x) != id);
                }
                redo.push(id);
            }
        }
        self.on_cmd(Cmd::SetLayout(self.layout.clone()));
        for id in redo {
            self.place_new(&id);
        }
    }

    fn place_new(&mut self, id: &str) {
        let in_layout = self.layout.get("devices").and_then(|d| d.as_array()).is_some_and(|a| a.iter().any(|p| p.get("id").and_then(|v| v.as_str()) == Some(id)));
        if in_layout {
            return;
        }
        if self.trusted.get(id).is_none_or(|r| r.displays.is_empty()) {
            return;
        }
        self.ensure_me_in_layout();
        let Some(rec) = self.trusted.get(id).cloned() else { return };
        if rec.displays.is_empty() {
            return;
        }
        let w = self.world();
        let mine: Vec<_> = w.rects.iter().filter(|r| r.dev == self.me.id).collect();
        if mine.is_empty() {
            return;
        }
        let (l, t) = (mine.iter().map(|r| r.x).min().unwrap(), mine.iter().map(|r| r.y).min().unwrap());
        let (r, b) = (mine.iter().map(|r| r.x + r.w).max().unwrap(), mine.iter().map(|r| r.y + r.h).max().unwrap());
        // 新电脑的屏（相对它自己的原点）：v3 按实际物理大小，v2 按系统坐标一比一
        let v3 = self.layout.get("version").and_then(|v| v.as_u64()).unwrap_or(0) >= 3;
        let ds: Vec<(i64, i64, i64, i64)> = if v3 {
            crate::geometry::device_rects(&rec.displays)
        } else {
            rec.displays.iter().map(|d| (d.x as i64, d.y as i64, d.width as i64, d.height as i64)).collect()
        };
        let (dl, dt) = (ds.iter().map(|d| d.0).min().unwrap(), ds.iter().map(|d| d.1).min().unwrap());
        let (dr, db) = (ds.iter().map(|d| d.0 + d.2).max().unwrap(), ds.iter().map(|d| d.1 + d.3).max().unwrap());
        let main = mine[0];
        let cands = [(r - dl, main.y - dt), (l - dr, main.y - dt), (main.x - dl, b - dt), (main.x - dl, t - db)];
        let free = |ox: i64, oy: i64| {
            ds.iter().all(|&(dx, dy, ww, hh)| {
                let (x, y) = (ox + dx, oy + dy);
                w.rects.iter().all(|o| !(x < o.x + o.w && x + ww > o.x && y < o.y + o.h && y + hh > o.y))
            })
        };
        let (ox, oy) = cands.iter().copied().find(|&(x, y)| free(x, y)).unwrap_or(cands[0]);
        if let Some(list) = self.layout.get_mut("devices").and_then(|d| d.as_array_mut()) {
            list.push(serde_json::json!({ "id": id, "x": ox, "y": oy, "pose": null }));
        }
        self.on_cmd(Cmd::SetLayout(self.layout.clone()));
        self.notify(Notice::Layout);
    }

    fn pair_fail(&mut self, reason: Option<String>) {
        if let Some(ps) = self.pairing.take() {
            if !ps.initiator && reason.as_deref() == Some("wrongCode") {
                self.pair_fails.push(Instant::now());
            }
            if let Some(conn) = ps.conn {
                self.conns.remove(&conn);
            }
            self.notify(Notice::PairDone { ok: false, peer: ps.peer_name, reason });
        }
    }

    fn pair_cancel_inner(&mut self) {
        if self.pairing.is_some() {
            self.pair_fail(Some("cancelled".into()));
        }
    }
}

async fn connect_any(addrs: Vec<SocketAddr>) -> Option<TcpStream> {
    let mut set = tokio::task::JoinSet::new();
    for a in addrs {
        set.spawn(async move { tokio::time::timeout(DIAL_TIMEOUT, TcpStream::connect(a)).await });
    }
    while let Some(r) = set.join_next().await {
        if let Ok(Ok(Ok(s))) = r {
            set.abort_all();
            return Some(s);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
async fn run_conn(ev: UnboundedSender<Ev>, id: u64, stream: Wire, private: Arc<Vec<u8>>, initiator: bool, expect: Option<String>, hello: Msg, pair: bool, reg: Arc<crate::files::Registry>) {
    let bt = matches!(stream, Wire::Bluetooth(_));
    let fail = |reason: String| {
        let _ = ev.send(Ev::Failed { conn: id, peer: expect.clone(), reason, bt });
    };
    let link: Link = match net::handshake(stream, &private, initiator).await {
        Ok(l) => l,
        Err(e) => return fail(e),
    };
    let peer = device_id(&link.remote_static);
    if expect.as_ref().is_some_and(|e| *e != peer) {
        return fail("对方身份不符".into());
    }
    let (mut r, mut w) = (link.reader, link.writer);
    if let Err(e) = w.send(&hello).await {
        return fail(e);
    }
    let their = match tokio::time::timeout(Duration::from_secs(if bt { 8 } else { 3 }), r.recv()).await {
        Ok(Ok(m @ Msg::Hello { .. })) => m,
        // 数据连接：对方来取拖放的文件（握手后第一条就是 FileGet）。和键鼠连接分开，交给文件服务
        Ok(Ok(m @ Msg::FileGet { .. })) if !initiator && !bt => {
            let _ = ev.send(Ev::Failed { conn: id, peer: None, reason: "dataConnection".into(), bt });
            crate::files::serve(reg, peer, r, w, m).await;
            return;
        }
        _ => return fail("没有收到问候".into()),
    };
    let their_pair = matches!(their, Msg::Hello { pair: true, .. });
    let mv = matches!(their, Msg::Hello { version, .. } if version >= VERSION_UDP);
    let beats_unordered = matches!(their, Msg::Hello { version, .. } if version >= VERSION_RACE);
    let (tx, mut rx) = unbounded_channel::<Msg>();
    let udp: UdpSlot = Arc::default();
    let slot = udp.clone();
    let mirror: MirrorSlot = Arc::default();
    let alt = mirror.clone();
    // 发送：把排着队的消息合成一次写入。
    // 对方认 Mv 时把鼠标位移改成累计位置，局域网上同时从 UDP 发一份（TCP 遇到丢包要等重传，UDP 不等）
    tokio::spawn(async move {
        let (mut ord, mut seq, mut cum) = (0u32, 0u32, (0f64, 0f64));
        let mut stamp = |m: Msg| -> Msg {
            match m {
                Msg::Motion { dx, dy } if mv => {
                    seq = seq.wrapping_add(1);
                    cum = (cum.0 + dx as f64, cum.1 + dy as f64);
                    let m = Msg::Mv { s: seq, b: ord, x: cum.0, y: cum.1 };
                    if let Some(u) = slot.lock().unwrap().as_ref() {
                        u.send(&m);
                    }
                    if let Some(t) = alt.lock().unwrap().as_ref() {
                        let _ = t.send(Msg::MvAlt { s: seq, b: ord, x: cum.0, y: cum.1 });
                    }
                    m
                }
                // 别的连接抄过来的副本：原样转发，不算进这条连接的次序
                m @ Msg::MvAlt { .. } => m,
                m @ (Msg::Ping { .. } | Msg::Pong { .. }) if beats_unordered => m,
                m => {
                    ord = ord.wrapping_add(1);
                    m
                }
            }
        };
        // 连续排着的鼠标位移合成一条（Mv 是累计值，直接留最新的；老版本的 Motion 把位移加起来）：
        // 路慢时（蓝牙、Wi-Fi 卡了一下）队列不会越积越长，恢复后光标直接到位，而不是几秒钟慢慢追
        let mut batch: Vec<Msg> = Vec::new();
        'run: while let Some(m) = rx.recv().await {
            batch.push(stamp(m));
            while let Ok(m) = rx.try_recv() {
                let m = stamp(m);
                match (batch.last_mut(), m) {
                    (Some(last @ Msg::Mv { .. }), m @ Msg::Mv { .. }) => *last = m,
                    (Some(last @ Msg::MvAlt { .. }), m @ Msg::MvAlt { .. }) => *last = m,
                    (Some(Msg::Motion { dx, dy }), Msg::Motion { dx: x, dy: y }) => {
                        *dx += x;
                        *dy += y;
                    }
                    (_, m) => batch.push(m),
                }
            }
            let alt = batch.iter().any(|m| matches!(m, Msg::MvAlt { .. }));
            for m in batch.drain(..) {
                if w.queue(&m).is_err() {
                    break 'run;
                }
            }
            if w.flush().await.is_err() {
                break;
            }
            // 蓝牙上的鼠标副本：一次最多一条（只留最新的累计位置），隔 ALT_PACE 再发下一条。
            // 写进去不等于发出去（中间有 64KB 的缓冲），不限速就会在蓝牙上越排越长，副本永远比 Wi-Fi 晚
            if alt {
                tokio::time::sleep(ALT_PACE).await;
            }
        }
        w.shutdown().await;
    });
    let up = Up { conn: id, cipher: link.cipher, udp, mirror, public: link.remote_static, hh: link.handshake_hash, hello: their, tx, dialed: initiator, via: link.via, pair: pair || their_pair };
    if ev.send(Ev::Up(Box::new(up))).is_err() {
        return;
    }
    loop {
        match r.recv().await {
            Ok(msg) => {
                if ev.send(Ev::Msg { conn: id, msg }).is_err() {
                    return;
                }
            }
            Err(_) => {
                let _ = ev.send(Ev::Down { conn: id });
                return;
            }
        }
    }
}

/// 读显示器输入源的线程和引擎共用的状态
#[derive(Default)]
struct MonWatch {
    /// 协同开着：读得勤一点
    collab: std::sync::atomic::AtomicBool,
    /// 屏幕刚变过，醒来要马上全读一遍
    kick: std::sync::atomic::AtomicBool,
    /// 到这个时刻之前读得很勤（刚有动静）
    fast_until: Mutex<Option<Instant>>,
    readings: Mutex<HashMap<String, MonReading>>,
}

struct MonReading {
    code: Option<u16>,
    link: Option<String>,
    verdict: Option<bool>,
    ms: u32,
    at: Instant,
}

impl MonWatch {
    fn burst(&self, d: Duration) {
        *self.fast_until.lock().unwrap() = Some(Instant::now() + d);
    }

    /// 下一轮读之前等多久
    fn interval(&self) -> Duration {
        if self.fast_until.lock().unwrap().is_some_and(|t| Instant::now() < t) {
            Duration::from_millis(300)
        } else if self.collab.load(std::sync::atomic::Ordering::Relaxed) {
            Duration::from_secs(1)
        } else {
            Duration::from_secs(4)
        }
    }
}

/// 从本机桌面上摘掉的屏。摘 / 恢复要调系统的显示配置，会卡一两秒，放到单独的线程里做；
/// 做完后屏幕列表的变化由 tick 照常发现。记在 parked.json 里，软件重开后排列里还看得到它们。
///
/// 显示器支持 DDC/CI 时还顺便切它的输入源：每块屏记住「给本机用」和「给别的电脑用」时的输入源编码
/// （monitor-inputs.json），标成「给别的电脑用」就切到别的电脑那一路，给回本机就切回来。
/// 编码是从用户自己切换时读到的，第一次要用户按一下显示器的输入按钮。
/// 指定给别的电脑的屏：上次算的指定（看出哪些是刚指定的）、各屏出现在本机的时刻、用户亲手切回本机照用的
#[derive(Default)]
struct PinState {
    prev: Option<HashSet<String>>,
    seen: HashMap<String, Instant>,
    keep: HashSet<String>,
}

struct Parked {
    list: Arc<Mutex<Vec<Display>>>,
    busy: Arc<std::sync::atomic::AtomicBool>,
    /// 失败过（比如只剩这一块屏）：这一组「给别的电脑用」的屏没变之前不再重试
    failed: Mutex<Option<Vec<String>>>,
    inputs: Arc<Mutex<HashMap<String, Inputs>>>,
    /// 本机哪些屏的接口类型和别的电脑撞了（见 monitor::shared_links）：只按接口类型读不出是不是本机
    shared_links: Arc<Mutex<HashSet<String>>>,
    /// 上次处理过的「别的电脑上同一块显示器被标走了」的本机屏，变了才再处理
    claimed: Mutex<Vec<String>>,
    /// Windows 把摘掉的屏重新编了号又接回来（显示器唤醒、输入切回来）：新编号 → 摘掉时的编号。
    /// 排列里照旧叫原来的编号，新编号不当成一块新屏
    alias: Mutex<HashMap<String, String>>,
    /// 自动摘掉的屏（别的电脑读出这块显示器正显示它，不是用户标的）：摘和恢复都不去切显示器的输入
    auto: Mutex<HashSet<String>>,
    /// 最近自动改桌面（摘 / 接 / 启用）的记录，status.monitors.history 里看；也用来防来回摘接
    flap: Arc<Mutex<Flap>>,
}

/// 防来回摘接：自动改桌面每次都让 Windows 重排屏幕、窗口跳、光标乱，短时间内反复就先停一阵
#[derive(Default)]
struct Flap {
    /// (什么时候, 做了什么, 哪些屏)
    log: std::collections::VecDeque<(std::time::SystemTime, Instant, &'static str, Vec<String>)>,
    paused_until: Option<Instant>,
    /// 写 display-log.jsonl 的文件夹
    dir: Option<std::path::PathBuf>,
}

impl Flap {
    const WINDOW: Duration = Duration::from_secs(120);
    const LIMIT: usize = 4;
    const PAUSE: Duration = Duration::from_secs(300);

    fn record(&mut self, what: &'static str, ids: Vec<String>) {
        self.record_why(what, ids, serde_json::Value::Null);
    }

    fn record_why(&mut self, what: &'static str, ids: Vec<String>, why: serde_json::Value) {
        // 刚做完、系统屏单还没跟上又做了一遍同样的：算同一次
        if self.log.back().is_some_and(|e| e.2 == what && e.3 == ids && e.1.elapsed() < Duration::from_secs(3)) {
            return;
        }
        if let Some(d) = &self.dir {
            display_log(d, serde_json::json!({ "kind": "auto", "what": what, "ids": ids, "why": why }));
        }
        self.log.push_back((std::time::SystemTime::now(), Instant::now(), what, ids));
        while self.log.len() > 20 {
            self.log.pop_front();
        }
        let now = Instant::now();
        let recent = self.log.iter().filter(|e| now.duration_since(e.1) < Self::WINDOW).count();
        if recent >= Self::LIMIT && self.paused_until.is_none_or(|t| now >= t) {
            log::warn!("两分钟内自动改了 {recent} 次桌面，先停 5 分钟自动摘接，免得屏幕和光标来回跳");
            if let Some(d) = &self.dir {
                display_log(d, serde_json::json!({ "kind": "flapPause", "count": recent, "pauseS": Self::PAUSE.as_secs() }));
            }
            self.paused_until = Some(now + Self::PAUSE);
        }
    }

    fn paused(&self) -> bool {
        self.paused_until.is_some_and(|t| Instant::now() < t)
    }

    fn json(&self) -> serde_json::Value {
        let ms = |t: std::time::SystemTime| t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        serde_json::json!({
            "pausedForMs": self.paused_until.and_then(|t| t.checked_duration_since(Instant::now())).map(|d| d.as_millis() as u64),
            "history": self.log.iter().map(|e| serde_json::json!({ "at": ms(e.0), "what": e.2, "ids": e.3 })).collect::<Vec<_>>(),
        })
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Default, Debug, PartialEq)]
struct Inputs {
    here: Option<u16>,
    away: Option<u16>,
}

impl Parked {
    /// 正在后台摘 / 接屏（改系统的显示器排列）
    fn busy(&self) -> bool {
        self.busy.load(std::sync::atomic::Ordering::Acquire)
    }

    fn load(dir: &std::path::Path) -> Parked {
        let read = |f: &str| std::fs::read(dir.join(f)).ok();
        let list = read("parked.json").and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let inputs = read("monitor-inputs.json").and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Parked { list: Arc::new(Mutex::new(list)), busy: Arc::default(), failed: Mutex::new(None), inputs: Arc::new(Mutex::new(inputs)), claimed: Mutex::new(Vec::new()), alias: Mutex::default(), auto: Mutex::default(), shared_links: Arc::default(), flap: Arc::new(Mutex::new(Flap { dir: Some(dir.to_path_buf()), ..Default::default() })) }
    }

    fn save(dir: &std::path::Path, list: &[Display]) {
        let p = dir.join("parked.json");
        if list.is_empty() {
            let _ = std::fs::remove_file(p);
        } else if let Ok(b) = serde_json::to_vec(list) {
            write_atomic(&p, &b);
        }
    }

    /// 系统现在的屏 + 摘掉的屏（排列和别的电脑照常看到它们）。
    /// 摘掉的屏换了编号又出现时，只显示原来的编号（见 alias）
    fn merge(&self, real: Vec<Display>) -> Vec<Display> {
        let list = self.list.lock().unwrap();
        let alias = find_aliases(&list, &real);
        let mut out: Vec<Display> = real.into_iter().filter(|r| !alias.contains_key(&r.id)).collect();
        for d in list.iter() {
            if !out.iter().any(|r| r.id == d.id) {
                out.push(d.clone());
            }
        }
        *self.alias.lock().unwrap() = alias;
        out
    }

    fn aliases(&self) -> HashMap<String, String> {
        self.alias.lock().unwrap().clone()
    }

    /// 让「摘掉的屏」和排列里标的一致：新标的摘掉，取消标记的恢复。
    /// claimed：本机没标、但别的电脑上同一块显示器被标成「给别的电脑用」的屏 —— 意思是它该给本机用了
    /// user：这次是用户刚改了「给谁用」（照办，不受防来回摘接限制）
    #[allow(clippy::too_many_arguments)]
    fn sync(&self, platform: &Arc<dyn Platform>, real: &[Display], dir: &std::path::Path, away: &HashSet<String>, auto: &HashSet<String>, claimed: &HashSet<String>, user: bool, ev: &UnboundedSender<Ev>) {
        use std::sync::atomic::Ordering;
        if !platform.can_detach() || self.busy.load(Ordering::Acquire) {
            return;
        }
        let mut want: Vec<String> = away.iter().cloned().collect();
        want.sort();
        let mut claim: Vec<String> = claimed.iter().cloned().collect();
        claim.sort();
        let new_claims: Vec<String> = {
            let mut last = self.claimed.lock().unwrap();
            let n = claim.iter().filter(|c| !last.contains(c)).cloned().collect();
            *last = claim;
            n
        };
        let failed_before = self.failed.lock().unwrap().as_ref() == Some(&want);
        let parked = self.list.lock().unwrap().clone();
        let detach: Vec<Display> = if failed_before { vec![] } else { real.iter().filter(|d| away.contains(&d.id)).cloned().collect() };
        let restored: Vec<String> = parked.iter().filter(|d| !away.contains(&d.id)).map(|d| d.id.clone()).collect();
        let restored_names: Vec<String> = parked.iter().filter(|d| !away.contains(&d.id)).map(|d| d.name.clone()).collect();
        if detach.is_empty() && restored.is_empty() && new_claims.is_empty() {
            return;
        }
        // 短时间里已经自动摘接了好几次：先不动（用户亲手改的照办），停的这阵过了再按当时的情况来
        if !user && new_claims.is_empty() && self.flap.lock().unwrap().paused() {
            return;
        }
        {
            let mut f = self.flap.lock().unwrap();
            let mut a: Vec<&String> = auto.iter().collect();
            a.sort();
            let why = serde_json::json!({ "away": want, "auto": a, "user": user });
            if !detach.is_empty() {
                f.record_why("park", detach.iter().map(|d| d.id.clone()).collect(), why.clone());
            }
            if !restored.is_empty() {
                f.record_why("restore", restored.clone(), why);
            }
        }
        *self.failed.lock().unwrap() = None;
        self.busy.store(true, Ordering::Release);
        // 自动的：之前自动摘的 + 这次要自动摘的，这些都不碰显示器输入（显示器自己已经切走 / 切回来了）
        let quiet: HashSet<String> = {
            let mut a = self.auto.lock().unwrap();
            let q: HashSet<String> = a.iter().chain(auto.iter()).cloned().collect();
            *a = auto.iter().filter(|id| away.contains(*id)).cloned().collect();
            q
        };
        let (list, busy, p, dir, ev, inputs) = (self.list.clone(), self.busy.clone(), platform.clone(), dir.to_path_buf(), ev.clone(), self.inputs.clone());
        let shared = self.shared_links.lock().unwrap().clone();
        let alias = self.aliases();
        std::thread::spawn(move || {
            let mut inp = inputs.lock().unwrap().clone();
            let before = inp.clone();
            let mut learn = Vec::new();
            let mut keep: Vec<Display> = parked.into_iter().filter(|d| want.contains(&d.id)).collect();
            let mut ok = true;
            // Windows 恢复只能「全部扩展」：顺带启用了的、本来没启用的别的屏（比如正在显示别的电脑的 ASUS）再放回去
            let mut extra: Vec<String> = Vec::new();
            if !restored.is_empty() {
                let shown: Vec<String> = p.displays().into_iter().map(|d| d.id).collect();
                // 恢复会把摘掉的屏一起放回来，还要摘的再摘一次
                if let Err(e) = p.restore_displays() {
                    log::warn!("恢复显示器失败：{e}");
                    ok = false;
                }
                std::thread::sleep(Duration::from_millis(800));
                let names: Vec<String> = restored_names.clone();
                extra = p
                    .displays()
                    .into_iter()
                    .filter(|d| !shown.contains(&d.id) && !restored.contains(&d.id) && !names.iter().any(|n| crate::geometry::same_monitor(n, &d.name)))
                    .filter(|d| !keep.iter().any(|k| k.id == d.id || crate::geometry::same_monitor(&k.name, &d.name)))
                    .map(|d| d.id)
                    .collect();
            }
            // 给回本机的屏：切回本机那一路输入
            for id in restored.iter().chain(new_claims.iter()).filter(|id| !quiet.contains(*id)) {
                if !switch_here(&*p, id, inp.entry(id.clone()).or_default()) {
                    learn.push(id.clone());
                }
            }
            // 新标走的屏：显示器还在本机这一路就切到别的电脑那一路；已经切过去了就记住那一路的编码
            for d in &detach {
                if quiet.contains(&d.id) {
                    if !keep.iter().any(|k| k.id == d.id) {
                        keep.push(d.clone());
                    }
                    continue;
                }
                // 换了编号的屏：输入源编码记在原来的编号下，列表里也只留原来那一项
                let key = alias.get(&d.id).cloned().unwrap_or_else(|| d.id.clone());
                let e = inp.entry(key).or_default();
                match p.ddc_input(&d.id) {
                    Some(c) if Some(c) == e.here => {
                        if let Some(a) = e.away {
                            p.ddc_set_input(&d.id, a);
                        }
                    }
                    // 读出来明明在显示本机（按接口能判断）：这是本机这一路，不能当成别的电脑那一路记下
                    Some(c) if crate::monitor::verdict(p.monitor_link(&d.id), Some(c), None, None, shared.contains(&d.id)) == Some(true) => {
                        e.here = Some(c);
                        if e.away == Some(c) {
                            e.away = None;
                        }
                        if let Some(a) = e.away {
                            p.ddc_set_input(&d.id, a);
                        }
                    }
                    Some(c) => e.away = Some(c),
                    None => {}
                }
                if !alias.contains_key(&d.id) && !keep.iter().any(|k| k.id == d.id) {
                    keep.push(d.clone());
                }
            }
            if (!keep.is_empty() && !(restored.is_empty() && detach.is_empty())) || !extra.is_empty() {
                let mut ids: Vec<String> = keep.iter().map(|d| d.id.clone()).collect();
                ids.extend(detach.iter().filter(|d| alias.contains_key(&d.id)).map(|d| d.id.clone()));
                ids.extend(extra.iter().cloned());
                if let Err(e) = p.detach_displays(&ids) {
                    log::warn!("摘掉显示器失败：{e}");
                    keep.clear();
                    ok = false;
                }
            }
            Parked::save(&dir, &keep);
            *list.lock().unwrap() = keep;
            if inp != before {
                save_inputs(&dir, &inp);
            }
            *inputs.lock().unwrap() = inp;
            busy.store(false, Ordering::Release);
            let _ = ev.send(Ev::Cmd(Cmd::ParkDone { failed: (!ok).then_some(want) }));
            // 还不知道本机那一路的编码：请用户按一下显示器的输入按钮，看着它变（最多一分钟，只在这时读）
            for id in learn {
                let start = p.ddc_input(&id);
                if start.is_none() {
                    continue; // 这块显示器不支持 DDC/CI
                }
                // 现在显示的是别的电脑那一路（记过就用记的）；变成别的值就是用户切到本机了
                let other = inputs.lock().unwrap().get(&id).and_then(|e| e.away).or(start);
                let _ = ev.send(Ev::Cmd(Cmd::InputLearn { display: id.clone(), done: false }));
                let t = Instant::now();
                while t.elapsed() < Duration::from_secs(60) {
                    std::thread::sleep(Duration::from_millis(700));
                    match p.ddc_input(&id) {
                        Some(c) if Some(c) != other => {
                            let mut all = inputs.lock().unwrap();
                            all.entry(id.clone()).or_default().here = Some(c);
                            save_inputs(&dir, &all);
                            drop(all);
                            let _ = ev.send(Ev::Cmd(Cmd::InputLearn { display: id.clone(), done: true }));
                            break;
                        }
                        _ => {}
                    }
                }
            }
        });
    }
}

/// 「全部扩展」以后：本来没启用、也不是要启用的那几块（型号名）的屏，再摘回去（不记进 parked，照旧是「接着没启用」）
fn undo_extra(p: &dyn Platform, before: &[String], names: &[String]) -> Result<(), String> {
    let extra: Vec<String> =
        p.displays().into_iter().filter(|d| !before.contains(&d.id) && !names.iter().any(|n| crate::geometry::same_monitor(n, &d.name))).map(|d| d.id).collect();
    if extra.is_empty() {
        return Ok(());
    }
    p.detach_displays(&extra)
}

/// 摘掉的屏（parked）不在系统列表里了，系统里却多出一块同型号的屏：多半是 Windows 给它换了编号。
/// 只在毫无歧义时认：这个型号在系统里只有一块，摘掉的里也只有一块。两块一模一样的显示器不猜
fn find_aliases(parked: &[Display], real: &[Display]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for p in parked.iter().filter(|p| !real.iter().any(|r| r.id == p.id)) {
        let same: Vec<&Display> = real.iter().filter(|r| crate::geometry::same_monitor(&p.name, &r.name)).collect();
        let twins = parked.iter().filter(|q| crate::geometry::same_monitor(&p.name, &q.name)).count();
        if let [r] = same.as_slice() {
            if twins == 1 && !parked.iter().any(|q| q.id == r.id) {
                out.insert(r.id.clone(), p.id.clone());
            }
        }
    }
    out
}

fn save_inputs(dir: &std::path::Path, inp: &HashMap<String, Inputs>) {
    if let Ok(b) = serde_json::to_vec(inp) {
        write_atomic(&dir.join("monitor-inputs.json"), &b);
    }
}

/// 让显示器切到本机这一路。返回 false：还不知道本机这一路的编码（读到的就是别的电脑那一路，或者读不到）
fn switch_here(p: &dyn Platform, id: &str, e: &mut Inputs) -> bool {
    let cur = p.ddc_input(id);
    match (e.here, cur) {
        (Some(h), Some(c)) if c != h => {
            p.ddc_set_input(id, h);
            true
        }
        (Some(_), _) => true,
        // 只有知道别的电脑那一路时，才能断定读到的不是它
        (None, Some(c)) if e.away.is_some_and(|a| a != c) => {
            e.here = Some(c);
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod flap_tests {
    use super::*;

    #[test]
    fn pauses_after_repeated_auto_changes() {
        let mut f = Flap::default();
        for i in 0..3 {
            f.record("park", vec![format!("D{i}")]);
            assert!(!f.paused());
        }
        f.record("restore", vec!["D0".into()]);
        assert!(f.paused());
        assert_eq!(f.json()["history"].as_array().unwrap().len(), 4);
    }
}

#[cfg(test)]
mod flap_dedup_tests {
    use super::*;

    #[test]
    fn same_change_twice_counts_once() {
        let mut f = Flap::default();
        f.record("park", vec!["D5".into()]);
        f.record("park", vec!["D5".into()]);
        f.record("restore", vec!["D5".into()]);
        f.record("park", vec!["D5".into()]);
        assert!(!f.paused());
        assert_eq!(f.log.len(), 3);
    }
}
