// 前端和后端之间的一层：在 Tauri 里走 Rust 命令；在普通浏览器里（在线预览）用 localStorage 模拟。

const tauri = window.__TAURI__;
export const inTauri = !!tauri;

// 每台电脑带上它自己的显示器。x/y 是这块屏在那台电脑系统设置里的位置（以第一块屏左上角为原点），
// physicalMm 是屏幕实际尺寸，留给以后按真实比例显示和 VR/AR 版用。
const MOCK_DEVICES = [
  { id: "studio-pc", name: "工作室 PC", os: "windows", online: true, local: true, displays: [
    { id: "main", name: "DELL U2723QE", width: 2560, height: 1440, x: 0, y: 0, physicalMm: [597, 336] },
    { id: "side", name: "竖屏", width: 1080, height: 1920, x: -1080, y: -240, physicalMm: [336, 597] },
  ] },
  { id: "macbook", name: "MacBook Pro", os: "macos", online: true, local: false, link: "bluetooth", displays: [
    { id: "builtin", name: "内建显示器", width: 1512, height: 982, x: 0, y: 0, physicalMm: [302, 196] },
    { id: "studio", name: "Studio Display", width: 2560, height: 1440, x: -524, y: -1440, physicalMm: [597, 336] },
  ] },
  { id: "imac", name: "客厅 iMac", os: "macos", online: true, local: false, link: "lan", backup: true, displays: [
    { id: "builtin", name: "内建显示器", width: 2240, height: 1260, x: 0, y: 0, physicalMm: [522, 294] },
  ] },
  { id: "travel", name: "出差笔记本", os: "windows", online: false, local: false, lastSeen: Date.now() - 3 * 3600e3, displays: [
    { id: "builtin", name: "内建显示器", width: 1920, height: 1080, x: 0, y: 0, physicalMm: [344, 194] },
  ] },
];

const KEY_LAYOUT = "ul.layout";
const KEY_MODE = "ul.collab";

// 预览页里 localStorage 可能不可用，失败就只在内存里记
const mem = {};
const store = {
  get: (k) => { try { return localStorage.getItem(k); } catch { return mem[k] ?? null; } },
  set: (k, v) => { try { localStorage.setItem(k, v); } catch { mem[k] = v; } },
};

export async function listDevices() {
  if (inTauri) return tauri.core.invoke("list_devices");
  // 性能测试用：?stress=30 生成 30 台各带 1~3 块屏的电脑
  const n = Number(new URLSearchParams(location.search).get("stress"));
  if (n > 0) return stressDevices(n);
  // 预览用户真实的三台（外星人接 Mac+TD、ASUS 接三台）：?real=1；?real=td 外星人归 TD
  const real = new URLSearchParams(location.search).get("real");
  if (real) return realDevices(real);
  const list = structuredClone(MOCK_DEVICES);
  // 预览「暂时不在被跳过」：?absent=macbook:locked
  for (const kv of (new URLSearchParams(location.search).get("absent") ?? "").split(",").filter(Boolean)) {
    const [id, why] = kv.split(":");
    const d = list.find((x) => x.id === id);
    if (d) d.absent = why || "locked";
  }
  return list;
}

