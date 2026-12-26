//! 两台电脑之间的消息。全部走同一条加密连接，按顺序到达。

use crate::geometry::Display;
use crate::screen::Want;
use serde::{Deserialize, Serialize};

/// 2：加了看屏（Watch/Frame…）。只给版本 ≥ 2 的电脑发看屏消息
pub const VERSION: u16 = 27;
pub const VERSION_WATCH: u16 = 2;
/// 从这一版起互相同步权限状态、可以请对方弹授权框
pub const VERSION_PERMS: u16 = 3;
/// 从这一版起协同开关在所有电脑间同步
pub const VERSION_COLLAB: u16 = 4;
/// 从这一版起 AI 助手可以经由别的电脑操作这台：读剪贴板、粘贴文字、「AI 正在操作」提示和对方的急停
pub const VERSION_AGENT: u16 = 5;
/// 从这一版起认 AsciiInput（AI 逐键打字时把输入法临时切到英文）
pub const VERSION_ASCII: u16 = 6;
/// 从这一版起认 PointerHere（键盘跟着最后点击的那台电脑走）
pub const VERSION_KB_FOLLOW: u16 = 7;
/// 从这一版起鼠标位移改发 Mv（累计位置，局域网上同时走 TCP 和 UDP，谁先到用谁）
pub const VERSION_UDP: u16 = 8;
/// 从这一版起能拖放传文件（DragIn / DropAt，另开一条加密数据连接取文件）
pub const VERSION_FILES: u16 = 9;
/// 显示器此刻在显示谁（Msg::Showing）
pub const VERSION_SHOWING: u16 = 10;
/// 从这一版起只交键盘用 KeyboardHere / KeyboardGone（不再借 EnterHere，不会把正在这台上的别的鼠标挤走）
pub const VERSION_KB_ONLY: u16 = 11;
/// 从这一版起认 Switch（找光标、锁住光标）
pub const VERSION_SWITCH: u16 = 14;
/// 从这一版起认 MvAlt（局域网为主时，鼠标位移同时从蓝牙热备用发一份，谁先到用谁）
pub const VERSION_RACE: u16 = 12;
/// 从这一版起剪贴板带图片、HTML/RTF、复制的文件（Msg::Clip），能请别的电脑截屏放进本机剪贴板
pub const VERSION_CLIP: u16 = 13;
/// 从这一版起认 Power：有人在用别的电脑时这台保持唤醒、一起锁屏（13、14 是剪贴板和热键切机的）
pub const VERSION_POWER: u16 = 15;
/// 从这一版起认 Presence：锁屏、睡眠、没法被操控的电脑告诉别人，光标像拔掉一块显示器那样跳过它
pub const VERSION_PRESENCE: u16 = 16;
/// 从这一版起发 Links：本机每块屏用什么接口接的（hdmi/dp/dvi/vga）。同一块显示器接在几台电脑上时，
/// 几台用同一种接口就分不清输入源编码指的是谁，只按接口类型不能下结论
pub const VERSION_LINKS: u16 = 17;
/// 从这一版起认 Dark（本机哪些屏的显示器关着 / 待机：光标像拔掉一样跳过）和 Look（人刚回到键鼠前：各台看一眼显示器）
pub const VERSION_DARK: u16 = 18;
/// 从这一版起发 DarkWhy（带原因：显示器读出电源关着 = 整块显示器关了；只是本机这一路不回话 = 只算本机这份）。
/// 版本 18 的 Dark 不分原因，收到只当本机那份
pub const VERSION_DARK_WHY: u16 = 19;
/// 从这一版起发 Idle：本机接着但没启用的显示器（型号名）。别的电脑才知道同一块显示器也接在这台上，
/// 把它当共享屏（面板能选「仅这台」，归属判断算上这一份）
pub const VERSION_IDLE: u16 = 20;
/// 从这一版起点击、按键、滚轮、过边也从 UDP 和蓝牙热备用各抄一份（InCopy），注入后回移动反馈（MvAck）
pub const VERSION_LANE: u16 = 26;
/// 起：Msg::MyInputs（每块显示器切到本机用哪个输入编码）
pub const VERSION_INPUTS: u16 = 21;
/// 起：Msg::WakeNow（显示器刚被切到你那一路，再启用一次试试）
pub const VERSION_WAKE_NOW: u16 = 22;
/// 起：Msg::LogsReq / Msg::Logs（ultralinking logs 把各台的日志拉到一处）
pub const VERSION_LOGS: u16 = 23;
/// 起：Msg::Build（本机运行的发布版本，别的电脑据此跟着自动更新，见 update.rs）
pub const VERSION_BUILD: u16 = 24;
/// 起：Msg::RefreshMonitors（面板「刷新显示器」：各台按归属把自己的共享屏切过来、降分辨率再拉回）
pub const VERSION_REFRESH: u16 = 25;
/// 起：Msg::Mask / Msg::Masked（显示器遮罩，见 engine_mask.rs）
pub const VERSION_MASK: u16 = 27;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum Msg {
    /// 连接建立后双方各发一次
    Hello { id: String, name: String, os: String, displays: Vec<Display>, version: u16, pair: bool },

    // —— 配对（只在 pair=true 的连接上） ——
    /// 对方屏幕上已显示配对码，等这边输入
    PairShowing,
    PairSpake(Vec<u8>),
    PairConfirm(Vec<u8>),
    PairResult { ok: bool },

    // —— 状态同步 ——
    /// 排列（面板保存的 JSON 原文）。rev 大的为准。
    Layout { rev: u64, json: String },
    /// 本机显示器变了（插拔、改分辨率、改缩放）
    Displays(Vec<Display>),
    Ping { t: u64 },
    Pong { t: u64 },

    // —— 键鼠：控制方 → 被控方 ——
    /// 光标进入对方的某块屏（对方系统坐标）
    Enter { display: String, x: i32, y: i32 },
    /// 相对位移，单位是逻辑点
    Motion { dx: f32, dy: f32 },
    /// 0 左 1 右 2 中 3 后退 4 前进
    Button { b: u8, down: bool },
    /// 1/120 格为单位，和 Windows 一致；正数 = 向上 / 向右
    Wheel { dx: i32, dy: i32 },
    /// USB HID 键码
    Key { hid: u16, down: bool },
    /// 控制结束：松开所有按着的键
    Release,

    // —— 被控方 → 控制方 ——
    /// 光标从被控方的屏边推出去了，应该落到 dev（可能就是控制方自己）
    Leave { dev: String, display: String, x: i32, y: i32 },
    /// 被控方没开协同模式，不接受
    Reject,

    /// 剪贴板文字，双向
    Clipboard { text: String },

    // —— 看屏（总览里的实时画面）。新消息只加在末尾，老版本收到不认识的会断开重连，不会错乱 ——
    /// 观看方 → 被看方：请开始（或更新）发这块屏的画面
    Watch { display: String, want: Want },
    Unwatch { display: String },
    /// 被看方 → 观看方：一帧 JPEG
    Frame { display: String, seq: u32, w: u32, h: u32, region: Option<[f32; 4]>, cursor: Option<[f32; 2]>, jpeg: Vec<u8> },
    /// 观看方收下了一帧（流控：被看方据此决定什么时候发下一帧）
    FrameAck { display: String },
    /// 被看方拒绝：collabOff（没开协同模式）/ permission（Mac 没给屏幕录制权限）/ noDisplay
    WatchDenied { display: String, reason: String },
    /// 在总览画面上直接操作：光标移到绝对位置（被控方系统坐标）。先用 Enter 接管，之后用它
    Point { x: i32, y: i32 },

    // —— 权限（双向）——
    /// 本机的权限状态（变了就发）
    Perms(Vec<crate::perms::PermState>),
    /// 请对方在它那台电脑上弹出这一项的系统授权框 / 打开设置页（允许仍由那台前的人点）
    PermRequest { kind: String },

    // —— 协同开关（所有配对的电脑一起开关）——
    /// rev：改动时间（毫秒），大的为准；连上时也互发一次，离线时错过的改动会补上
    Collab { on: bool, rev: u64 },
    /// 共用的偏好（界面语言、被看时的边框……），JSON 对象原文。rev 大的为准
    Prefs { rev: u64, json: String },
    /// 本机认识的其他电脑，和「忘掉」的记录（id，时间毫秒）。
    /// 你的几台电脑只要有一台和新电脑配对过，其他几台就互相认识，不用两两配对
    Peers { peers: Vec<PeerIntro>, forgotten: Vec<(String, u64)> },

    // —— AI 助手经由另一台电脑操作这台（版本 ≥ 5）——
    /// 控制方 → 被控方：AI 助手开始 / 停止经由控制方操作这台。被控方据此亮框、写明是 AI，并认急停
    Agent { on: bool },
    /// 被控方 → 控制方：这台前的人按了急停，收回 AI 的操作授权
    AgentStop,
    /// 控制方 → 被控方：接管键鼠但不挪光标（只按键、打字时用）
    EnterHere,
    /// 控制方 → 被控方：把文字粘贴到当前焦点（被控方临时换剪贴板、按粘贴键、再换回原来的）
    Paste { text: String },
    /// 控制方 → 被控方：读剪贴板（回 ClipboardText，不会改控制方自己的剪贴板）
    ClipboardGet,
    ClipboardText { text: String },

    // —— 版本 ≥ 6 ——
    /// 控制方 → 被控方：AI 要逐键打一段文字，先把输入法切到英文（on），打完切回原来的（off）
    AsciiInput { on: bool },

    // —— 版本 ≥ 7 ——
    /// 这台电脑上刚有一次真的点击（本机的鼠标，或者从别的电脑过来的鼠标；不算 AI 的）：
    /// 别的电脑的键盘应该跟过来。收到的电脑把自己的键盘交过来（KeyboardHere + Key），自己的鼠标不动
    PointerHere,

    // —— 版本 ≥ 8 ——
    /// 局域网 UDP 快速通道：往这个端口发、包头带这个令牌（令牌只在这条加密连接里说过）
    UdpHello { token: u64, port: u16 },
    /// 鼠标位移（取代 Motion）。x/y 是这条连接上累计的位移，s 是序号：同一个包 TCP 和 UDP 各发一份，
    /// 收方只认序号更大的，丢了的由下一个补上（累计值），所以 Wi-Fi 丢包时不用等 TCP 重传。
    /// b = 发它之前这条 TCP 连接上发过多少条别的消息：UDP 先到的位移要等它前面的点击、按键都到了才用，次序不乱
    Mv { s: u32, b: u32, x: f64, y: f64 },

    // —— 版本 ≥ 9：拖放传文件 ——
    /// 被控方 → 控制方：从我屏边拖出去的不只是光标，还拖着这些文件（控制方转给光标去的那台）
    DragOut { offer: DragOffer },
    /// 控制方 → 光标所在的那台：光标拖着这些文件进来了。在光标下发起一次真正的系统拖放，
    /// 松手落在哪由那台的系统和程序决定；文件从 offer.src 另开数据连接去取
    DragIn { offer: DragOffer },
    /// 总览：把这些文件放到这块屏的这个点上（对方系统坐标）。对方先取完文件，再在那里拖放一次
    DropAt { offer: DragOffer, display: String, x: i32, y: i32 },
    /// 收文件的一方 → 发起的那台（总览里拖的那台）：进度。state 见 files::State
    XferState { id: u64, done: u64, total: u64, state: u8, reason: String },
    /// 取消这次传输（两个方向都可以发）
    XferCancel { id: u64 },

    // —— 数据连接（握手后第一条就是 FileGet，不发 Hello；只用来取文件，和键鼠互不排队）——
    /// 取这次拖放里第 idx 个文件，从 offset 字节开始（续传）
    FileGet { id: u64, idx: u32, offset: u64 },
    /// 这个文件的总大小，随后是若干 FileData，直到文件末尾
    FileHead { size: u64 },
    FileData(Vec<u8>),
    /// 取不了：notFound（拖放已过期或不认识）、changed（文件变了）、io
    FileErr { reason: String },

    // —— 版本 10 ——
    /// 本机读显示器输入源的结果：哪些屏此刻在显示本机、哪些在显示别的电脑（见 monitor.rs）。变了才发
    Showing { here: Vec<String>, away: Vec<String> },

    // —— 版本 11：键盘跟着最后一次点击走（统一模型）——
    /// 发送方的键盘从现在起打进收方（只有键盘；收方的光标、正在操控它的别的鼠标都不受影响）
    KeyboardHere,
    /// 发送方的键盘回去了：松开它按着的键
    KeyboardGone,

    // —— 版本 12 ——
    /// 主连接（局域网）上那条 Mv 的副本，从蓝牙热备用连接发：s/b/x/y 都是主连接的值。
    /// 收方按主连接的序号去重，先到的那份用上；Wi-Fi 卡一下时鼠标从蓝牙过去，不等 Wi-Fi
    MvAlt { s: u32, b: u32, x: f64, y: f64 },

    // —— 版本 13：剪贴板带图片、格式、文件；跨电脑截屏 ——
    Clip(ClipMsg),

    // —— 版本 14：热键切电脑、防误切、找光标 ——
    Switch(SwitchMsg),

    // —— 版本 15：保持唤醒、一起锁屏 ——
    Power(PowerMsg),

    // —— 版本 16：这台暂时不能用（锁屏、要睡了、没法被操控）：光标跳过它，左右两边临时接上 ——
    Presence(Presence),

    // —— 版本 17：本机各块屏的接口类型（屏 id，接口名），变了才发 ——
    Links(Vec<(String, String)>),

    // —— 版本 18 ——
    /// 本机这些屏的显示器关着 / 待机 / 没信号（读显示器的电源状态 VCP 0xD6，或回过话的显示器很久不回）：光标跳过它们。变了才发
    Dark(Vec<String>),
    /// 人刚回到键鼠前（停了一会儿又动了）：各台马上看一眼显示器（刚才可能按了显示器的按钮切输入、关机）。
    /// 平时不勤问显示器，因为一问很多显示器就把自己的菜单关掉
    Look,

    // —— 版本 19 ——
    /// 本机哪些屏暗着：(屏 id, off)。off = 显示器读出电源关着 / 待机（整块显示器关了，接在别的电脑上的那份也算）；
    /// 否则只是本机这一路一直不回话（可能切到了别的输入、线松了），只算本机这份。变了才发
    DarkWhy(Vec<(String, bool)>),

    // —— 版本 20 ——
    /// 本机接着但没启用的显示器（型号名，系统报的）。连上时发一次，变了再发
    Idle(Vec<String>),

    // —— 版本 21 ——
    /// 每块显示器（型号名）切到本机要用的输入编码（本机自己读出来的）。连上时发一次，变了再发。
    /// 本机切不了这块屏（没启用、读写不了）时，别的电脑替本机把显示器切过来就用它
    MyInputs(Vec<(String, u16)>),

    // —— 版本 22 ——
    /// 我刚把这块显示器（型号名）切到一路可能是你的输入：你那份接着没启用的话，再启用一次试试
    WakeNow(String),

    // —— 版本 23 ——
    /// 把你 since_ms（UTC 毫秒）以后的日志发给我（ultralinking logs）
    LogsReq { req: u64, since_ms: u64 },
    /// 回 LogsReq：（文件名, 内容），只有 crate::logs::FILES 里那几个
    Logs { req: u64, files: Vec<(String, String)> },

    // —— 版本 24 ——
    /// 本机正在运行的版本（发布标签，如 v0.1.0-build.226；自己编译的是 dev）。连上时发一次。
    /// 收方比它旧就跟着更新到这一版（update.rs）
    Build(String),

    // —— 版本 25 ——
    /// 有人按了「刷新显示器」：按现在的归属，归你的共享屏切到你那一路、降一档分辨率再拉回（只读时不做）
    RefreshMonitors,

    // —— 版本 26：键鼠消息多路抄送、移动反馈（见 engine_lane.rs）——
    /// 主连接上那条 Mv 的副本，从蓝牙热备用发（取代 MvAlt）。k = 主连接的标记，换过连接后旧副本不会认错
    MvCopy { k: u32, s: u32, b: u32, x: f64, y: f64 },
    /// 主连接上第 o 条键鼠消息的副本，从 UDP 和蓝牙热备用各发一份。n = 之前发过几条剪贴板；
    /// s/x/y = 之前最后一次位移的累计值（那次位移正好丢了也能先走到位再点）
    InCopy { k: u32, o: u32, n: u32, s: u32, x: f64, y: f64, m: Box<Msg> },
    /// 移动反馈：序号 s 的位移、第 o 条键鼠消息已经用上了；q = 从收到到注入隔了多少毫秒；moved = 系统光标读回来跟上了
    MvAck { k: u32, s: u32, o: u32, q: u16, moved: bool },
    /// 顶替一条太大没发的消息，让两头数的条数一致
    Nop { clip: bool },

    // —— 版本 27：显示器遮罩 ——
    /// 遮住 / 露出你的这块屏；None = 把你的遮罩全关掉（有人在某台电脑上按了 Shift+Esc）
    Mask { display: Option<String>, on: bool },
    /// 本机现在遮着哪些屏；why = 刚才没遮成的原因（oldSystem / permission / locked / system）或提醒（gamma），空 = 没有。
    /// 连上时、变了时发
    Masked { displays: Vec<String>, why: String },
}

