import * as api from "./api.js";
import { t, apply, setLang, lang, languages, load as loadLocales } from "./i18n.js";
import { adjacency, isConnected, normalize, defaultRects, reconnect, displayRects, offsetsOf, snapGroup, shift } from "./layout.js";

const $ = (id) => document.getElementById(id);
const stage = $("stage");

const OS_LABEL = { windows: "Windows", macos: "macOS" };
const SIDE_KEY = { right: "sideRight", left: "sideLeft", bottom: "sideBottom", top: "sideTop" };
const OPPOSITE = { right: "left", left: "right", bottom: "top", top: "bottom" };
const MIN_SCALE = 0.01;
const MAX_SCALE = 0.6;

let devices = [];
let rects = []; // 每块显示器一个矩形：{ id, dev, di, x, y, w, h }
let saved = "";
let selected = null; // 选中的电脑 id
let view = { scale: 0.1, ox: 0, oy: 0 };
let autoFit = true; // 用户没动过视角时，窗口变化自动适配
let collab = false;
let stageBox = { left: 0, top: 0 }; // 缓存，避免滚轮事件里强制排版

async function init() {
  if (api.inTauri) document.body.classList.add("native");
  await setupLang();
  devices = await api.listDevices();
  const stored = await api.loadLayout();
  rects = mergeLayout(stored, devices);
  saved = stored ? key() : ""; // 还没保存过时，默认排法算「未保存」
  selected = devices.find((d) => d.local)?.id ?? devices[0]?.id;
  setCollab(await api.getCollabMode(), false);
  api.onCollabModeChanged((on) => setCollab(on, false));
  if (!api.inTauri) setupFakeTray();
  setupMap();
  fitView();
  render();
  new ResizeObserver(() => {
    stageBox = stage.getBoundingClientRect();
    if (autoFit) fitView();
    schedule();
  }).observe(stage);
}

const devIndex = (id) => devices.findIndex((d) => d.id === id);
const localDev = () => devices.find((d) => d.local)?.id ?? devices[0]?.id;
const key = () => JSON.stringify(offsetsOf(devices, rects));

// 读已保存的布局。v2 存每台电脑的偏移；v1（按电脑一块屏）的 x/y 正好也是偏移，直接沿用。
// 新出现的电脑放到最右边，再吸回主群。
function mergeLayout(stored, devs) {
  const list = stored?.devices ?? stored?.rects;
  if (!list?.length) return defaultRects(devs);
  const offsets = {};
  let right = 0;
  for (const d of devs) {
    const s = list.find((r) => r.id === d.id);
    if (s) offsets[d.id] = { x: s.x, y: s.y };
  }
  const known = displayRects(devs.filter((d) => offsets[d.id]), offsets);
  right = Math.max(0, ...known.map((r) => r.x + r.w));
  for (const d of devs) {
    if (offsets[d.id]) continue;
    const minX = Math.min(...d.displays.map((s) => s.x));
    offsets[d.id] = { x: right - minX, y: 0 };
    right += Math.max(...d.displays.map((s) => s.x + s.width)) - minX;
  }
  return normalize(reconnect(displayRects(devs, offsets), localDev()), localDev());
}

// —— 视角：像地图一样缩放和平移 ——
function fitView() {
  const pad = 56;
  const W = stage.clientWidth;
  const H = stage.clientHeight;
  if (!W || !H || !rects.length) return;
  const minX = Math.min(...rects.map((r) => r.x));
  const minY = Math.min(...rects.map((r) => r.y));
  const maxX = Math.max(...rects.map((r) => r.x + r.w));
  const maxY = Math.max(...rects.map((r) => r.y + r.h));
  const scale = Math.min((W - pad * 2) / (maxX - minX), (H - pad * 2) / (maxY - minY), 0.14);
  view = { scale, ox: (W - (maxX - minX) * scale) / 2 - minX * scale, oy: (H - (maxY - minY) * scale) / 2 - minY * scale };
}

function zoomAt(factor, cx = stage.clientWidth / 2, cy = stage.clientHeight / 2) {
  const s = Math.min(MAX_SCALE, Math.max(MIN_SCALE, view.scale * factor));
  const k = s / view.scale;
  view = { scale: s, ox: cx - (cx - view.ox) * k, oy: cy - (cy - view.oy) * k };
  autoFit = false;
  moving();
  schedule();
}