function realDevices(who) {
  const aw = (id, x) => ({ id, name: "AW2726DL", width: 2560, height: 1440, x, y: 0, physicalMm: [597, 336] });
  const asus = (id, x) => ({ id, name: "ASUS PA279", width: 2560, height: 1440, x, y: 0, physicalMm: [597, 336] });
  const awOwner = who === "td" ? "td" : "mac";
  const own = (pairs) => Object.fromEntries(pairs);
  return [
    { id: "mac", name: "Mac Studio", os: "macos", online: true, local: true, displays: [aw("4", 0), asus("5", 2560)],
      owners: own([["4", awOwner], ["5", "lex"]]), elsewhere: [awOwner === "mac" ? null : "4", "5"].filter(Boolean) },
    { id: "td", name: "TRUE_DRAGON", os: "windows", online: true, local: false, displays: [{ id: "DISPLAY1", name: "Display 1", width: 2560, height: 1600, x: 0, y: 0, physicalMm: [344, 215] }, aw("DISPLAY6", 2560), asus("DISPLAY5", 5120)],
      owners: own([["DISPLAY6", awOwner], ["DISPLAY5", "lex"]]), elsewhere: [awOwner === "td" ? null : "DISPLAY6", "DISPLAY5"].filter(Boolean) },
    { id: "lex", name: "LEXZEON", os: "windows", online: true, local: false, displays: [{ id: "DISPLAY1", name: "Display 1", width: 2880, height: 1920, x: 0, y: 0, physicalMm: [285, 190] }, asus("DISPLAY2", -2560)],
      owners: own([["DISPLAY2", "lex"]]) },
  ];
}

function stressDevices(n) {
  return Array.from({ length: n }, (_, i) => ({
    id: `pc${i}`, name: `PC ${i + 1}`, os: i % 2 ? "macos" : "windows", online: i % 7 !== 3, local: i === 0,
    displays: Array.from({ length: 1 + (i % 3) }, (_, j) => ({
      id: `s${j}`, name: `Display ${j + 1}`, width: 1920, height: 1080, x: j * 1920, y: 0, physicalMm: [527, 296],
    })),
  }));
}

// Windows 防火墙："ok" | "missing" | "blocked" | "notNeeded"
export async function firewallStatus() {
  if (inTauri) return tauri.core.invoke("firewall_status");
  return "ok";
}

export async function fixFirewall() {
  if (inTauri) return tauri.core.invoke("fix_firewall");
  return "ok";
}

export async function loadLayout() {
  try {
    if (inTauri) return await tauri.core.invoke("load_layout");
    const raw = store.get(KEY_LAYOUT);
    return raw ? JSON.parse(raw) : null;
  } catch (e) {
    console.warn("布局文件读不了，按默认排法打开", e);
    return null;
  }
}

export async function saveLayout(layout) {
  if (inTauri) return tauri.core.invoke("save_layout", { layout });
  store.set(KEY_LAYOUT, JSON.stringify(layout));
}

export async function getCollabMode() {
  if (inTauri) return tauri.core.invoke("get_collab_mode");
  return store.get(KEY_MODE) === "1";
}

export async function setCollabMode(on) {
  if (inTauri) return tauri.core.invoke("set_collab_mode", { on });
  store.set(KEY_MODE, on ? "1" : "0");
}

// 面板从托盘重新打开时（窗口只是隐藏过），通知面板重新读布局：命令行可能改过
export function onPanelShown(cb) {
  if (inTauri) tauri.event.listen("panel-shown", () => cb());
}

// 托盘菜单选了「打开排列…」或「打开总览…」
export function onOpenView(cb) {
  if (inTauri) tauri.event.listen("open-view", (e) => cb(e.payload));
}

// 托盘菜单里切换了协同模式时，通知面板同步
export function onCollabModeChanged(cb) {
  if (inTauri) tauri.event.listen("collab-mode-changed", (e) => cb(e.payload));
}

// 告诉后端界面语言，托盘菜单跟着换
export async function setLanguage(lang) {
  if (inTauri) return tauri.core.invoke("set_language", { lang });
}

// 所有电脑共用的偏好（语言、边框）：在一台上改，其他电脑跟着变
export async function sharedPrefs() {
  if (inTauri) return (await tauri.core.invoke("shared_prefs")) ?? {};
  try { return JSON.parse(store.get("ul.prefs") ?? "{}"); } catch { return {}; }
}
export async function setSharedPref(key, value) {
  if (inTauri) return tauri.core.invoke("set_shared_pref", { key, value });
  const p = await sharedPrefs();
  store.set("ul.prefs", JSON.stringify({ ...p, [key]: value }));
}
// 自更新：本机版本和状态；手点「检查更新」（want：latest / preview / 标签）
export async function updateStatus() {
  if (inTauri) return tauri.core.invoke("update_status");
  return { build: "dev", phase: "idle", done: 0, total: 0, checkedAt: 0, manual: false };
}
export async function updateNow(want = "latest") {
  if (inTauri) return tauri.core.invoke("update_now", { want });
  return { ok: false, error: "unsupported" };
}
export function onPrefsChanged(cb) {
  if (inTauri) tauri.event.listen("prefs-changed", (e) => cb(e.payload ?? {}));
}

