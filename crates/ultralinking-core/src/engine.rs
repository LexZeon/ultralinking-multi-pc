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
#[path = "engine_lane.rs"]
mod lane_impl;
pub use lane_impl::Feedback;
#[path = "engine_follow.rs"]
mod follow_impl;
#[path = "engine_stuck.rs"]
mod stuck_impl;
#[doc(hidden)]
pub use stuck_impl::STUCK_TEST_MS;
#[path = "engine_skip.rs"]
mod skip_impl;
#[path = "engine_displays.rs"]
mod displays_impl;
use displays_impl::*;
#[path = "engine_handoff.rs"]
mod handoff_impl;
#[path = "engine_mask.rs"]
mod mask_impl;
#[path = "engine_update.rs"]
mod update_impl;

use crate::proto::{Msg, SwitchMsg, VERSION_SWITCH, VERSION, VERSION_COLLAB, VERSION_KB_FOLLOW, VERSION_KB_ONLY, VERSION_LANE, VERSION_PERMS, VERSION_RACE, VERSION_SHOWING, VERSION_UDP, VERSION_WATCH};
use crate::screen::{self, Frame, Screen, Stream, Want};
use crate::store::{device_id, hex, now_ms, PeerRecord, Store};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

pub const DEFAULT_PORT: u16 = 47821;
/// 这么久没收到对方任何消息就当断线（睡眠、拔网线、Wi-Fi 切换）
const DEAD_AFTER: Duration = Duration::from_millis(3500);
/// 旧的蓝牙地址这么久没听到，才当作真的换了地址
const BT_GONE: Duration = Duration::from_secs(10);
/// 顶到边时系统光标离边还有这么远（逻辑点），就算是跳过来的，不是推过来的
const JUMP_PT: f64 = 150.0;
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
    /// 本机运行的发布版本（标签，如 v0.1.0-build.226）；自己编译的是 dev，不自动更新
    pub build: String,
}