function setupMap() {
  // 触控板双指滑动 = 平移，双指捏合（浏览器给的是 ctrl+滚轮）= 缩放，鼠标滚轮 = 缩放
  stage.addEventListener(
    "wheel",
    (e) => {
      e.preventDefault();
      const box = stageBox;
      const trackpadPan = !e.ctrlKey && e.deltaMode === 0 && (e.deltaX !== 0 || !Number.isInteger(e.deltaY) || Math.abs(e.deltaY) < 40);
      if (trackpadPan) {
        view.ox -= e.deltaX;
        view.oy -= e.deltaY;
        autoFit = false;
        moving();
        schedule();
      } else {
        zoomAt(Math.exp(-e.deltaY * (e.ctrlKey ? 0.01 : 0.0015)), e.clientX - box.left, e.clientY - box.top);
      }
    },
    { passive: false },
  );
  // 拖空白处平移
  stage.addEventListener("pointerdown", (e) => {
    if (e.target.closest(".monitor, .map-tools")) return;
    stage.setPointerCapture(e.pointerId);
    stage.classList.add("panning");
    const start = { x: e.clientX, y: e.clientY, ox: view.ox, oy: view.oy };
    const move = (ev) => {
      view.ox = start.ox + ev.clientX - start.x;
      view.oy = start.oy + ev.clientY - start.y;
      autoFit = false;
      moving();
      schedule();
    };
    const up = () => {
      stage.classList.remove("panning");
      stage.removeEventListener("pointermove", move);
      stage.removeEventListener("pointerup", up);
      stage.removeEventListener("pointercancel", up);
    };
    stage.addEventListener("pointermove", move);
    stage.addEventListener("pointerup", up);
    stage.addEventListener("pointercancel", up);
  });
  $("zoom-in").addEventListener("click", () => zoomAt(1.25));
  $("zoom-out").addEventListener("click", () => zoomAt(0.8));
  $("zoom-fit").addEventListener("click", () => {
    autoFit = true;
    fitView();
    place();
  });
  document.addEventListener("keydown", (e) => {
    if (e.target.closest("input, select, textarea")) return;
    if (e.key === "+" || e.key === "=") zoomAt(1.25);
    else if (e.key === "-") zoomAt(0.8);
    else if (e.key === "0") $("zoom-fit").click();
    else return;
    e.preventDefault();
  });
}

// 渲染分两步：build() 只在结构变化时重建元素（换语言、选中、拖完）；
// place() 只改位置和大小，平移缩放时每帧最多跑一次，不碰 DOM 结构。
const els = new Map(); // rect id → 元素
let frame = 0;
let zoomText = "";

function schedule() {
  if (!frame) frame = requestAnimationFrame(() => ((frame = 0), place()));
}

function render() {
  build();
  renderSide();
}

function build() {
  stage.querySelectorAll(".monitor").forEach((m) => m.remove());
  els.clear();
  const frag = document.createDocumentFragment();
  for (const r of rects) {
    const d = devices[devIndex(r.dev)];
    const s = d.displays[r.di];
    const n = devIndex(r.dev) + 1;
    const multi = d.displays.length > 1;
    const el = document.createElement("div");
    el.className = `monitor d${r.di}`;
    el.classList.toggle("selected", r.dev === selected);
    el.classList.toggle("offline", !d.online);
    el.dataset.id = r.id;
    el.innerHTML = `<span class="art a${(n - 1) % 5}"></span><span class="num"></span>
      <span class="label"><span class="name"></span><span class="meta"></span></span>`;
    const num = multi ? `${n}·${r.di + 1}` : String(n);
    el.querySelector(".num").textContent = num;
    el.querySelector(".name").textContent = r.di === 0 ? d.name + (d.local ? t("local") : "") : s.name;
    el.querySelector(".meta").textContent =
      `${r.di === 0 ? (OS_LABEL[d.os] ?? d.os) + " · " : ""}${s.width}×${s.height}${d.online ? "" : " · " + t("offline")}`;
    el.setAttribute("aria-label", t("monitorAria", { n: num, name: `${d.name} ${s.name}` }));
    el.addEventListener("pointerdown", (e) => startDrag(e, rects.find((x) => x.id === el.dataset.id)));
    els.set(r.id, el);
    frag.appendChild(el);
  }
  stage.prepend(frag);
  place();
}