// —— 真实连接（核心库）——
// 浏览器预览里用一台假的「附近的电脑」演示配对流程

const PREVIEW_FOUND = [{ id: "nearby", name: "Studio-PC", os: "windows" }, { id: "car", name: "车上的 Surface", os: "windows", bluetooth: true }];
const engineListeners = [];
const emitPreview = (n) => setTimeout(() => engineListeners.forEach((cb) => cb(n)), 500);

// 核心库的通知：devices / found / layout / pairCode / pairWaiting / pairDone / focus / controlledBy / permission
export function onEngine(cb) {
  if (inTauri) tauri.event.listen("engine", (e) => cb(e.payload));
  else engineListeners.push(cb);
}

export async function foundDevices() {
  if (inTauri) return tauri.core.invoke("found_devices");
  return PREVIEW_FOUND.filter((f) => !MOCK_DEVICES.some((d) => d.id === f.id));
}

export async function engineStatus() {
  if (inTauri) return tauri.core.invoke("engine_status");
  return { collab: store.get(KEY_MODE) === "1", permission: true, input: true, focus: null, controlledBy: null, locked: previewLocked };
}

export async function pairStart(id) {
  if (inTauri) return tauri.core.invoke("pair_start", { id });
  const f = PREVIEW_FOUND.find((x) => x.id === id);
  emitPreview({ type: "pairWaiting", peer: f.name });
}

export async function pairCode(code) {
  if (inTauri) return tauri.core.invoke("pair_code", { code });
  const f = PREVIEW_FOUND[0];
  if (code.length !== 6) return emitPreview({ type: "pairDone", ok: false, peer: f.name, reason: "wrongCode" });
  MOCK_DEVICES.push({ ...f, online: true, local: false, displays: [{ id: "1", name: "Display 1", width: 2560, height: 1600, x: 0, y: 0, physicalMm: [345, 215] }] });
  emitPreview({ type: "pairDone", ok: true, peer: f.name });
  emitPreview({ type: "devices" });
}

export async function pairCancel() {
  if (inTauri) return tauri.core.invoke("pair_cancel");
}

export async function relinkDisplay(id) {
  if (inTauri) return tauri.core.invoke("relink_display", { id });
}

export async function releaseStuckButtons() {
  if (inTauri) return tauri.core.invoke("release_stuck_buttons");
  return [1];
}

export async function refreshMonitors() {
  if (inTauri) return tauri.core.invoke("refresh_monitors");
}

// 遮罩：那块屏只在人眼里变黑。预览里只改画面上的状态
export async function maskDisplay(dev, display, on) {
  if (inTauri) return tauri.core.invoke("mask_display", { dev, display, on });
  const d = MOCK_DEVICES.find((x) => x.id === dev);
  if (d) d.masked = on ? [...new Set([...(d.masked ?? []), display])] : (d.masked ?? []).filter((x) => x !== display);
}
export async function unmaskAll() {
  if (inTauri) return tauri.core.invoke("unmask_all");
  for (const d of MOCK_DEVICES) d.masked = [];
}

export async function enableIdleMonitors() {
  if (inTauri) return tauri.core.invoke("enable_idle_monitors");
}

export async function forgetDevice(id) {
  if (inTauri) return tauri.core.invoke("forget_device", { id });
  const i = MOCK_DEVICES.findIndex((d) => d.id === id);
  if (i >= 0) MOCK_DEVICES.splice(i, 1);
  emitPreview({ type: "devices" });
}