/// 发送方现在能不能接键鼠（连上时发一次，变了再发）。断线不用说：断了别人自己知道
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    /// 正常，能用
    Here,
    /// 锁着屏（要在那台自己的键盘上输密码）
    Locked,
    /// 马上要睡眠了（系统通知）：几秒后连接会断，先跳过
    Asleep,
    /// 开着但没法被操控（Mac 没给辅助功能权限、键鼠钩子没装上）
    NoControl,
}

/// 版本 14 的消息（控制方 → 光标所在的那台）
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum SwitchMsg {
    /// 连按两下 Ctrl：在你那边的光标周围亮一圈
    FindCursor,
    /// 光标锁在你那台上（on）/ 放开：锁着时光标推到屏边不离开
    Lock(bool),
}

/// 保持唤醒、一起锁屏（见 engine_power.rs）
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub enum PowerMsg {
    /// 有人正在用发送方（最近有真的键鼠操作）：收方在一段时间内不因闲置关屏、睡眠、锁屏。定时重发
    Active,
    /// 发送方的人刚锁了屏（一起锁屏开着时）：收方也锁
    Lock,
}

/// 剪贴板和截屏（版本 ≥ 13）
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum ClipMsg {
    /// 剪贴板内容（取代 Msg::Clipboard）。和以前一样，在键鼠交给对方时发
    Data(ClipData),
    /// 请对方截一块屏（None = 它的光标所在的那块），截好的 PNG 用文件传输取回来
    Shot { req: u64, display: Option<String> },
    /// 截好了：offer 里是一个 PNG 文件
    ShotReady { req: u64, offer: DragOffer, w: u32, h: u32, display: String },
    /// 截不了：collabOff、permission（Mac 没给屏幕录制）、noDisplay、capture
    ShotFailed { req: u64, reason: String },
}