function place() {
  const k = view.scale;
  for (const r of rects) {
    const el = els.get(r.id);
    if (!el) continue;
    const w = r.w * k;
    const h = r.h * k;
    el.style.transform = `translate3d(${view.ox + r.x * k}px, ${view.oy + r.y * k}px, 0)`;
    el.style.width = `${w}px`;
    el.style.height = `${h}px`;
    el.classList.toggle("small", w < 210);
    el.classList.toggle("tiny", w < 90 || h < 56);
  }
  const z = `${Math.round((k / 0.1) * 100)}%`;
  if (zoomText !== z) $("zoom-level").textContent = zoomText = z;
}

// 平移、缩放时关掉位置动画，避免拖影；停下 120ms 后再打开
let movingTimer = 0;
function moving() {
  if (!stage.classList.contains("moving")) stage.classList.add("moving");
  clearTimeout(movingTimer);
  movingTimer = setTimeout(() => stage.classList.remove("moving"), 120);
}

// 拖一块屏 = 拖它所属的整台电脑（电脑内部的屏怎么摆由系统设置决定）
function startDrag(e, r) {
  e.preventDefault();
  e.stopPropagation();
  selected = r.dev;
  const group = rects.filter((x) => x.dev === r.dev);
  const gEls = group.map((g) => els.get(g.id));
  gEls.forEach((el) => el.classList.add("dragging"));
  els.forEach((m) => m.classList.toggle("selected", gEls.includes(m)));
  const target = e.currentTarget;
  target.setPointerCapture(e.pointerId);
  const start = { px: e.clientX, py: e.clientY, pos: group.map((g) => ({ x: g.x, y: g.y })) };
  const move = (ev) => {
    const dx = (ev.clientX - start.px) / view.scale;
    const dy = (ev.clientY - start.py) / view.scale;
    group.forEach((g, i) => {
      g.x = Math.round(start.pos[i].x + dx);
      g.y = Math.round(start.pos[i].y + dy);
    });
    schedule();
  };
  const up = () => {
    target.removeEventListener("pointermove", move);
    target.removeEventListener("pointerup", up);
    target.removeEventListener("pointercancel", up);
    shift(group, snapGroup(group, rects.filter((o) => o.dev !== r.dev)));
    // 让视角跟着 normalize 的平移，画面不跳
    const before = rects.find((x) => x.dev === localDev() && x.di === 0);
    const bx = before.x;
    const by = before.y;
    rects = normalize(reconnect(rects, r.dev), localDev());
    view.ox += bx * view.scale;
    view.oy += by * view.scale;
    gEls.forEach((el) => el.classList.remove("dragging"));
    // 先在旧元素上放到吸附后的位置（带动画），再刷新侧栏；元素结构没变，不用重建
    place();
    renderSide();
  };
  target.addEventListener("pointermove", move);
  target.addEventListener("pointerup", up);
  target.addEventListener("pointercancel", up);
}

function nameOf(id) {
  return devices.find((d) => d.id === id)?.name ?? id;
}

// 「MacBook Pro · Studio Display」：多屏电脑带上屏幕名
function screenName(rectId) {
  const r = rects.find((x) => x.id === rectId);
  const d = devices[devIndex(r.dev)];
  return d.displays.length > 1 ? `${d.name} · ${d.displays[r.di].name}` : d.name;
}