// 把光标锁在它此刻所在的电脑上（推到屏边不走）/ 放开
let previewLocked = false;
export async function setLock(on) {
  if (inTauri) return tauri.core.invoke("set_lock", { on });
  previewLocked = on;
}

// 地图总览：键鼠直接交给这台电脑（不要求挨着）
export async function takeControl(id) {
  if (inTauri) return tauri.core.invoke("take_control", { id });
}

export async function openPermissionSettings() {
  if (inTauri) return tauri.core.invoke("open_permission_settings");
}

// —— 第一次打开：基础权限引导 ——
export async function needsOnboarding() {
  if (inTauri) return tauri.core.invoke("needs_onboarding");
  return store.get("ul.onboarded") !== "1";
}
export async function requestPermissions() {
  if (inTauri) return tauri.core.invoke("request_permissions");
}
// 请某台电脑（可以是本机）弹出权限授权：accessibility / screenRecording / firewall
export async function requestPerm(dev, kind) {
  if (inTauri) return tauri.core.invoke("request_perm", { dev, kind });
}
export async function refreshPerms() {
  if (inTauri) return tauri.core.invoke("refresh_perms");
}
// AI 助手：本机装了哪些、接没接；接入 / 断开（写它们的 MCP 配置）
const MOCK_AI = {
  command: "C:\\Users\\you\\AppData\\Local\\UltraLinking Multi PC\\ultralinking.exe",
  args: ["mcp"],
  clients: [
    { id: "claude-desktop", name: "Claude Desktop", installed: true, connected: false },
    { id: "claude-code", name: "Claude Code", installed: true, connected: true },
    { id: "cursor", name: "Cursor", installed: true, connected: false },
    { id: "windsurf", name: "Windsurf", installed: false, connected: false },
    { id: "codex", name: "Codex", installed: false, connected: false },
    { id: "gemini", name: "Gemini CLI", installed: false, connected: false },
    { id: "vscode", name: "VS Code (Copilot)", installed: false, connected: false },
  ],
};
export async function aiClients() {
  if (inTauri) return tauri.core.invoke("ai_clients");
  return structuredClone(MOCK_AI);
}
export async function aiConnect(ids, on) {
  if (inTauri) return tauri.core.invoke("ai_connect", { ids, on });
  for (const c of MOCK_AI.clients) if (ids.includes(c.id)) c.connected = on;
  return { ok: true, results: ids.map((id) => ({ id, ok: true, changed: true })) };
}
// AI 助手经由本机看、操作别的电脑：授权（off / view / control）和记录
const MOCK_AGENT = {
  ok: true,
  all: "off",
  untilMs: null,
  devices: [
    { id: "me", name: "This PC", local: true, online: true, level: "off" },
    { id: "mac", name: "Mac Studio", local: false, online: true, level: "off" },
  ],
};
export async function agentAccess() {
  if (inTauri) return tauri.core.invoke("agent_access");
  return structuredClone(MOCK_AGENT);
}
export async function agentAllow(id, level, hours = null) {
  if (inTauri) return tauri.core.invoke("agent_allow", { id, level, hours });
  if (id === "all") {
    MOCK_AGENT.all = level;
    for (const d of MOCK_AGENT.devices) d.level = level;
  } else MOCK_AGENT.devices.find((d) => d.id === id).level = level;
  if (hours !== null) MOCK_AGENT.untilMs = hours > 0 ? Date.now() + hours * 3600e3 : null;
  return structuredClone(MOCK_AGENT);
}
export async function agentLog(n = 6) {
  if (inTauri) return tauri.core.invoke("agent_log", { n });
  return { ok: true, log: [{ t: Date.now() - 60e3, act: "click", name: "Mac Studio" }, { t: Date.now() - 64e3, act: "screenshot", name: "Mac Studio" }] };
}
// 开机自动运行：null = 不支持（浏览器预览、开发版）
export async function getAutostart() {
  if (inTauri) return tauri.core.invoke("get_autostart");
  return store.get("ul.autostart") !== "0";
}
export async function setAutostart(on) {
  if (inTauri) return tauri.core.invoke("set_autostart", { on });
  store.set("ul.autostart", on ? "1" : "0");
  return on;
}
export async function finishOnboarding() {
  if (inTauri) return tauri.core.invoke("finish_onboarding");
  store.set("ul.onboarded", "1");
}

