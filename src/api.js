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
  { id: "macbook", name: "MacBook Pro", os: "macos", online: true, local: false, displays: [
    { id: "builtin", name: "内建显示器", width: 1512, height: 982, x: 0, y: 0, physicalMm: [302, 196] },
    { id: "studio", name: "Studio Display", width: 2560, height: 1440, x: -524, y: -1440, physicalMm: [597, 336] },
  ] },
  { id: "imac", name: "客厅 iMac", os: "macos", online: true, local: false, displays: [
    { id: "builtin", name: "内建显示器", width: 2240, height: 1260, x: 0, y: 0, physicalMm: [522, 294] },
  ] },
  { id: "travel", name: "出差笔记本", os: "windows", online: false, local: false, displays: [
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
  return structuredClone(MOCK_DEVICES);
}

function stressDevices(n) {
  return Array.from({ length: n }, (_, i) => ({
    id: `pc${i}`, name: `PC ${i + 1}`, os: i % 2 ? "macos" : "windows", online: i % 7 !== 3, local: i === 0,
    displays: Array.from({ length: 1 + (i % 3) }, (_, j) => ({
      id: `s${j}`, name: `Display ${j + 1}`, width: 1920, height: 1080, x: j * 1920, y: 0, physicalMm: [527, 296],
    })),
  }));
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