function renderSide() {
  const list = $("device-list");
  list.replaceChildren();
  devices.forEach((d, i) => {
    const li = document.createElement("li");
    li.classList.toggle("selected", d.id === selected);
    li.tabIndex = 0;
    li.innerHTML = `<span class="swatch a${i % 5}"></span><span class="dn"></span><span class="dot ${d.online ? "on" : ""}" title="${t(d.online ? "online" : "offline")}"></span>`;
    li.querySelector(".dn").textContent = d.name + (d.local ? t("local") : "");
    if (d.displays.length > 1) {
      const c = document.createElement("span");
      c.className = "count";
      c.textContent = t("displays", { n: d.displays.length });
      li.querySelector(".dn").after(c);
    }
    const pick = () => {
      selected = d.id;
      render();
    };
    li.addEventListener("click", pick);
    li.addEventListener("keydown", (e) => (e.key === "Enter" || e.key === " ") && (e.preventDefault(), pick()));
    list.appendChild(li);
  });

  const edges = $("edges");
  edges.replaceChildren();
  const devOf = Object.fromEntries(rects.map((r) => [r.id, r.dev]));
  // 只列跨电脑的路线；同一台电脑内部的屏之间由系统处理
  const adj = adjacency(rects).filter(
    (e) => devOf[e.from] !== devOf[e.to] && (devOf[e.from] === selected || devOf[e.to] === selected),
  );
  const selMulti = devices[devIndex(selected)]?.displays.length > 1;
  if (adj.length === 0) {
    const li = document.createElement("li");
    li.className = "muted";
    li.textContent = t("noNeighbor", { name: nameOf(selected) });
    edges.appendChild(li);
  }
  for (const e of adj) {
    const fromSel = devOf[e.from] === selected;
    const mine = fromSel ? e.from : e.to;
    const side = fromSel ? e.side : OPPOSITE[e.side];
    const other = fromSel ? e.to : e.from;
    const li = document.createElement("li");
    const here = selMulti ? rects.find((x) => x.id === mine) : null;
    li.textContent = (here ? devices[devIndex(selected)].displays[here.di].name + " · " : "") + t("exit", { side: t(SIDE_KEY[side]) });
    const b = document.createElement("b");
    b.textContent = screenName(other);
    li.append(b);
    edges.appendChild(li);
  }

  const dirty = key() !== saved;
  const connected = isConnected(rects);
  const status = $("status");
  status.className = "status";
  if (!connected) {
    status.textContent = t("disconnected");
    status.classList.add("warn");
  } else if (dirty) {
    status.textContent = t("dirty");
  } else {
    status.textContent = t("saved");
    status.classList.add("ok");
  }
  $("save").disabled = !dirty || !connected;
}

function setCollab(on, push = true) {
  collab = on;
  $("collab").checked = on;
  $("mode-note").textContent = t(on ? "noteOn" : "noteOff");
  document.body.classList.toggle("collab-on", on);
  if (push) api.setCollabMode(on);
  updateFakeTray();
}

$("collab").addEventListener("change", (e) => setCollab(e.target.checked));

$("save").addEventListener("click", async () => {
  const offsets = offsetsOf(devices, rects);
  // v2：每台电脑一个偏移；电脑内部的屏位置来自系统。pose 留给以后的 VR/AR 版（三维位置和朝向）。
  await api.saveLayout({ version: 2, devices: devices.map((d) => ({ id: d.id, ...offsets[d.id], pose: null })) });
  saved = key();
  renderSide();
});

$("reset").addEventListener("click", () => {
  rects = defaultRects(devices);
  autoFit = true;
  fitView();
  render();
});

$("identify").addEventListener("click", () => {
  stage.classList.add("identify");
  setTimeout(() => stage.classList.remove("identify"), 1800);
});

// —— 浏览器预览用的假托盘 ——
function setupFakeTray() {
  $("fake-tray").hidden = false;
  const menu = $("tray-menu");
  $("tray-icon").addEventListener("click", (e) => {
    e.stopPropagation();
    menu.hidden = !menu.hidden;
  });
  document.addEventListener("click", () => (menu.hidden = true));
  $("tray-toggle").addEventListener("click", () => setCollab(!collab));
  $("tray-open").addEventListener("click", () => window.scrollTo({ top: 0, behavior: "smooth" }));
  updateFakeTray();
}

function updateFakeTray() {
  const tg = $("tray-toggle");
  if (!tg) return;
  tg.textContent = `${collab ? "✓ " : "　 "}${t("collab")}`;
  tg.setAttribute("aria-checked", String(collab));
  $("tray-icon").classList.toggle("on", collab);
}

// —— 语言 ——
async function setupLang() {
  await loadLocales();
  const sel = $("lang");
  sel.replaceChildren(...Object.entries(languages()).map(([k, v]) => new Option(v, k)));
  sel.value = lang;
  apply();
  api.setLanguage(lang); // 面板记住的语言可能和系统不同，托盘以面板为准
  sel.addEventListener("change", () => {
    setLang(sel.value);
    api.setLanguage(sel.value); // 托盘菜单跟着换
    render();
    setCollab(collab, false);
  });
}

init();