// —— 看屏（总览的实时画面） ——
// 每帧：head = { dev, display, seq, w, h, region, cursor }，blob = JPEG
export function subscribeFrames(cb) {
  if (inTauri) {
    const ch = new tauri.core.Channel();
    ch.onmessage = (msg) => {
      const buf = msg instanceof ArrayBuffer ? new Uint8Array(msg) : ArrayBuffer.isView(msg) ? new Uint8Array(msg.buffer, msg.byteOffset, msg.byteLength) : new Uint8Array(msg);
      const n = buf[0] | (buf[1] << 8);
      const head = JSON.parse(new TextDecoder().decode(buf.subarray(2, 2 + n)));
      cb(head, new Blob([buf.subarray(2 + n)], { type: "image/jpeg" }));
    };
    tauri.core.invoke("subscribe_frames", { channel: ch });
    return;
  }
  previewFrames.cb = cb;
}
export async function watchScreen(dev, display, want) {
  if (inTauri) return tauri.core.invoke("watch_screen", { dev, display, want });
  previewWatch(dev, display, want);
}
export async function unwatchScreen(dev, display) {
  if (inTauri) return tauri.core.invoke("unwatch_screen", { dev, display });
  previewFrames.watching.delete(`${dev}/${display}`);
}
export async function frameAck(dev, display) {
  if (inTauri) return tauri.core.invoke("frame_ack", { dev, display });
}
// 在总览画面上直接操作：{type:"point",display,nx,ny} / {type:"button",b,down} / {type:"wheel",dx,dy} / {type:"key",hid,down} / {type:"end"}
export async function viewInput(dev, input) {
  if (inTauri) return tauri.core.invoke("view_input", { dev, input });
  if (input.type === "point") previewFrames.cursor[dev] = [input.nx, input.ny];
}
export async function screenPermission(prompt) {
  if (inTauri) return tauri.core.invoke("screen_permission", { prompt });
  return true;
}
// 被看、被操控时屏幕四周的蓝色边框（默认关）
export async function getBorderPref() {
  if (inTauri) return tauri.core.invoke("get_border_pref");
  return store.get("ul.border") === "1";
}
export async function setBorderPref(on) {
  if (inTauri) return tauri.core.invoke("set_border_pref", { on });
  store.set("ul.border", on ? "1" : "0");
}
// 玩游戏时也能从屏边切走（只存本机，默认关）
export async function getGameEdge() {
  if (inTauri) return tauri.core.invoke("get_game_edge");
  return store.get("ul.gameEdge") === "1";
}
export async function setGameEdge(on) {
  if (inTauri) return tauri.core.invoke("set_game_edge", { on });
  store.set("ul.gameEdge", on ? "1" : "0");
}
export async function relaunch() {
  if (inTauri) return tauri.core.invoke("relaunch");
}
export async function openScreenSettings() {
  if (inTauri) return tauri.core.invoke("open_screen_settings");
}