/// 一份剪贴板内容。小的直接放在消息里；放不下的（大图、大段 HTML/RTF）和复制的文件走文件传输
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct ClipData {
    /// 内容指纹：同样的内容不重复发、不来回发
    pub sum: u64,
    pub text: Option<String>,
    pub html: Option<String>,
    pub rtf: Option<String>,
    pub png: Option<Vec<u8>>,
    /// files=true：复制的文件和文件夹；否则是放不进消息的几部分，文件名 clip.png / clip.html / clip.rtf
    pub offer: Option<DragOffer>,
    pub files: bool,
}

/// 一次拖放里的文件：items 是拖着的那几项（文件或文件夹），文件夹展开成里面的每一项，
/// rel 用 / 分隔、以拖着的那一项开头
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct DragOffer {
    /// 这次拖放的编号（随机）
    pub id: u64,
    /// 文件在哪台电脑上
    pub src: String,
    /// 那台的监听端口（数据连接连这里）
    pub port: u16,
    pub items: Vec<FileItem>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct FileItem {
    pub rel: String,
    pub size: u64,
    pub dir: bool,
    /// 文件的指纹（来源、路径、大小、修改时间）：同一个文件再拖一次，按它找到上次没传完的部分接着传
    pub fid: String,
}

impl DragOffer {
    pub fn total(&self) -> u64 {
        self.items.iter().filter(|i| !i.dir).map(|i| i.size).sum()
    }
    /// 拖着的那几项（顶层）在 items 里的下标
    pub fn tops(&self) -> Vec<usize> {
        self.items.iter().enumerate().filter(|(_, i)| !i.rel.contains('/')).map(|(n, _)| n).collect()
    }
}

/// 介绍一台电脑：公钥决定 id（id = 公钥哈希），换不了钥匙就冒充不了
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct PeerIntro {
    pub id: String,
    pub name: String,
    pub os: String,
    pub public: String,
    pub addrs: Vec<String>,
    /// 配对的时间：比「忘掉」更晚就是重新配对过，照收
    pub paired_at: u64,
}

impl Msg {
    pub fn encode(&self) -> Vec<u8> {
        postcard::to_stdvec(self).expect("消息编码失败")
    }
    pub fn decode(b: &[u8]) -> Result<Msg, String> {
        postcard::from_bytes(b).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_input_messages() {
        // 键鼠消息要小：每次移动只有几个字节
        assert!(Msg::Motion { dx: 1.5, dy: -2.0 }.encode().len() <= 9);
        assert!(Msg::Key { hid: 0xE3, down: true }.encode().len() <= 4);
        let m = Msg::Leave { dev: "abc".into(), display: "1".into(), x: -5, y: 7 };
        assert_eq!(Msg::decode(&m.encode()).unwrap(), m);
    }
}
