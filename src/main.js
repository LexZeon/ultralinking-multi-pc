import * as api from "./api.js";
import { t, apply, setLang, lang, languages, load as loadLocales } from "./i18n.js";
import { snap, adjacency, isConnected, normalize, defaultLayout, reconnect } from "./layout.js";

const $ = (id) => document.getElementById(id);
const stage = $("stage");

const OS_LABEL = { windows: "Windows", macos: "macOS" };
const SIDE_KEY = { right: "sideRight", left: "sideLeft", bottom: "sideBottom", top: "sideTop" };
const OPPOSITE = { right: "left", left: "right", bottom: "top", top: "bottom" };

let devices = [];
let rects = [];
let saved = "";
let selected = null;
let view = { scale: 0.1, ox: 0, oy: 0 };
let collab = false;

async function init() {
  if (api.inTauri) document.body.classList.add("native");
  await setupLang();
  devices = await api.listDevices();
  const stored = await api.loadLayout();
  rects = mergeLayout(stored?.rects, devices);
  saved = stored ? JSON.stringify(rects) : ""; // 还没保存过时，默认排法算「未保存」
  selected = devices.find((d) => d.local)?.id ?? devices[0]?.id;
  setCollab(await api.getCollabMode(), false);
  api.onCollabModeChanged((on) => setCollab(on, false));
  if (!api.inTauri) setupFakeTray();
  render();
  new ResizeObserver(() => render()).observe(stage);
}

// 已保存的布局 + 新出现的电脑（放到最右边）
function mergeLayout(storedRects, devs) {
  if (!storedRects?.length) return defaultLayout(devs);
  const out = [];
  for (const d of devs) {
    const s = storedRects.find((r) => r.id === d.id);
    if (s) out.push({ id: d.id, x: s.x, y: s.y, w: d.width, h: d.height });
  }
  for (const d of devs) {
    if (out.some((r) => r.id === d.id)) continue;
    const r = { id: d.id, x: 0, y: 0, w: d.width, h: d.height };
    const right = Math.max(0, ...out.map((o) => o.x + o.w));
    r.x = right;
    out.push(r);
  }
  return out;
}

function fitView() {
  const pad = 48;
  const W = stage.clientWidth;
  const H = stage.clientHeight;
  const minX = Math.min(...rects.map((r) => r.x));
  const minY = Math.min(...rects.map((r) => r.y));
  const maxX = Math.max(...rects.map((r) => r.x + r.w));
  const maxY = Math.max(...rects.map((r) => r.y + r.h));
  const scale = Math.min((W - pad * 2) / (maxX - minX), (H - pad * 2) / (maxY - minY), 0.12);
  view = {
    scale,
    ox: (W - (maxX - minX) * scale) / 2 - minX * scale,
    oy: (H - (maxY - minY) * scale) / 2 - minY * scale,
  };
}

function render(keepView = false) {
  if (!keepView) fitView();
  stage.replaceChildren();
  rects.forEach((r, i) => {
    const d = devices.find((x) => x.id === r.id);
    const el = document.createElement("div");
    el.className = "monitor";
    el.classList.toggle("selected", r.id === selected);
    el.classList.toggle("offline", !d.online);
    el.classList.toggle("local", d.local);
    el.dataset.id = r.id;
    el.style.left = `${view.ox + r.x * view.scale}px`;
    el.style.top = `${view.oy + r.y * view.scale}px`;
    el.style.width = `${r.w * view.scale}px`;
    el.style.height = `${r.h * view.scale}px`;
    el.classList.toggle("small", r.w * view.scale < 210);
    el.innerHTML = `<span class="art a${i % 5}"></span><span class="num">${i + 1}</span>
      <span class="label"><span class="name"></span><span class="meta"></span></span>`;
    el.querySelector(".name").textContent = d.local ? d.name + t("local") : d.name;
    el.querySelector(".meta").textContent = `${OS_LABEL[d.os] ?? d.os} · ${d.width}×${d.height}${d.online ? "" : " · " + t("offline")}`;
    el.setAttribute("aria-label", t("monitorAria", { n: i + 1, name: d.name }));
    el.addEventListener("pointerdown", (e) => startDrag(e, r, el));
    stage.appendChild(el);
  });
  renderSide();
}

function startDrag(e, r, el) {
  e.preventDefault();
  selected = r.id;
  stage.querySelectorAll(".monitor").forEach((m) => m.classList.toggle("selected", m === el));
  el.setPointerCapture(e.pointerId);
  el.classList.add("dragging");
  const start = { px: e.clientX, py: e.clientY, x: r.x, y: r.y };
  const move = (ev) => {
    r.x = Math.round(start.x + (ev.clientX - start.px) / view.scale);
    r.y = Math.round(start.y + (ev.clientY - start.py) / view.scale);
    el.style.left = `${view.ox + r.x * view.scale}px`;
    el.style.top = `${view.oy + r.y * view.scale}px`;
  };
  const up = () => {
    el.removeEventListener("pointermove", move);
    el.removeEventListener("pointerup", up);
    el.removeEventListener("pointercancel", up);
    const others = rects.filter((o) => o !== r);
    Object.assign(r, snap(r, others));
    const local = devices.find((d) => d.local)?.id;
    rects = normalize(reconnect(rects, r.id), local);
    render();
  };
  el.addEventListener("pointermove", move);
  el.addEventListener("pointerup", up);
  el.addEventListener("pointercancel", up);
}

function nameOf(id) {
  return devices.find((d) => d.id === id)?.name ?? id;
}

function renderSide() {
  const list = $("device-list");
  list.replaceChildren();
  rects.forEach((r, i) => {
    const d = devices.find((x) => x.id === r.id);
    const li = document.createElement("li");
    li.classList.toggle("selected", r.id === selected);
    li.tabIndex = 0;
    li.innerHTML = `<span class="swatch a${i % 5}"></span><span class="dn"></span><span class="dot ${d.online ? "on" : ""}" title="${t(d.online ? "online" : "offline")}"></span>`;
    li.querySelector(".dn").textContent = d.name + (d.local ? t("local") : "");
    const pick = () => {
      selected = r.id;
      render(true);
    };
    li.addEventListener("click", pick);
    li.addEventListener("keydown", (e) => (e.key === "Enter" || e.key === " ") && (e.preventDefault(), pick()));
    list.appendChild(li);
  });

  const edges = $("edges");
  edges.replaceChildren();
  const adj = adjacency(rects).filter((e) => e.from === selected || e.to === selected);
  if (adj.length === 0) {
    const li = document.createElement("li");
    li.className = "muted";
    li.textContent = t("noNeighbor", { name: nameOf(selected) });
    edges.appendChild(li);
  }
  for (const e of adj) {
    const fromSel = e.from === selected;
    const side = fromSel ? e.side : OPPOSITE[e.side];
    const other = fromSel ? e.to : e.from;
    const li = document.createElement("li");
    li.textContent = t("exit", { side: t(SIDE_KEY[side]) });
    const b = document.createElement("b");
    b.textContent = nameOf(other);
    li.append(b);
    edges.appendChild(li);
  }

  const dirty = JSON.stringify(rects) !== saved;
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
  await api.saveLayout({ version: 1, rects });
  saved = JSON.stringify(rects);
  renderSide();
});

$("reset").addEventListener("click", () => {
  rects = defaultLayout(devices);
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
    render(true);
    setCollab(collab, false);
  });
}

init();