// 浏览器预览：没有真的电脑，画一幅会动的「桌面」代替（窗口、时钟、光标），按请求的区域和大小出图
const previewFrames = { cb: null, watching: new Map(), cursor: {}, timer: 0 };
function previewWatch(dev, display, want) {
  previewFrames.watching.set(`${dev}/${display}`, { dev, display, want });
  if (previewFrames.timer) return;
  previewFrames.timer = setInterval(async () => {
    for (const w of [...previewFrames.watching.values()]) {
      const d = MOCK_DEVICES.find((x) => x.id === w.dev) ?? stressDevices(1)[0];
      const s = d.displays.find((x) => x.id === w.display) ?? d.displays[0];
      const blob = await fakeDesktop(d, s, w.want, previewFrames.cursor[w.dev]);
      const r = w.want.region ?? [0, 0, 1, 1];
      const k = Math.min(w.want.maxW / (s.width * r[2]), w.want.maxH / (s.height * r[3]), 1);
      previewFrames.cb?.({ dev: w.dev, display: w.display, seq: 0, w: Math.round(s.width * r[2] * k), h: Math.round(s.height * r[3] * k), region: w.want.region, cursor: previewFrames.cursor[w.dev] ?? [0.62, 0.48] }, blob);
    }
  }, 200);
}

async function fakeDesktop(d, s, want, cursor) {
  const r = want.region ?? [0, 0, 1, 1];
  const k = Math.min(want.maxW / (s.width * r[2]), want.maxH / (s.height * r[3]), 1);
  const W = Math.max(1, Math.round(s.width * r[2] * k));
  const H = Math.max(1, Math.round(s.height * r[3] * k));
  const c = new OffscreenCanvas(W, H);
  const g = c.getContext("2d");
  // 整块屏的坐标系：先移到所看的区域
  const S = W / (s.width * r[2]);
  g.scale(S, S);
  g.translate(-r[0] * s.width, -r[1] * s.height);
  const hue = (d.id.length * 47 + s.width) % 360;
  const bg = g.createLinearGradient(0, 0, s.width, s.height);
  bg.addColorStop(0, `hsl(${hue} 60% 72%)`);
  bg.addColorStop(1, `hsl(${(hue + 60) % 360} 55% 48%)`);
  g.fillStyle = bg;
  g.fillRect(0, 0, s.width, s.height);
  const u = s.width / 100;
  const win = (x, y, w, h, title) => {
    g.fillStyle = "rgba(0,0,0,.18)";
    g.fillRect(x * u + u * 0.4, y * u + u * 0.6, w * u, h * u);
    g.fillStyle = "#fbfbfd";
    g.fillRect(x * u, y * u, w * u, h * u);
    g.fillStyle = "#ececf0";
    g.fillRect(x * u, y * u, w * u, 3 * u);
    g.fillStyle = "#333";
    g.font = `${1.5 * u}px -apple-system, Segoe UI, sans-serif`;
    g.fillText(title, (x + 1.5) * u, (y + 2) * u);
    g.fillStyle = "#c9c9d1";
    for (let i = 0; i < Math.floor(h / 3) - 2; i++) g.fillRect((x + 2) * u, (y + 5.5 + i * 2.6) * u, (w - 4 - ((i * 7) % 11)) * u, 0.9 * u);
  };
  win(8, 8, 46, 30, d.name);
  win(40, 20, 50, 32, d.os === "macos" ? "Finder" : "Explorer");
  const now = new Date();
  g.fillStyle = "rgba(255,255,255,.9)";
  g.font = `200 ${6 * u}px -apple-system, Segoe UI, sans-serif`;
  g.fillText(now.toLocaleTimeString(), 6 * u, (s.height / u - 6) * u);
  return c.convertToBlob({ type: "image/jpeg", quality: 0.8 });
}

// 总览：把文件放到那台电脑某块屏的 (nx, ny) 处
export async function dropFiles(dev, display, nx, ny, paths) {
  if (inTauri) return tauri.core.invoke("drop_files", { dev, display, nx, ny, paths });
  return { ok: false, error: "preview" };
}
// 总览：截那台电脑这块屏放进本机剪贴板
export async function shotToClipboard(dev, display) {
  if (inTauri) return tauri.core.invoke("shot_to_clipboard", { dev, display });
  await new Promise((r) => setTimeout(r, 600));
  return { ok: true, width: 3840, height: 2160 };
}
export async function cancelTransfer(id) {
  if (inTauri) return tauri.core.invoke("cancel_transfer", { id });
}