impl Config {
    pub fn new(dir: PathBuf, name: String, platform: Arc<dyn Platform>, notify: Box<dyn Fn(Notice) + Send + Sync>) -> Config {
        Config { dir, name, port: DEFAULT_PORT, beacon_port: discovery::BEACON_PORT, mdns: true, clipboard: true, platform, notify, control: true, control_home: false, screen: screen::native(), extra_perms: Arc::new(perms::NoExtra), bluetooth: true, udp_announce: None, clip_board: None, build: "dev".into() }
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
    /// 显示器遮罩没开成（oldSystem / permission / locked / offline / oldVersion / system），或开了但要人看一眼够不够黑（gamma）
    MaskNote { name: String, why: String },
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
    /// 自更新的状态变了（面板读 Handle::update_status）
    Update,
    /// 新版已下好、安装脚本已起来：应用马上退出（脚本等它退出才换文件）
    UpdateRestart { tag: String },
    /// 系统里这些鼠标键一直按着，可能卡住了（0 左 1 右 2 中；空 = 已经松开了）。界面提示并给一个「松开」
    ButtonStuck { buttons: Vec<u8> },
    /// 键鼠交过去的那台迟迟没有跟着动（太忙或者网络卡住）。back：已经把键鼠还给本机；dev 为 None：没事了
    PeerSlow { dev: Option<String>, name: Option<String>, back: bool },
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
    /// 开着遮罩的屏 id：那块屏在人眼里是黑的，电脑照常干活，截图照常
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub masked: Vec<String>,
    /// 离线电脑上次在线的时间（毫秒时间戳），界面显示「上次在线 X 分钟前」；在线或不知道时为 None
    pub last_seen: Option<u64>,
    /// 这台电脑的系统权限（本机实时；别的电脑是它最后一次同步过来的，离线或旧版本为空）
    pub perms: Vec<PermState>,
    /// 这台电脑上此刻在显示别的电脑的屏（同一块显示器接在两台电脑上、切到了另一路输入），自动识别的
    pub elsewhere: Vec<String>,
    /// 共享显示器的这一份此刻归哪台电脑（屏 id → 电脑 id），归属知道了才有。引擎唯一的判断（shared.rs），面板照着显示
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub owners: HashMap<String, String>,
    /// 共享显示器的这一份是怎么判断的（屏 id → 理由，如 readsHere / signal / unknown / pinAbsent）：面板据此提示和问用户
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub why: HashMap<String, String>,
    /// 显示器关着 / 待机 / 没信号的屏 id（读显示器得知）：光标像拔掉一样跳过，开回来自动恢复
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dark: Vec<String>,
    /// 热键编号：修饰键 + 这个数字直达这台（None = 没有编号）
    pub hotkey: Option<u8>,
    /// 线接着、系统却没启用的显示器（型号名）：比如 Windows 设成了「仅电脑屏幕」。只有本机知道
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub idle: Vec<IdleView>,
    /// 这台系统里现在没有、但接着（没启用）或以前当过共享屏的显示器（型号名）：面板把它算作那块显示器在这台上的一份，
    /// 「给谁用」里照样能选这台。本机的自己记，别的电脑的由它发来（Msg::Idle）
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub known: Vec<String>,
    /// 在线但暂时不能用、光标跳过它：locked（锁屏）/ asleep（要睡了）/ noControl（没授权、钩子没装上）。离线看 online
    #[serde(skip_serializing_if = "Option::is_none")]
    pub absent: Option<&'static str>,
    /// 这台运行的版本（发布标签）；旧版本没报、或离线时为 None
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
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
    /// 系统里一直按着、可能卡住的鼠标键（0 左 1 右 2 中）
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stuck_buttons: Vec<u8>,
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
    /// 移动反馈：每台电脑的光标多久跟上、慢在路上还是慢在那台
    pub feedback: Vec<Feedback>,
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
    /// 最近的键鼠归属变化：鼠标 / 键盘交给哪台、为什么（edge、hotkey、localMouseMoved、peerLost……）
    pub handoffs: serde_json::Value,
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
    /// 补回最后一次移动反馈
    LaneAck(lane_impl::Slot),
    SetPref(String, serde_json::Value),
    /// 锁住 / 放开光标（None = 切换）
    Lock(Option<bool>),
    ReleaseStuck(tokio::sync::oneshot::Sender<Vec<u8>>),
    /// 别的电脑交过来的光标在边上停够了没有
    DwellCheck,
    /// 本机状态可能变了（系统说要睡了 / 醒了）：马上看一眼、告诉别的电脑
    SkipTick,
    LocalPref(String, serde_json::Value),
    GameEdge(bool),
    BtRace(bool),
    /// 测试用：从这条（假的）蓝牙链路去连 expect
    TestBtDial(tokio::io::DuplexStream, String),
    TestDropMain(String),
    TestStall(Duration),
    /// 摘 / 恢复显示器的线程做完了；failed：失败时那一组屏，不再重试
    ParkDone { failed: Option<Vec<String>> },
    /// 要给出去的屏是本机最后一块开着的：留着开着（光标不进），告诉用户
    KeptOn,
    /// 本机刚把共享显示器切到一路可能是 owner 的输入（在试）：叫它再启用一次
    ProbeSwitched { owner: String, name: String },
    /// 本机读显示器输入源的结果变了（见 monitor.rs）
    Showing(crate::monitor::Report),
    /// 读输入源的线程看到本机屏的接口类型（变了才发）
    Links(HashMap<String, crate::monitor::Link>),
    /// 读输入源的线程看到本机哪些屏的显示器关着 / 待机 / 没信号（变了才发）
    Dark(HashMap<String, bool>),
    /// 人停了一会儿又回到本机键鼠前：读输入源的线程已经看了一眼，再请别的电脑也看一眼
    Looked,
    /// 系统说显示器变了（插拔、分辨率、缩放、排列、睡醒）：马上重新看，不等轮询
    DisplaysChanged,
    /// 后台线程读完了显示器：结果、谁要的、花了多少毫秒
    DisplaysRead(Vec<Display>, &'static str, f32, Vec<crate::input::IdleMonitor>),
    /// 把接着但没启用的显示器启用起来（Windows：扩展到这些显示器）
    /// 启用接着没启用的屏：None = 全部（用户按的），Some(型号名) = 只要这些（别的电脑读出切过来了）
    EnableIdle(Option<Vec<String>>),
    /// 启用做完了（成功与否）
    EnableIdleDone(Result<(), String>),
    /// 本软件刚把这块屏的显示器切到本机那一路（接回时）：过一会儿重新协商一次（读数判断不了黑屏）
    SwitchedHere(String),
    /// 用户在面板上点了「重新点亮」
    RelinkNow(String),
    /// 「刷新显示器」：本机做，也让别的电脑一起做
    RefreshMonitors,
    /// 遮住 / 露出这台电脑的这块屏
    Mask(String, String, bool),
    /// 关掉所有电脑的遮罩
    Unmask,
    /// 本机遮不了（原因）
    MaskFailed(&'static str),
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
    Logs { since_ms: u64, out: std::path::PathBuf, reply: tokio::sync::oneshot::Sender<serde_json::Value> },
    LogsEnd(u64),
    /// 一台电脑的日志存好了
    LogsSaved { peer: String, req: u64, entry: serde_json::Value },
    LogsSend { peer: String, req: u64, files: Vec<(String, String)> },
    /// 自更新状态变了（后台线程发来）：通知界面，下好了就看能不能装
    UpdateTick,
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
    updater: Arc<crate::update::Updater>,
}

impl Handle {
    /// 本机版本和自更新状态
    pub fn update_status(&self) -> crate::update::Status {
        self.updater.status()
    }
    /// 手点「更新」：去找新版（latest / preview / 指定标签），下好马上装（返回后在后台做，进度看 update_status）
    pub fn update(&self, want: crate::update::Want) -> Result<(), &'static str> {
        let r = self.updater.check(want, true);
        self.cmd(Cmd::UpdateTick);
        r
    }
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
            "foreignClicks": crate::input::FOREIGN_CLICKS.load(Relaxed),
            "buttonFixes": crate::input::BUTTON_FIXES.load(Relaxed),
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
    /// 黑屏了：让本机这块屏降一档分辨率再升回，重新协商一次（面板「重新点亮」；只读时不做）
    pub fn relink_display(&self, id: &str) {
        self.cmd(Cmd::RelinkNow(id.into()))
    }
    /// 「刷新显示器」：所有电脑按现在的归属，把归自己的共享屏切到自己那一路，再降一档分辨率拉回（只读时不做）
    pub fn refresh_monitors(&self) {
        self.cmd(Cmd::RefreshMonitors)
    }
    /// 显示器遮罩：只有屏幕前的人看到黑，截图、远程画面、AI 助手不受影响。dev 可以是本机或任何一台连着的电脑
    pub fn mask(&self, dev: &str, display: &str, on: bool) {
        self.cmd(Cmd::Mask(dev.into(), display.into(), on))
    }
    /// 关掉所有电脑的遮罩（和按 Shift+Esc 一样）
    pub fn unmask_all(&self) {
        self.cmd(Cmd::Unmask)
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
    /// 测试用：本机和 peer 之间的主连接突然断掉（像 Wi-Fi 掉了），有备用就换过去
    #[doc(hidden)]
    pub fn test_drop_main(&self, peer: &str) {
        self.cmd(Cmd::TestDropMain(peer.into()))
    }
    /// 测试用：引擎主循环停 d 这么久（像电脑太忙、一直轮不到它运行）
    #[doc(hidden)]
    pub fn test_stall(&self, d: Duration) {
        self.cmd(Cmd::TestStall(d))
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
    /// 系统里卡着的鼠标键都补一个松开（面板「松开」按钮、`ultralinking buttons release`）。返回松开了哪些
    pub async fn release_stuck_buttons(&self) -> Vec<u8> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.cmd(Cmd::ReleaseStuck(tx));
        rx.await.unwrap_or_default()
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
    /// `ultralinking logs`：本机和每台连着的电脑 since_ms 以后的日志，存到 out/<电脑>/
    pub fn logs(&self, since_ms: u64, out: std::path::PathBuf) -> tokio::sync::oneshot::Receiver<serde_json::Value> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.cmd(Cmd::Logs { since_ms, out, reply: tx });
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
    Msg { conn: u64, msg: Msg, at: Instant },
    Down { conn: u64 },
    /// 剪贴板线程打包好的本机剪贴板，要发给 peer
    ClipData { peer: String, data: Box<crate::proto::ClipData> },
    /// 别的电脑送来的那份（编号），本机剪贴板上是不是已经有了
    ClipHave { id: u64, have: bool },
    /// 剪贴板写好了（tag 是截屏请求的编号）
    ClipWritten { tag: u64, res: Result<(), String> },
    /// 本机截好了一块屏（for_peer：替别的电脑截的）
    ShotFile { req: u64, for_peer: Option<String>, res: Result<(PathBuf, u32, u32, String), String> },
    Fetched { peer: String, text: String },
    /// 剪贴板已经换好：按粘贴键
    PasteKeys { mac: bool },
    /// 局域网 UDP 快速通道收到的（已解密、只会是 Mv / Ping / Pong）
    Udp { conn: u64, msg: Msg, at: Instant },
    /// 取文件的进度
    Xfer(crate::files::Progress),
    /// 本机发起的系统拖放结束了
    DragEnded { id: u64, turn: u64, dropped: bool },
}

fn ev_kind(ev: &Ev) -> &'static str {
    match ev {
        Ev::Cmd(c) => match c {
            Cmd::Logs { .. } | Cmd::LogsSaved { .. } | Cmd::LogsSend { .. } | Cmd::LogsEnd(_) => "cmd.logs",
            Cmd::SetLayout(_) | Cmd::SetPref(..) => "cmd.save",
            Cmd::DisplaysChanged | Cmd::DisplaysRead(..) | Cmd::Showing(_) | Cmd::Looked | Cmd::ParkDone { .. } | Cmd::Dark(_) | Cmd::Links(_) => "cmd.displays",
            Cmd::Agent(..) | Cmd::View(..) => "cmd.agent",
            Cmd::Watch(..) | Cmd::Unwatch(..) | Cmd::FrameAck(..) => "cmd.watch",
            Cmd::Release | Cmd::TakeControl(_) | Cmd::ReleaseStuck(_) => "cmd.control",
            Cmd::SetCollab(_) | Cmd::RequestPermissions | Cmd::RefreshPerms => "cmd.input",
            Cmd::ProbeTick | Cmd::ProbeEnd | Cmd::Probe { .. } => "cmd.probe",
            Cmd::Seen(_) => "seen",
            _ => "cmd",
        },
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
        Ev::ClipHave { .. } => "clipHave",
        Ev::ClipWritten { .. } => "clipWritten",
        Ev::ShotFile { .. } => "shotFile",
        Ev::Fetched { .. } => "fetched",
        Ev::PasteKeys { .. } => "paste",
        Ev::Udp { .. } => "udp",
        Ev::Xfer(_) => "xfer",
        Ev::DragEnded { .. } => "dragEnded",
    }
}

/// 一条连接最近收到东西的时刻，收包任务和主循环共用。
/// 判断断线要看路通不通，不能看主循环忙不忙：12-26 LexZeon 的主循环停了十几秒，好好的连接被两边都当成断了
#[derive(Clone)]
struct Alive(Arc<std::sync::atomic::AtomicU64>);

impl Alive {
    fn new() -> Alive {
        let a = Alive(Arc::default());
        a.mark();
        a
    }
    fn now() -> u64 {
        static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        T0.get_or_init(Instant::now).elapsed().as_millis() as u64
    }
    fn mark(&self) {
        self.0.store(Self::now(), std::sync::atomic::Ordering::Relaxed);
    }
    /// 多久没收到东西了
    fn quiet(&self) -> Duration {
        Duration::from_millis(Self::now().saturating_sub(self.0.load(std::sync::atomic::Ordering::Relaxed)))
    }
}

/// 积压着的鼠标位移只留最新的：位移是累计位置，前面的都算在最后一条里。
/// 本机忙了一阵再轮到时，光标一步到位，而不是把几秒前的移动一格格补放一遍（12-26 LexZeon 补放了 28 秒）。
/// 中间隔着点击、按键等别的事就不跨过去合，点的位置不能变
fn latest_moves(evs: Vec<Ev>) -> Vec<Ev> {
    if evs.len() < 3 {
        return evs;
    }
    let mut out: Vec<Option<Ev>> = Vec::with_capacity(evs.len());
    // 哪条连接、走哪条路（UDP 的副本可能被扣着等 TCP，两条路分开合）→ 上一条位移在 out 里的位置
    let mut last: HashMap<(u64, bool), usize> = HashMap::new();
    for mut ev in evs {
        let key = match &ev {
            Ev::Msg { conn, msg: Msg::Mv { .. } | Msg::MvCopy { .. }, .. } => Some((*conn, false)),
            Ev::Udp { conn, msg: Msg::Mv { .. }, .. } => Some((*conn, true)),
            // 移动反馈和位置先后无关
            Ev::Msg { msg: Msg::MvAck { .. }, .. } | Ev::Udp { msg: Msg::MvAck { .. }, .. } => {
                out.push(Some(ev));
                continue;
            }
            _ => None,
        };
        match key {
            Some(k) => {
                if let Some(i) = last.insert(k, out.len()) {
                    // 收到的时刻留最早那条的：反馈里「本机处理了多久」要算上它们排队的时间
                    if let (Some(Ev::Msg { at: old, .. } | Ev::Udp { at: old, .. }), Ev::Msg { at, .. } | Ev::Udp { at, .. }) = (out[i].take(), &mut ev) {
                        *at = old;
                    }
                }
            }
            None => last.clear(),
        }
        out.push(Some(ev));
    }
    out.into_iter().flatten().collect()
}

struct Up {
    conn: u64,
    seen: Alive,
    cipher: net::Cipher,
    udp: UdpSlot,
    mirror: MirrorSlot,
    sent: lane_impl::SentRef,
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
    /// 最近一次收到东西的时刻：收包任务直接记，主循环卡住也不耽误
    seen: Alive,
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
    /// 这条连接上键鼠消息用到哪了（次序、去重）
    ord: lane_impl::Order,
    /// 这条蓝牙接了哪条断掉的主连接的班：那条的次序。对方可能还没发现断了，副本还按旧连接发过来
    prev: Option<Box<lane_impl::Order>>,
    /// 发出去的移动和对方的反馈
    sent: lane_impl::SentRef,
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

/// 本机的鼠标（和跟着它的键盘）此刻在哪台：只有一个值，只经 [`Engine::set_focus`] 改，每次改都记下原因
enum Focus {
    Local,
    /// 交给了 peer；exit = 从本机哪里出去的（回来时落在这里），since = 交出的时刻，
    /// park = 交出后本机光标该停的位置（第一次自检时记下；离开这里 = 冻结失效、本机鼠标在本机动了）
    Remote { peer: String, exit: (i32, i32), since: Instant, park: Option<(i32, i32)> },
}

/// 一次键鼠归属的变化（status.handoffs、ultralinking.log 里看）
struct Hand {
    at: std::time::SystemTime,
    what: &'static str,
    to: Option<String>,
    why: &'static str,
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
    /// 本机 / 别的电脑每块屏的接口类型（读输入源的线程读到的；别的电脑发来的 Links）
    my_links: HashMap<String, crate::monitor::Link>,
    /// 各台电脑（本机也在里面）显示器关着 / 待机的屏 id：光标像拔掉一样跳过
    dark: HashMap<String, HashMap<String, bool>>,
    /// 上次请别的电脑看一眼显示器（Msg::Look）的时刻
    look_at: Option<Instant>,
    peer_links: HashMap<String, HashMap<String, crate::monitor::Link>>,
    /// 别的电脑接着但没启用的显示器（它们发来的 Msg::Idle）。掉线了也留着：显示器还接在那台上
    peer_idle: HashMap<String, Vec<String>>,
    /// 每块显示器切到本机用的输入编码（型号键 → 编码，本机读出来的，存 monitor-mine.json）
    my_inputs: HashMap<String, u16>,
    /// 别的电脑发来的同样的东西（Msg::MyInputs）：电脑 → 型号键 → 编码
    peer_inputs: HashMap<String, HashMap<String, u16>>,
    /// 本机当过共享屏的显示器（型号名 → 最后一次在本机系统里看到的时刻，毫秒）。存 monitor-seen.json。
    /// 显示器切到别的输入时，有的接口（DP）连这块屏都看不到：靠它记得这块屏也接在本机上（30 天没见过就忘）
    seen_mon: Mutex<HashMap<String, u64>>,
    /// 共享显示器：唯一判断「哪块屏在显示谁」的地方（shared.rs），和最近一次的结果
    shared_mon: Mutex<crate::shared::Tracker>,
    plan: Mutex<crate::shared::Plan>,
    /// 到时候再算一遍边和摘屏（等读显示器的结果）
    zones_recheck: Mutex<Option<Instant>>,
    /// 黑屏自动重新协商：归本机、刚启用的共享屏 → 到这个时刻看一次（每次启用只看一次）
    relink: Mutex<Relink>,
    /// 上次记进 display-log 的系统屏单
    hub_real: Vec<Display>,
    display_event_count: u64,
    /// 上次因为系统显示器通知（屏单没变）去读显示器输入源的时刻
    raw_kick_at: Option<Instant>,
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
    stuck: stuck_impl::Stuck,
    /// 本机键盘跟去了哪台（那台的人刚用它自己的鼠标点过；本机鼠标留在本机）
    kb_to: Option<String>,
    /// 只把键盘交给本机的电脑（它们的键打进本机；本机光标不归它们管），各自按着哪些键：
    /// 它走了只松开它自己按着的，正在这台上的鼠标那边按着的键不动
    kb_from: HashMap<String, HashSet<u16>>,
    /// Mac 键盘操作 Windows：⌘ 按下后还没配别的键（单按 ⌘ 松开 = 按一下 Win，开始菜单）
    cmd_tap: Option<u16>,
    /// 上次告诉别的电脑「这台刚点过」的时间：连点时不重复发
    click_said: Option<Instant>,
    /// 这次左键按着时已经查过「拖的不是文件」（拖窗口、选文字）：同一次按住不再查（每查一次卡主循环 250ms，还会挪动拖着的窗口）
    drag_none: bool,
    /// 最近的键鼠归属变化（鼠标交出 / 收回、键盘跟去 / 回来）
    hands: std::collections::VecDeque<Hand>,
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
    /// 自更新（update.rs）；别的电脑报来的版本；下次自动看 GitHub 的时间；新版已报过「起来了」
    updater: Arc<crate::update::Updater>,
    peer_build: HashMap<String, String>,
    update_next: Instant,
    update_healthy: bool,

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
    /// `ultralinking logs`：正在收的（请求号 → 还没回的电脑、已存的）
    logs: HashMap<u64, LogsRun>,
    /// 上一次查断线的时刻（隔太久 = 本机自己停过）
    beat: Instant,
    logs_seq: u64,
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
    follow: follow_impl::Follow,
    lane_logged: Option<Instant>,
    /// 上次回反馈时系统光标在哪
    lane_cursor: Option<(i32, i32)>,
    /// 拖放传文件
    files: files_impl::FilesState,
    /// 保持唤醒、一起锁屏
    power: power_impl::PowerState,
    skip: skip_impl::SkipState,
    mask: mask_impl::MaskState,
}

struct LogsRun {
    out: std::path::PathBuf,
    pending: HashSet<String>,
    got: Vec<serde_json::Value>,
    reply: tokio::sync::oneshot::Sender<serde_json::Value>,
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

/// 收到后积压超过这么久才轮到的按下、滚轮不再执行
const STALE_PRESS: Duration = Duration::from_secs(2);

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
    /// 点击、按键、滚轮、过边的副本（UDP / 蓝牙）比主连接先到
    pub copy_first: u64,
    /// 积压太久没执行的按下、滚轮
    pub stale_dropped: u64,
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
            if ms > 200.0 {
                log::warn!("引擎卡了 {ms:.0}ms：{what}");
            }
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


/// 排列里的共享屏归属（pinned / away）变了：记下是谁改的（local = 本机面板、命令行或本机认出的操作；否则是发来的那台的 id）。
/// 别的电脑认出操作改了归属，在本机只看到排列变了，不记这一行就查不出是哪台改的
fn log_layout_change(dir: &std::path::Path, old: &serde_json::Value, new: &serde_json::Value, by: &str, rev: u64) {
    let pick = |v: &serde_json::Value| (v.get("pinned").cloned().unwrap_or_default(), crate::geometry::away_list(v));
    let (op, oa) = pick(old);
    let (np, na) = pick(new);
    if op == np && oa == na {
        return;
    }
    log::info!("排列归属变了（{by}，rev {rev}）：pinned {np}，away {na:?}");
    display_log(dir, serde_json::json!({ "kind": "layout", "by": by, "rev": rev, "pinned": np, "away": na }));
}

/// 本机当过共享屏的显示器（monitor-seen.json）：型号名 → 最后看到的时刻。30 天没见过的不要
fn load_seen_monitors(dir: &std::path::Path) -> HashMap<String, u64> {
    let m: HashMap<String, u64> = crate::disk::read(&dir.join("monitor-seen.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let cut = now_ms().saturating_sub(SEEN_FOR_MS);
    m.into_iter().filter(|(_, t)| *t >= cut).collect()
}

/// 当过共享屏的显示器记多久（30 天）
const SEEN_FOR_MS: u64 = 30 * 24 * 3600 * 1000;

/// 屏幕变化记录（display-log.jsonl，在数据文件夹里，常开）：每次系统里的屏变了、本软件摘 / 接 / 启用屏、
/// 哪台电脑读出哪块显示器在显示谁，各记一行，带 UTC 毫秒时间。超过 1MB 换成 .old 再重写，最多占 2MB
fn display_log(dir: &std::path::Path, mut v: serde_json::Value) {
    v["t"] = serde_json::json!(now_ms());
    crate::disk::append_line(&dir.join("display-log.jsonl"), format!("{v}\n"), 1 << 20, &dir.join("display-log.old.jsonl"));
}

fn displays_brief(d: &[Display]) -> Vec<String> {
    d.iter().map(|d| format!("{} {} {}x{}@{},{}", d.id, d.name, d.width, d.height, d.x, d.y)).collect()
}

/// 存一份 JSON，写坏了还有上一份（见 [`crate::store::write_file`]）。排队写，主循环不等磁盘
fn write_atomic(path: &std::path::Path, data: &[u8]) {
    crate::disk::replace(path, data.to_vec());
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
        loop {
            match listener.accept().await {
                Ok((s, _)) => {
                    if accept_tx.send(Ev::Accepted(Wire::Tcp(s))).is_err() {
                        break;
                    }
                }
                // 一次接受失败（对方刚连上就断、句柄暂时用完）不能停：停了别的电脑就再也连不进来，直到重启软件
                Err(e) => {
                    log::warn!("接受连接出错，接着等：{e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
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
        crate::store::read_json(&cfg.dir.join("settings.json")).unwrap_or_default();
    let collab = settings.get("collab").and_then(|v| v.as_bool()).unwrap_or(false);
    let collab_rev = settings.get("collabRev").and_then(|v| v.as_u64()).unwrap_or(0);
    let read_json = |f: &str| crate::store::read_json::<serde_json::Value>(&cfg.dir.join(f));
    let prefs = read_json("prefs.json").filter(|v| v.is_object()).unwrap_or_else(|| serde_json::json!({}));
    let forgotten: HashMap<String, u64> = read_json("forgotten.json").and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
    let trusted = store.peers().into_iter().map(|p| (p.id.clone(), p)).collect();
    // 206 学的「切走就断开」的连接（不再用）
    let _ = std::fs::remove_file(cfg.dir.join("monitor-drops.json"));
    let shared_mon = crate::shared::Tracker::default();

    let shared = Arc::new(Mutex::new(Shared::default()));
    let mut injector = Injector::new(cfg.platform.clone());
    if let Some(r) = injector.use_held_file(cfg.dir.join("injected-held.json")) {
        log::warn!("上次退出时还替别的电脑按着键（鼠标键 {:#04b}，键盘 {:?}）：已补发松开", r.buttons, r.keys);
    }
    let (platform, control, control_home, dir, scr) = (cfg.platform.clone(), cfg.control, cfg.control_home, cfg.dir.clone(), cfg.screen.clone());
    let updater = {
        let tx = ev_tx.clone();
        crate::update::Updater::new(&cfg.dir, &cfg.build, Box::new(move || {
            let _ = tx.send(Ev::Cmd(Cmd::UpdateTick));
        }))
    };
    log::info!("版本 {}", cfg.build);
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
        my_links: HashMap::new(),
        dark: HashMap::new(),
        look_at: None,
        peer_links: crate::disk::read(&cfg.dir.join("peer-links.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<HashMap<String, HashMap<String, String>>>(&b).ok())
            .map(|v| v.into_iter().map(|(p, m)| (p, m.into_iter().filter_map(|(id, n)| Some((id, crate::monitor::link_from_name(&n)?))).collect())).collect())
            .unwrap_or_default(),
        peer_idle: HashMap::new(),
        my_inputs: crate::disk::read(&cfg.dir.join("monitor-mine.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default(),
        peer_inputs: HashMap::new(),
        seen_mon: Mutex::new(load_seen_monitors(&cfg.dir)),
        shared_mon: Mutex::new(shared_mon),
        plan: Mutex::default(),
        zones_recheck: Mutex::default(),
        relink: Mutex::new(Relink { ok: read_json("ddc-ok.json").and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default(), ..Default::default() }),
        hub_real: real0.clone(),
        display_event_count: 0,
        raw_kick_at: None,
        display_event_at: None,
        display_change: None,
        real: real0,
        displays_busy: false,
        displays_again: None,
        idle: Vec::new(),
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
        stuck: Default::default(),
        kb_to: None,
        kb_from: HashMap::new(),
        cmd_tap: None,
        click_said: None,
        drag_none: false,
        hands: Default::default(),
        drifts_seen: 0,
        pairing: None,
        clip: None,
        clip_known: HashMap::new(),
        clipst: Default::default(),
        epoch: Instant::now(),
        discovery: None,
        updater: updater.clone(),
        peer_build: HashMap::new(),
        // 开机 2 分钟后第一次看 GitHub（不和开机时的连接、显示器检测抢）
        update_next: Instant::now() + Duration::from_secs(120),
        update_healthy: false,
        streams: HashMap::new(),
        watching: HashMap::new(),
        view_ctl: None,
        view_armed: None,
        watched_names: Vec::new(),
        probe: None,
        logs: HashMap::new(),
        beat: Instant::now(),
        logs_seq: 0,
        udp: None,
        udp_tokens: Arc::default(),
        wifi: None,
        wifi_tried: false,
        loop_stats: LoopStats::default(),
        bt_race: true,
        follow: Default::default(),
        lane_logged: None,
        lane_cursor: None,
        files: files_impl::FilesState::new(&cfg.dir),
        power: Default::default(),
        mask: mask_impl::MaskState::new(&cfg),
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
                if matches!(msg, Msg::Mv { .. } | Msg::Ping { .. } | Msg::Pong { .. } | Msg::InCopy { .. } | Msg::MvAck { .. }) && fwd.send(Ev::Udp { conn, msg, at: Instant::now() }).is_err() {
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
    let h = Handle { tx: ev_tx, shared, platform, screen: scr, updater };
    if control {
        if let Err(e) = crate::control::serve(h.clone(), &dir, control_home).await {
            log::warn!("本机控制接口没起来：{e}");
        }
    }
    Ok(h)
}

/// 听到一个新的蓝牙地址时要不要马上重试。old：旧地址多久没听到了（没有就是 None）
fn retry_bt_now(old: Option<Duration>) -> bool {
    old.is_none_or(|t| t >= BT_GONE)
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
                    // 连续到达的事件一起处理完再更新快照
                    let mut batch = vec![ev];
                    loop {
                        while let Ok(ev) = rx.try_recv() {
                            batch.push(ev);
                        }
                        if batch.is_empty() {
                            break;
                        }
                        for ev in latest_moves(std::mem::take(&mut batch)) {
                            if matches!(ev, Ev::Cmd(Cmd::Shutdown)) {
                                self.shutdown();
                                return;
                            }
                            self.timed(ev);
                        }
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
                // 光标还没真到边上就已经「顶到边」= 路上卡了一下、积着的位移一次到齐。人还没看见光标过来，先别交出去
                let (sx, sy) = self.injector.system_cursor();
                let far = match push.side {
                    crate::geometry::Side::Left | crate::geometry::Side::Right => (sx - push.x).abs(),
                    _ => (sy - push.y).abs(),
                };
                if far as f64 > JUMP_PT * d.scale.max(0.1) && !self.in_gate.waiting() {
                    self.in_gate.landed(d, push.x, push.y, Instant::now());
                }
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
                    // 诊断：被控时从哪条边交回去、当时本机哪些屏算能用（12-18 ASUS→LexZeon 来回弹查不清就因为缺这行）
                    let usable: Vec<&str> = displays.iter().map(|d| d.id.as_str()).collect();
                    log::info!(
                        "被控顶到 {} 的{:?}边（{}, {}）→ {} 的 {}；能用的屏 {:?}，系统光标 {:?}，对齐 {} 次",
                        push.display,
                        push.side,
                        push.x,
                        push.y,
                        self.name_of(&l.dev),
                        l.display,
                        usable,
                        self.injector.system_cursor(),
                        self.injector.stats.resyncs
                    );
                    // 拖着文件出去：本机这边的拖放先安全结束，文件清单随后交给控制方
                    let carry = self.drag_leaving_here();
                    self.send(peer, Msg::Leave { dev: l.dev, display: l.display, x: l.x, y: l.y });
                    if let Some(offer) = carry {
                        self.send(peer, Msg::DragOut { offer });
                    }
                    // 在这台上复制的带走；人来之前就在的旧内容不带（刚从那边复制的可能还在路上，会被旧的盖掉）
                    self.clip_poll_leaving();
                }
                None => self.injector.stay(),
            }
        }
    }

    /// Mv：TCP、UDP 各到一份，只用序号更新的那份；丢了几个由累计值补上
    fn on_mv(&mut self, conn: u64, s: u32, x: f64, y: f64, path: MvPath) {
        let Some(c) = self.conns.get_mut(&conn) else { return };
        if s <= c.ord.mv.0 {
            return;
        }
        let (dx, dy) = (x - c.ord.mv.1, y - c.ord.mv.2);
        c.ord.mv = (s, x, y);
        let peer = c.peer.clone();
        match path {
            MvPath::Udp => self.loop_stats.udp_first += 1,
            MvPath::Tcp => self.loop_stats.tcp_first += 1,
            MvPath::Bt => self.loop_stats.bt_first += 1,
        }
        self.motion_in(&peer, dx as f32, dy as f32);
    }

    fn on_udp(&mut self, conn: u64, msg: Msg, at: Instant) {
        if self.lane_copy(conn, &msg, MvPath::Udp, at) {
            return;
        }
        let Some(c) = self.conns.get(&conn) else { return };
        if let (Msg::Mv { s, b, x, y }, true) = (&msg, c.version >= VERSION_LANE) {
            let m = Msg::MvCopy { k: c.ord.k, s: *s, b: *b, x: *x, y: *y };
            self.lane_copy(conn, &m, MvPath::Udp, at);
            return;
        }
        match msg {
            Msg::Mv { s, b, x, y } => {
                if self.sessions.get(&c.peer) != Some(&conn) {
                    return;
                }
                // 它前面的点击、按键还没从 TCP 到：先不用，等 TCP 那份（次序不能乱）
                if b > c.ord.applied {
                    if s > c.ord.mv.0 {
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
        // 测负载用的画面：长边最多 2560，横竖照那块屏自己的方向
        let first = watch.then(|| self.sessions.get(&peer).and_then(|c| self.conns.get(c)).and_then(|c| c.displays.first()).map(|d| (d.id.clone(), d.width, d.height))).flatten();
        let display = first.as_ref().map(|(id, _, _)| id.clone());
        if let Some((d, w, h)) = &first {
            if !self.watching.contains_key(&(peer.clone(), d.clone())) {
                let k = 2560.0 / (*w).max(*h).max(1) as f64;
                let (mw, mh) = if k < 1.0 { ((*w as f64 * k) as u32, (*h as f64 * k) as u32) } else { (*w, *h) };
                self.watch(peer.clone(), d.clone(), Want { max_w: mw.max(16), max_h: mh.max(16), fps: 30, region: None });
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

    fn logs_start(&mut self, since_ms: u64, out: std::path::PathBuf, reply: tokio::sync::oneshot::Sender<serde_json::Value>) {
        self.logs_seq += 1;
        let req = self.logs_seq;
        let mut got = Vec::new();
        let mut pending = HashSet::new();
        let peers: Vec<(String, u16)> = self.sessions.iter().filter_map(|(p, c)| self.conns.get(c).map(|c| (p.clone(), c.version))).collect();
        for (p, v) in peers {
            if v >= crate::proto::VERSION_LOGS {
                if self.send(&p, Msg::LogsReq { req, since_ms }) {
                    pending.insert(p);
                }
            } else {
                got.push(serde_json::json!({ "id": p, "name": self.name_of(&p), "ok": false, "error": "oldVersion" }));
            }
        }
        // 本机的也放到别的线程读和写（磁盘忙时要好几秒，键鼠不能等它）
        pending.insert(self.me.id.clone());
        let (dir, id, name, to, tx) = (self.cfg.dir.clone(), self.me.id.clone(), self.me.name.clone(), out.clone(), self.ev_tx.clone());
        std::thread::spawn(move || {
            let entry = Self::logs_entry(&to, &name, &id, &crate::logs::collect(&dir, since_ms));
            let _ = tx.send(Ev::Cmd(Cmd::LogsSaved { peer: id, req, entry }));
        });
        self.logs.insert(req, LogsRun { out, pending, got, reply });
        let tx = self.ev_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(15)).await;
            let _ = tx.send(Ev::Cmd(Cmd::LogsEnd(req)));
        });
        self.logs_check(req);
    }

    fn logs_entry(out: &std::path::Path, name: &str, id: &str, files: &[(String, String)]) -> serde_json::Value {
        match crate::logs::save(out, name, id, files) {
            Ok(saved) => serde_json::json!({ "id": id, "name": name, "ok": true, "files": saved, "bytes": files.iter().map(|(_, t)| t.len()).sum::<usize>() }),
            Err(e) => serde_json::json!({ "id": id, "name": name, "ok": false, "error": e.to_string() }),
        }
    }

    fn logs_got(&mut self, peer: &str, req: u64, files: Vec<(String, String)>) {
        let name = self.name_of(peer);
        let Some(r) = self.logs.get(&req).filter(|r| r.pending.contains(peer)) else { return };
        let (out, id, tx) = (r.out.clone(), peer.to_string(), self.ev_tx.clone());
        std::thread::spawn(move || {
            let entry = Self::logs_entry(&out, &name, &id, &files);
            let _ = tx.send(Ev::Cmd(Cmd::LogsSaved { peer: id, req, entry }));
        });
    }

    fn logs_saved(&mut self, peer: &str, req: u64, entry: serde_json::Value) {
        let Some(r) = self.logs.get_mut(&req) else { return };
        if r.pending.remove(peer) {
            r.got.push(entry);
            self.logs_check(req);
        }
    }

    fn logs_check(&mut self, req: u64) {
        if self.logs.get(&req).is_some_and(|r| r.pending.is_empty()) {
            self.logs_end(req);
        }
    }

    fn logs_end(&mut self, req: u64) {
        let Some(mut r) = self.logs.remove(&req) else { return };
        // 本机排在最前
        r.got.sort_by_key(|e| e["id"] != self.me.id.as_str());
        for p in r.pending.iter() {
            r.got.push(serde_json::json!({ "id": p, "name": self.name_of(p), "ok": false, "error": "timeout" }));
        }
        let _ = r.reply.send(serde_json::json!({ "ok": true, "out": r.out.to_string_lossy(), "computers": r.got }));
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
        self.mask_shutdown();
        self.release_local(None, "shutdown");
        if let Some(p) = self.set_controlled(None, "shutdown") {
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
            masked: self.mask_here(),
            perms: self.my_perms.clone(),
            elsewhere: Vec::new(),
            owners: HashMap::new(),
            why: HashMap::new(),
            dark: Vec::new(),
            hotkey: None,
            idle: self.idle_views(),
            known: {
                let mut v: Vec<String> = self.idle.iter().map(|m| m.name.clone()).chain(self.seen_names()).filter(|n| !self.me.displays.iter().any(|d| crate::geometry::same_monitor(&d.name, n))).collect();
                v.sort();
                v.dedup();
                v
            },
            absent: None,
            build: Some(self.cfg.build.clone()),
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
                masked: if c.is_some() { self.mask_peer(&p.id) } else { Vec::new() },
                last_seen: (c.is_none() && p.last_seen > 0).then_some(p.last_seen),
                perms: if c.is_some() { self.peer_perms.get(&p.id).cloned().unwrap_or_default() } else { Vec::new() },
                elsewhere: Vec::new(),
                owners: HashMap::new(),
                why: HashMap::new(),
            dark: Vec::new(),
                hotkey: None,
                idle: Vec::new(),
                known: self.peer_idle.get(&p.id).map(|v| v.iter().filter(|n| !p.displays.iter().any(|d| crate::geometry::same_monitor(&d.name, n))).cloned().collect()).unwrap_or_default(),
                absent: None,
                build: self.peer_build.get(&p.id).cloned(),
            });
        }
        let nums = self.numbers();
        let away = self.elsewhere();
        for d in devices.iter_mut() {
            d.hotkey = nums.iter().find(|(_, id)| *id == d.id).map(|(n, _)| *n);
            d.absent = self.absent(&d.id).filter(|&w| w != "offline");
            let prefix = format!("{}/", d.id);
            d.elsewhere = d.displays.iter().filter(|s| away.contains(&format!("{prefix}{}", s.id))).map(|s| s.id.clone()).collect();
            let plan = self.plan.lock().unwrap();
            d.owners = d.displays.iter().filter_map(|s| Some((s.id.clone(), plan.monitor_of(&d.id, &s.id)?.owner.dev()?.to_string()))).collect();
            d.why = d.displays.iter().filter_map(|s| Some((s.id.clone(), plan.monitor_of(&d.id, &s.id)?.why.to_string()))).collect();
            d.dark = d.displays.iter().filter(|s| self.is_dark(&plan, &d.id, &s.id)).map(|s| s.id.clone()).collect();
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
            stuck_buttons: self.stuck.told.clone(),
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
            feedback: self.lane_status(),
            power: self.power_status(),
            skip: self.skip_status(),
            wifi_low_latency: self.wifi.as_ref().map(|w| w.interfaces),
            drag: self.files.trace.iter().cloned().collect(),
            monitors: Some(self.monitors_status()),
            handoffs: self.hands_json(),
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
            Ev::Msg { conn, msg, at } => self.on_msg(conn, msg, at),
            Ev::Udp { conn, msg, at } => self.on_udp(conn, msg, at),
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
            Ev::DragEnded { id, turn, dropped } => self.on_drag_ended(id, turn, dropped),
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
            Ev::ClipHave { id, have } => self.on_clip_have(id, have),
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
                        _ => {
                            // 刚出现，或者换了蓝牙地址：之前连不上攒下的等待作废，马上再试。
                            // 旧地址刚刚还听得到就不算换（两个地址轮流出现时，不然会一直重试）
                            if retry_bt_now(f.bt.as_ref().map(|(_, _, last)| last.elapsed())) {
                                self.alt_try.remove(&id);
                            }
                            now
                        }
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

    /// 主连接断了、换到另一条路：断掉的那条上可能正好丢了「松开」。键鼠（或只是键盘）在那台时，本机此刻没按着的
    /// 鼠标键和 Ctrl/Shift/Alt/⌘ 都再发一次松开（对方没按着的会忽略），不然那台会一直以为键按着、点不动或一直带着 Ctrl
    fn resend_button_ups(&mut self, peer: &str) {
        let mouse = matches!(&self.focus, Focus::Remote { peer: p, .. } if p == peer);
        if mouse {
            let held = self.hub.buttons_held();
            for b in 0..5u8 {
                if !held.contains(&b) {
                    self.send(peer, Msg::Button { b, down: false });
                }
            }
        }
        if mouse || self.kb_to.as_deref() == Some(peer) {
            for hid in keymap::L_CTRL..=keymap::R_GUI {
                if !self.hub.key_down(hid) {
                    self.send(peer, Msg::Key { hid, down: false });
                }
            }
        }
    }

    fn close(&mut self, conn: u64) {
        if let Some(mut c) = self.conns.remove(&conn) {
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
                    if let Some(a) = self.conns.get_mut(&alt) {
                        a.prev = Some(Box::new(std::mem::take(&mut c.ord)));
                    }
                    let via = self.conns[&alt].via;
                    log::info!("{} 换到{}", self.name_of(&c.peer), if via.is_bluetooth() { "蓝牙" } else { "局域网" });
                    if via.is_bluetooth() {
                        self.went_bluetooth(&c.peer);
                    }
                    self.alt_try.insert(c.peer.clone(), (Instant::now() + Duration::from_secs(1), Duration::from_secs(2)));
                    self.resend_button_ups(&c.peer);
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

    /// 不再信任这台电脑：两条路都断。先丢备用的，不然 close 会让备用顶上来，忘掉的电脑照样连着、照样能操控本机
    fn drop_peer(&mut self, peer: &str) {
        if let Some(sb) = self.standby.remove(peer) {
            self.conns.remove(&sb);
        }
        if let Some(c) = self.sessions.get(peer).copied() {
            self.close(c);
        }
    }

    fn lost_peer(&mut self, peer: &str) {
        if self.dark.remove(peer).is_some_and(|d| !d.is_empty()) {
            self.refresh_zones();
        }
        self.power_lost(peer);
        self.mask_lost(peer);
        self.skip_lost(peer);
        self.drop_kb_from(peer);
        if self.kb_to.as_deref() == Some(peer) {
            self.set_kb(None, "peerLost");
            self.hub.set_kb_follow(false);
            self.notify(Notice::Keyboard { dev: None, name: None });
        }
        if let Focus::Remote { peer: p, exit, .. } = &self.focus {
            if p == peer {
                let exit = *exit;
                self.release_local(Some(exit), "peerLost");
            }
        }
        if self.controlled_by.as_deref() == Some(peer) {
            self.drag_abort(crate::files::State::Failed, "offline");
            self.injector.release_all();
            self.set_controlled(None, "peerLost");
            self.notify(Notice::ControlledBy { dev: None, name: None });
        }
        self.streams.retain(|(v, _), _| v != peer);
        self.refresh_watched();
        if self.view_ctl.as_deref() == Some(peer) {
            self.view_ctl = None;
            self.hub.set_esc_watch(false);
            self.notify(Notice::ViewEnded { dev: peer.into(), reason: "offline".into() });
        }
        self.files_lost_peer(peer);
        self.agent_lost_peer(peer);
        self.next_try.insert(peer.into(), (Instant::now(), Duration::from_millis(250)));
        self.refresh_zones();
        self.notify(Notice::Devices);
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
        // 自更新：每 5 秒看一眼（报「起来了」、该不该看 GitHub、下好的能不能装）
        if n.is_multiple_of(20) {
            self.update_tick();
            self.files_tick();
        }
        let now = Instant::now();
        if n.is_multiple_of(4) {
            self.stuck_tick();
        }
        let t = Instant::now();
        self.agent_tick();
        self.clip_tick();
        self.loop_stats.record("tick.agent", t);
        self.check_handoff();
        self.follow_tick();
        self.files_sync_trusted();
        // 断线检测和测延迟
        if n.is_multiple_of(4) {
            let t = self.epoch.elapsed().as_micros() as u64;
            // 本机整个停过（睡眠、忙到收包也轮不到）：刚醒这会儿没收到东西不怪对方，重新算
            if self.beat.elapsed() > Duration::from_secs(2) {
                for c in self.conns.values() {
                    c.seen.mark();
                }
            }
            self.beat = Instant::now();
            // 配对用的连接不算：在等人去看码、输码，几秒没消息很正常（它有自己的时限 PAIR_TTL）
            let dead: Vec<u64> = self.conns.iter().filter(|(_, c)| !c.pair && c.seen.quiet() > DEAD_AFTER).map(|(&id, _)| id).collect();
            for id in dead {
                log::info!("连接 {id} 超时");
                self.close(id);
            }
            for (&cid, c) in &self.conns {
                // 配对连接也发：旧版本的对方 3.5 秒收不到东西就会把它关掉
                if c.pair || self.sessions.get(&c.peer) == Some(&cid) || self.standby.get(&c.peer) == Some(&cid) {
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
                    self.alt_try.insert(id.clone(), (now + backoff, (backoff * 2).min(Duration::from_secs(120))));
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
        self.relink_due(now);
        self.update_my_inputs();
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
                self.release_local(None, "permissionLost");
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
            Cmd::Logs { since_ms, out, reply } => self.logs_start(since_ms, out, reply),
            Cmd::LogsEnd(req) => self.logs_end(req),
            Cmd::LogsSaved { peer, req, entry } => self.logs_saved(&peer, req, entry),
            Cmd::LogsSend { peer, req, files } => {
                self.send(&peer, Msg::Logs { req, files });
            }
            Cmd::UpdateTick => {
                self.notify(Notice::Update);
                self.update_tick();
            }
            Cmd::Lock(on) => self.set_lock(on.unwrap_or(!self.locked)),
            Cmd::ReleaseStuck(tx) => {
                let _ = tx.send(self.release_stuck("asked"));
            }
            Cmd::DwellCheck => self.dwell_check(),
            Cmd::SkipTick => self.skip_tick(),
            Cmd::LocalPref(key, value) => self.notify(Notice::LocalPref { key, value }),
            Cmd::TestBtDial(s, peer) => self.spawn_conn(Some(Wire::Bluetooth(s)), None, true, Some(peer), false),
            Cmd::TestDropMain(peer) => {
                if let Some(c) = self.sessions.get(&peer).copied() {
                    self.close(c);
                }
            }
            Cmd::LaneAck(t) => self.lane_ack_due(t),
            Cmd::TestStall(d) => std::thread::sleep(d),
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
                if self.prefs.get(&k) != Some(&v) {
                    log::info!("设置在本机改了：{k}={v}");
                }
                let rev = now_ms().max(self.prefs.get("rev").and_then(|r| r.as_u64()).unwrap_or(0) + 1);
                if let Some(o) = self.prefs.as_object_mut() {
                    o.insert(k, v);
                    o.insert("rev".into(), rev.into());
                }
                self.save_prefs();
                self.apply_switch();
                // 显示器只读 / 读写变了：马上照新模式重算（改回读写就照现在的归属摘接）
                self.refresh_zones();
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
                let old = std::mem::replace(&mut self.layout, v);
                log_layout_change(&self.cfg.dir, &old, &self.layout, "local", self.rev);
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
                    self.drop_peer(&id);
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
            Cmd::Dark(d) => {
                let me = self.me.id.clone();
                self.on_dark(me, d);
            }
            Cmd::Looked => self.on_looked(),
            Cmd::SwitchedHere(id) => self.relink_switched(&id),
            Cmd::RelinkNow(id) => self.relink_now(&id),
            Cmd::RefreshMonitors => {
                for &cid in self.sessions.values() {
                    if let Some(c) = self.conns.get(&cid).filter(|c| c.version >= crate::proto::VERSION_REFRESH) {
                        let _ = c.tx.send(Msg::RefreshMonitors);
                    }
                }
                self.refresh_monitors("local");
            }
            Cmd::Mask(dev, display, on) => self.mask_cmd(&dev, display, on),
            Cmd::Unmask => self.unmask_all("local"),
            Cmd::MaskFailed(why) => self.mask_failed(why),
            Cmd::DisplaysChanged => self.on_displays_changed(),
            Cmd::DisplaysRead(real, by, ms, idle) => self.on_displays_read(real, by, ms, idle),
            Cmd::EnableIdle(only) => {
                if !self.monitor_write() {
                    log::info!("显示器操控是只读：不启用屏");
                    let _ = self.ev_tx.send(Ev::Cmd(Cmd::EnableIdleDone(Err("readOnly".into()))));
                    return;
                }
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
            Cmd::EnableIdleDone(r) => {
                if let Err(e) = &r {
                    log::warn!("启用显示器失败：{e}");
                }
                self.notify(Notice::IdleEnabled { ok: r.is_ok() });
                self.refresh_displays_from("event");
            }
            Cmd::KeptOn => self.notify(Notice::ParkFailed),
            Cmd::ProbeSwitched { owner, name } => {
                if self.sessions.get(&owner).and_then(|c| self.conns.get(c)).is_some_and(|c| c.version >= crate::proto::VERSION_WAKE_NOW) {
                    self.send(&owner, Msg::WakeNow(name));
                }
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
                self.release_local(None, "releaseCmd");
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
                self.drop_peer(&id);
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
        // 关协同的那一刻按键状态也记下：本机记着按着的鼠标键、替别的电脑代按着的（查「关了以后点不动」用）
        log::info!(
            "协同模式{}（{}）；本机记着按着的鼠标键 {:?}，代按着的 {:?}",
            if on { "打开" } else { "关闭" },
            if prompt { "在本机改的" } else { "别的电脑同步过来" },
            self.hub.buttons_held(),
            self.injector.buttons_held()
        );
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
            self.release_local(None, "collabOff");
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
            if let Some(p) = self.set_controlled(None, "collabOff") {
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
        let tag_hh = up.hh.clone();
        let conn = Conn {
            peer: peer.clone(),
            tx: up.tx,
            task,
            dialed: up.dialed,
            pair: up.pair,
            seen: up.seen,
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
            ord: lane_impl::Order::new(&tag_hh),
            prev: None,
            sent: up.sent,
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
        if conn.version >= crate::proto::VERSION_IDLE {
            let _ = conn.tx.send(self.idle_msg());
        }
        if conn.version >= crate::proto::VERSION_MASK {
            let _ = conn.tx.send(self.masked(""));
        }
        if conn.version >= crate::proto::VERSION_BUILD {
            let _ = conn.tx.send(Msg::Build(self.cfg.build.clone()));
        }
        if conn.version >= crate::proto::VERSION_INPUTS && !self.my_inputs.is_empty() {
            let _ = conn.tx.send(self.my_inputs_msg());
        }
        if conn.version >= crate::proto::VERSION_DARK_WHY {
            if let Some(d) = self.dark.get(&self.me.id).filter(|d| !d.is_empty()) {
                let _ = conn.tx.send(displays_impl::dark_msg(d));
            }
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
    fn on_msg(&mut self, conn: u64, msg: Msg, at: Instant) {
        let Some(c) = self.conns.get_mut(&conn) else { return };
        let peer = c.peer.clone();
        // 次序只数会和鼠标位移抢先后的消息。版本 12 起心跳（Ping/Pong）不算：Wi-Fi 卡住时心跳到不了，
        // 不该把 UDP / 蓝牙先到的位移一直扣着
        let beat = c.version >= VERSION_RACE && matches!(msg, Msg::Ping { .. } | Msg::Pong { .. });
        let lane = c.version >= VERSION_LANE;
        if !lane && !matches!(msg, Msg::Mv { .. } | Msg::MvAlt { .. }) && !beat {
            c.ord.applied = c.ord.applied.wrapping_add(1);
        }
        if c.pair {
            return self.pair_msg(conn, msg);
        }
        if lane && self.lane_copy(conn, &msg, MvPath::Bt, at) {
            return;
        }
        let Some(c) = self.conns.get_mut(&conn) else { return };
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
                if s <= m.ord.mv.0 {
                    self.loop_stats.bt_late += 1;
                    return;
                }
                if b > m.ord.applied {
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
        let main_quiet = self.sessions.get(&peer).and_then(|m| self.conns.get(m)).is_none_or(|m| m.seen.quiet() > Duration::from_secs(1));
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
        // 对方是新版：主连接和热备用上直接来的键鼠消息都按各自连接的次序用（换路那一瞬间两边看法不一致也不丢）
        if lane {
            if self.sessions.get(&peer) == Some(&conn) || (self.standby.get(&peer) == Some(&conn) && (matches!(msg, Msg::Mv { .. }) || lane_impl::ordered(&msg))) {
                self.lane_direct(conn, msg, at);
            }
            return;
        }
        if self.sessions.get(&peer) != Some(&conn) {
            // 换路的那一瞬间，对方还在把这条当主连接发鼠标位移：按这条连接自己的序号用上（只有这一份，不会重复），
            // 不然这几下移动就丢了，光标会差几个像素
            if let (Msg::Mv { s, x, y, .. }, true) = (&msg, self.standby.get(&peer) == Some(&conn)) {
                self.on_mv(conn, *s, *x, *y, MvPath::Tcp);
            }
            return;
        }
        self.apply(conn, peer, msg, at);
    }

    /// 主连接上的一条消息，次序和去重都过了：照做
    fn apply(&mut self, conn: u64, peer: String, msg: Msg, at: Instant) {
        // 这台忙得很久才轮到处理：人早就以为没点上了（控制方可能已经收回键鼠），旧的按下、滚轮不再做；松开照做
        if at.elapsed() > STALE_PRESS && matches!(msg, Msg::Button { down: true, .. } | Msg::Key { down: true, .. } | Msg::Wheel { .. }) {
            self.loop_stats.stale_dropped += 1;
            return;
        }
        match msg {
            Msg::Ping { .. } | Msg::Pong { .. } | Msg::UdpHello { .. } | Msg::MvAlt { .. } | Msg::MvCopy { .. } | Msg::InCopy { .. } | Msg::MvAck { .. } | Msg::Nop { .. } => {}
            Msg::Prefs { rev, json } => {
                let mine = self.prefs.get("rev").and_then(|r| r.as_u64()).unwrap_or(0);
                if rev > mine {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&json) {
                        if v.is_object() {
                            // 哪几项设置被别的电脑改了（查「为什么变成只读」之类）
                            let changed: Vec<String> = v
                                .as_object()
                                .map(|o| o.iter().filter(|(k, val)| *k != "rev" && self.prefs.get(*k) != Some(*val)).map(|(k, val)| format!("{k}={val}")).collect())
                                .unwrap_or_default();
                            if !changed.is_empty() {
                                log::info!("设置跟着 {} 改了：{}", self.name_of(&peer), changed.join("，"));
                            }
                            self.prefs = v;
                            self.save_prefs();
                            self.apply_switch();
                            self.refresh_zones();
                            self.publish();
                            self.notify(Notice::Prefs);
                        }
                    }
                }
            }
            Msg::Peers { peers, forgotten } => self.on_peers(&peer, peers, forgotten),
            Msg::Links(l) => {
                let m: HashMap<String, crate::monitor::Link> = l.into_iter().filter_map(|(id, n)| Some((id, crate::monitor::link_from_name(&n)?))).collect();
                if self.peer_links.insert(peer.clone(), m).as_ref() != self.peer_links.get(&peer) {
                    // 记下来：那台不在线时，显示器照样可能停在它那一路，判断本机这份要算上它（12-20 LexZeon）
                    let v: HashMap<&String, HashMap<&String, &str>> =
                        self.peer_links.iter().map(|(p, m)| (p, m.iter().map(|(id, l)| (id, crate::monitor::link_name(*l))).collect())).collect();
                    if let Ok(b) = serde_json::to_vec(&v) {
                        write_atomic(&self.cfg.dir.join("peer-links.json"), &b);
                    }
                }
                self.refresh_shared_links();
                self.refresh_zones();
            }
            // 版本 18 不分原因：只当它自己那份
            Msg::Dark(d) => self.on_dark(peer.clone(), d.into_iter().map(|i| (i, false)).collect()),
            Msg::DarkWhy(d) => self.on_dark(peer.clone(), d.into_iter().collect()),
            Msg::Idle(mut v) => {
                v.sort();
                v.dedup();
                if self.peer_idle.get(&peer) != Some(&v) {
                    log::info!("{} 接着但没启用的显示器：{v:?}", self.name_of(&peer));
                    if v.is_empty() {
                        self.peer_idle.remove(&peer);
                    } else {
                        self.peer_idle.insert(peer.clone(), v);
                    }
                    self.refresh_shared_links();
                    self.refresh_zones();
                    self.notify(Notice::Devices);
                }
            }
            Msg::MyInputs(v) => {
                let m: HashMap<String, u16> = v.into_iter().map(|(n, c)| (monitor_key(&n), c)).collect();
                if self.peer_inputs.get(&peer) != Some(&m) {
                    log::info!("{} 的显示器输入编码：{m:?}", self.name_of(&peer));
                    self.parked.probe.known.lock().unwrap().insert(peer.clone(), m.keys().cloned().collect());
                    self.peer_inputs.insert(peer.clone(), m);
                    self.refresh_zones();
                }
            }
            Msg::LogsReq { req, since_ms } => {
                let dir = self.cfg.dir.clone();
                let tx = self.ev_tx.clone();
                let p = peer.clone();
                // 读文件放到别的线程，主循环不等磁盘
                std::thread::spawn(move || {
                    let files = crate::logs::collect(&dir, since_ms);
                    let _ = tx.send(Ev::Cmd(Cmd::LogsSend { peer: p, req, files }));
                });
            }
            Msg::Logs { req, files } => self.logs_got(&peer, req, files),
            Msg::RefreshMonitors => {
                let by = self.name_of(&peer);
                self.refresh_monitors(&by);
            }
            Msg::Mask { display, on } => self.mask_msg(&peer, display, on),
            Msg::Masked { displays, why } => self.masked_msg(peer, displays, why),
            Msg::Build(tag) => {
                if self.peer_build.get(&peer) != Some(&tag) {
                    log::info!("{} 运行的版本：{tag}", self.name_of(&peer));
                    self.peer_build.insert(peer.clone(), tag);
                    self.notify(Notice::Devices);
                    self.update_tick();
                }
            }
            Msg::WakeNow(name) => {
                log::info!("{} 把 {name} 切到了可能是本机的那一路：再启用一次", self.name_of(&peer));
                self.shared_mon.lock().unwrap().unwake(std::slice::from_ref(&name));
                self.refresh_displays_from("event");
                self.refresh_zones();
            }
            Msg::Look => self.on_look(),
            Msg::Showing { here, away } => {
                // 版本 17 以前的电脑只按接口类型判断「在显示我」，不知道别的电脑也用同类接口接着同一块屏（12-15 LexZeon 把
                // 正在显示 Mac 的 ASUS 判成在显示自己）：它的「在显示我」不作数，「不在显示我」照常（接口类型不同是确证）
                let old = self.sessions.get(&peer).and_then(|cid| self.conns.get(cid)).is_some_and(|c| c.version < crate::proto::VERSION_LINKS);
                let here = if old { Vec::new() } else { here };
                self.on_showing(peer.clone(), crate::monitor::Report { here: here.into_iter().collect(), away: away.into_iter().collect() })
            }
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
                        log_layout_change(&self.cfg.dir, &old, &self.layout, &peer, rev);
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
                    // 别的电脑的屏变了（常常是共享显示器切了输入、那边信号断了 / 来了）：本机也马上读一遍输入源
                    self.kick_monitor_watch();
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
                self.clip_known.insert(peer.clone(), text_hash(&text));
                if let Some(c) = &self.clip {
                    let _ = c.send(ClipReq::Set(text));
                }
                self.clip_onward(&peer);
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
                    // 人刚离开本机（热键跳走、急停、收回）：最后看一眼剪贴板，刚复制的也带走
                    self.clip_poll_leaving();
                    self.drag_abort(crate::files::State::Cancelled, "");
                    self.injector.release_all();
                    self.set_controlled(None, "release");
                    log::info!("{peer} 不再控制本机");
                    self.notify(Notice::ControlledBy { dev: None, name: None });
                }
            }
            // —— 控制方 ——
            Msg::Leave { dev, display, x, y } => {
                let Focus::Remote { peer: cur, exit, .. } = &self.focus else { return };
                if *cur != peer || self.locked {
                    return; // 锁着：老版本的对方不认 Lock，光标照样推出来，这里不接
                }
                let exit = *exit;
                if dev == self.me.id {
                    self.release_local(Some((x, y)), "cameBack");
                } else if self.sessions.contains_key(&dev) {
                    self.send(&peer, Msg::Release);
                    self.enter_remote(dev, display, x, y, exit, "passedOn");
                }
            }
            Msg::Reject => {
                self.agent_rejected(&peer);
                if self.view_ctl.as_deref() == Some(&peer) {
                    self.view_ctl = None;
                    self.hub.set_esc_watch(false);
                    self.notify(Notice::ViewEnded { dev: peer.clone(), reason: "collabOff".into() });
                }
                if let Focus::Remote { peer: cur, exit, .. } = &self.focus {
                    if *cur == peer {
                        let exit = *exit;
                        self.set_focus(Focus::Local, "rejected");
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
                self.release_local(None, "viewStarted");
                if self.send(&dev, Msg::Enter { display, x, y }) {
                    // 剪贴板跟过去（和推边过去一样）
                    if let Some(c) = &self.clip {
                        let _ = c.send(ClipReq::Read { peer: dev.clone() });
                    }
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
    let sent: lane_impl::SentRef = Arc::default();
    let mut lane = matches!(their, Msg::Hello { version, .. } if version >= VERSION_LANE).then(|| lane_impl::Stamper {
        k: lane_impl::tag(&link.handshake_hash),
        udp: udp.clone(),
        mirror: mirror.clone(),
        sent: sent.clone(),
        ord: 0,
        clips: 0,
        seq: 0,
        cum: (0.0, 0.0),
    });
    let laned = lane.is_some();
    // 发送：把排着队的消息合成一次写入。
    // 对方认 Mv 时把鼠标位移改成累计位置，局域网上同时从 UDP 发一份（TCP 遇到丢包要等重传，UDP 不等）
    tokio::spawn(async move {
        let (mut ord, mut seq, mut cum) = (0u32, 0u32, (0f64, 0f64));
        let mut stamp = |m: Msg| -> Msg {
            if let Some(l) = &mut lane {
                return l.stamp(m);
            }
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
                    (Some(last @ Msg::MvCopy { .. }), m @ Msg::MvCopy { .. }) => *last = m,
                    (Some(last @ Msg::MvAck { .. }), m @ Msg::MvAck { .. }) => *last = m,
                    (Some(Msg::Motion { dx, dy }), Msg::Motion { dx: x, dy: y }) => {
                        *dx += x;
                        *dy += y;
                    }
                    (_, m) => batch.push(m),
                }
            }
            let alt = batch.iter().any(|m| matches!(m, Msg::MvAlt { .. } | Msg::MvCopy { .. }));
            for m in batch.drain(..) {
                match w.queue(&m) {
                    Ok(()) => {}
                    // 只丢这一条，连接不断。发一条对方会忽略的顶替它：两边数的消息数要一致，不然 UDP 先到的位移会一直被扣着
                    Err(e) if e == net::TOO_BIG => {
                        log::warn!("有一条消息超过上限，没发");
                        let _ = w.queue(&if laned { Msg::Nop { clip: lane_impl::clip(&m) } } else { Msg::FileErr { reason: "tooBig".into() } });
                    }
                    Err(_) => break 'run,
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
    let seen = Alive::new();
    // 弱引用：主循环丢掉这条连接时发送任务照样能结束
    let pong = tx.downgrade();
    let up = Up { conn: id, seen: seen.clone(), cipher: link.cipher, udp, mirror, sent, public: link.remote_static, hh: link.handshake_hash, hello: their, tx, dialed: initiator, via: link.via, pair: pair || their_pair };
    if ev.send(Ev::Up(Box::new(up))).is_err() {
        return;
    }
    loop {
        match r.recv().await {
            Ok(msg) => {
                seen.mark();
                // 心跳在这里直接回，不经过主循环：对方问的是路通不通。
                // 老版本把心跳也算进消息次序，仍交给主循环
                if let (Msg::Ping { t }, true) = (&msg, beats_unordered) {
                    if let Some(tx) = pong.upgrade() {
                        let _ = tx.send(Msg::Pong { t: *t });
                    }
                    continue;
                }
                if ev.send(Ev::Msg { conn: id, msg, at: Instant::now() }).is_err() {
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

#[cfg(test)]
mod backlog_tests {
    use super::*;

    #[test]
    fn a_backlog_of_moves_becomes_one_but_never_jumps_over_a_click() {
        let mv = |s: u32| Msg::Mv { s, b: 0, x: s as f64, y: 0.0 };
        let mut evs = Vec::new();
        for s in 1..=500 {
            evs.push(Ev::Udp { conn: 1, msg: mv(s), at: Instant::now() });
            evs.push(Ev::Msg { conn: 1, msg: mv(s), at: Instant::now() });
        }
        evs.push(Ev::Msg { conn: 1, msg: Msg::Button { b: 0, down: true }, at: Instant::now() });
        for s in 501..=900 {
            evs.push(Ev::Msg { conn: 1, msg: mv(s), at: Instant::now() });
            evs.push(Ev::Msg { conn: 2, msg: mv(s), at: Instant::now() });
        }
        let got: Vec<String> = latest_moves(evs)
            .iter()
            .map(|e| match e {
                Ev::Udp { conn, msg: Msg::Mv { s, .. }, .. } => format!("u{conn}:{s}"),
                Ev::Msg { conn, msg: Msg::Mv { s, .. }, .. } => format!("t{conn}:{s}"),
                _ => "click".into(),
            })
            .collect();
        assert_eq!(got, ["u1:500", "t1:500", "click", "t1:900", "t2:900"]);
    }
}

#[cfg(test)]
mod bt_retry_tests {
    use super::*;

    #[test]
    fn two_addresses_taking_turns_do_not_reset_the_wait() {
        assert!(retry_bt_now(None), "刚出现：马上试");
        assert!(!retry_bt_now(Some(Duration::from_millis(500))), "两个地址轮流出现：照旧等");
        assert!(retry_bt_now(Some(Duration::from_secs(12))), "旧地址早没了：真换了，马上试");
    }
}
