// 前端和后端之间的一层：在 Tauri 里走 Rust 命令；在普通浏览器里（在线预览）用 localStorage 模拟。

const tauri = window.__TAURI__;
export const inTauri = !!tauri;

const MOCK_DEVICES = [
  { id: "studio-pc", name: "工作室 PC", os: "windows", width: 2560, height: 1440, online: true, local: true },
  { id: "macbook", name: "MacBook Pro", os: "macos", width: 1512, height: 982, online: true, local: false },
  { id: "imac", name: "客厅 iMac", os: "macos", width: 2240, height: 1260, online: true, local: false },
  { id: "travel", name: "出差笔记本", os: "windows", width: 1920, height: 1080, online: false, local: false },
];

const KEY_LAYOUT = "mdc.layout.v1";
const KEY_MODE = "mdc.collab";

// 预览页里 localStorage 可能不可用，失败就只在内存里记
const mem = {};
const store = {
  get: (k) => { try { return localStorage.getItem(k); } catch { return mem[k] ?? null; } },
  set: (k, v) => { try { localStorage.setItem(k, v); } catch { mem[k] = v; } },
};

export async function listDevices() {
  if (inTauri) return tauri.core.invoke("list_devices");
  return structuredClone(MOCK_DEVICES);
}

export async function loadLayout() {
  if (inTauri) return tauri.core.invoke("load_layout");
  const raw = store.get(KEY_LAYOUT);
  return raw ? JSON.parse(raw) : null;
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

// 托盘菜单里切换了协同模式时，通知面板同步
export function onCollabModeChanged(cb) {
  if (inTauri) tauri.event.listen("collab-mode-changed", (e) => cb(e.payload));
}

// 告诉后端界面语言，托盘菜单跟着换
export async function setLanguage(lang) {
  if (inTauri) return tauri.core.invoke("set_language", { lang });
}
