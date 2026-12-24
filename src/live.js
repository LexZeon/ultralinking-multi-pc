// 总览的实时画面和「在画面上直接操作」。
//
// 地图上每块屏显示那台电脑此刻的画面（低清、几帧/秒，只请求看得见的屏，清晰度跟着地图缩放走）。
// 点一块屏 → 打开「看屏」：画面铺满展厅，可以像摄像头一样放大、缩小、平移；
// 「操作」模式下鼠标、滚轮、键盘直接作用到那台电脑（不要求在排列里挨着），「查看」模式下只看、拖动平移。
// 放大时只请求看得见的那一块，按屏幕上实际需要的像素传，所以放大后是清楚的而不是糊的。
// 急停：Ctrl+Alt+Esc（Mac ⌃⌥⎋）立刻停止操作。被看的电脑四周会亮一圈边框。

import * as api from "./api.js";
import { t } from "./i18n.js";

const $ = (id) => document.getElementById(id);
let ctx; // main.js 给的：stage、mode()、devices()、rects()、view()、toast()、escKey()、control(dev)
let enabled = false;
const tiles = new Map(); // "电脑/屏" → { dev, display, el, canvas, base, region, cursor, want, err, errAt }
let syncTimer = 0;

const keyOf = (dev, display) => `${dev}/${display}`;
const dpr = () => Math.min(2, window.devicePixelRatio || 1);
const store = {
  get: (k) => { try { return localStorage.getItem(k); } catch { return null; } },
  set: (k, v) => { try { localStorage.setItem(k, v); } catch {} },
};

export function init(c) {
  ctx = c;
  const saved = store.get("ul.live");
  enabled = saved === "1";
  api.subscribeFrames(onFrame);
  buildViewer();
  const btn = $("live-btn");
  btn.addEventListener("click", () => setEnabled(!enabled, true));
  $("live-cta").addEventListener("click", () => setEnabled(true, true));
  reflect();
  // 用户还没自己开关过：本机能截屏（Windows 总是可以，Mac 已经给过权限）就默认打开，
  // 这样总览第一次打开看到的就是真画面；Mac 没权限时不弹框，标题下给「打开实时画面」，点了才请求
  if (saved === null) {
    api.screenPermission(false).then((ok) => {
      if (!ok || store.get("ul.live") !== null) return;
      enabled = true;
      reflect();
      sync();
    });
  }
  // 被拒绝的（对方没开协同、没给权限）隔一会儿再试，那边改好了这边自己就出来了
  setInterval(() => {
    if (!enabled) return; // 实时画面关着：什么都不做
    for (const [k, tl] of tiles) {
      if (!tl.err || (tl.err === "offline" ? !tl.online : Date.now() - tl.errAt <= 8000)) continue;
      tl.err = tl.want = null;
      // 大图开着的那块由看屏界面自己要画面
      if (viewer.open && viewer.key === k) (viewer.want = null), requestViewer();
    }
    sync();
  }, 4000);
}

function reflect() {
  const btn = $("live-btn");
  btn.setAttribute("aria-pressed", String(enabled));
  btn.title = t(enabled ? "liveOffTip" : "liveOnTip");
  btn.querySelector("span").textContent = t("live");
  document.body.classList.toggle("live-on", enabled);
}

// 打开「实时画面」= 用户选择开启这个可选功能：这时才请求本机（Mac）的屏幕录制权限
async function setEnabled(on, ask) {
  enabled = on;
  store.set("ul.live", on ? "1" : "0");
  reflect();
  if (on && ask && !(await api.screenPermission(true))) {
    ctx.toast(t("screenPermLocal"), 7000, { label: t("permissionOpen"), run: openSettingsThenOfferRelaunch });
  }
  if (!on) for (const tl of tiles.values()) stop(tl), (tl.base = tl.region = null), paintTile(tl);
  sync();
}

// Mac 的屏幕录制允许后要重开软件才生效：打开系统设置，等人回到面板时给一个「重新打开」
function openSettingsThenOfferRelaunch() {
  api.openScreenSettings();
  const back = () => {
    window.removeEventListener("focus", back);
    api.screenPermission(false).then((ok) => {
      if (!ok) ctx.toast(t("screenPermRelaunch"), 15000, { label: t("relaunch"), run: api.relaunch });
    });
  };
  setTimeout(() => window.addEventListener("focus", back), 800);
}

// build() 每次重建屏幕元素时调用：给屏加上画布
export function decorate(el, r, d) {
  const k = keyOf(d.id, d.displays[r.di].id);
  let tl = tiles.get(k);
  if (!tl) {
    tl = { dev: d.id, display: d.displays[r.di].id, base: null, region: null, cursor: null, want: null, err: null, errAt: 0 };
    tiles.set(k, tl);
  }
  tl.el = el;
  tl.rect = r;
  tl.local = d.local;
  tl.online = d.online;
  tl.canvas = document.createElement("canvas");
  tl.canvas.className = "live";
  tl.cur = document.createElement("span");
  tl.cur.className = "rcursor";
  tl.msg = document.createElement("span");
  tl.msg.className = "live-msg";
  el.querySelector(".art").after(tl.canvas, tl.cur, tl.msg);
  paintTile(tl);
  showErr(tl);
}

// 地图视角变了、换页了、开关变了：重新算每块屏要多清楚的画面（合并在一起，最多 4 次/秒）
export function sync() {
  if (syncTimer) return;
  syncTimer = setTimeout(() => ((syncTimer = 0), syncNow()), 250);
}

function syncNow() {
  const on = enabled && ctx.mode() === "overview";
  const v = ctx.view();
  const box = ctx.stage.getBoundingClientRect();
  const alive = new Set(ctx.rects().map((r) => r.id));
  for (const [k, tl] of tiles) {
    if (!alive.has(k)) {
      stop(tl);
      tiles.delete(k);
      continue;
    }
    if (viewer.open && viewer.key === k) continue; // 正在大图里看的那块由看屏界面管
    const r = tl.rect;
    const x = v.ox + r.x * v.scale;
    const y = v.oy + r.y * v.scale;
    const w = r.w * v.scale;
    const h = r.h * v.scale;
    const visible = x < box.width && y < box.height && x + w > 0 && y + h > 0 && w > 24;
    // 那台电脑回来了：「不在线」的提示要消失
    if (tl.err === "offline" && tl.online) (tl.err = null), showErr(tl);
    if (!on || !visible || !tl.online || tl.err) {
      stop(tl);
      continue;
    }
    // 按屏幕上实际占的像素要，取 64 的整数倍，避免缩放时频繁换清晰度
    const step = (n) => Math.max(128, Math.min(1280, Math.ceil((n * dpr()) / 64) * 64));
    start(tl, { maxW: step(w), maxH: step(h), fps: 6, region: null });
  }
  document.body.classList.toggle("live-on", enabled);
}

function start(tl, want) {
  if (tl.want && JSON.stringify(tl.want) === JSON.stringify(want)) return;
  tl.want = want;
  api.watchScreen(tl.dev, tl.display, want);
}

function stop(tl) {
  if (!tl.want) return;
  tl.want = null;
  api.unwatchScreen(tl.dev, tl.display);
}

// —— 收画面 ——
async function onFrame(head, blob) {
  const tl = tiles.get(keyOf(head.dev, head.display));
  let bmp = null;
  try {
    bmp = await createImageBitmap(blob);
  } catch {}
  if (bmp && tl) {
    if (head.region) {
      tl.region?.bmp.close?.();
      tl.region = { bmp, r: head.region };
    } else {
      tl.base?.close?.();
      tl.base = bmp;
      tl.region?.bmp.close?.();
      tl.region = null;
    }
    tl.cursor = head.cursor;
    if (tl.err) (tl.err = null), showErr(tl);
    paintTile(tl);
    if (viewer.open && viewer.key === keyOf(head.dev, head.display)) {
      if (viewer.err) setViewerMsg(""); // 画面回来了
      drawViewer();
    }
  } else if (bmp) bmp.close?.();
  api.frameAck(head.dev, head.display); // 画完再确认：对方据此发下一帧，慢了自动降帧
}

function paintTile(tl) {
  const c = tl.canvas;
  if (!c) return;
  const has = !!tl.base && enabled;
  tl.el.classList.toggle("live", has);
  if (!has) return;
  if (c.width !== tl.base.width || c.height !== tl.base.height) {
    c.width = tl.base.width;
    c.height = tl.base.height;
  }
  c.getContext("2d").drawImage(tl.base, 0, 0);
  const cur = tl.cursor;
  tl.cur.hidden = !cur;
  if (cur) tl.cur.style.transform = `translate(${cur[0] * 100}cqw, ${cur[1] * 100}cqh)`;
}

function showErr(tl) {
  if (!tl.msg) return;
  const text = tl.err ? t(ERR_TEXT[tl.err] ?? "liveErr", { name: deviceName(tl.dev) }) : "";
  tl.msg.textContent = text;
  tl.msg.hidden = !text;
  tl.el.classList.toggle("live-err", !!text);
}

const ERR_TEXT = { collabOff: "liveErrCollab", permission: "liveErrPerm", offline: "liveErrOffline", noDisplay: "liveErr", oldVersion: "liveErrOld", bluetooth: "liveErrBt" };
const deviceName = (id) => ctx.devices().find((d) => d.id === id)?.name ?? id;

// 核心库的通知
export function onEngine(n) {
  switch (n.type) {
    case "watchError": {
      const tl = tiles.get(keyOf(n.dev, n.display));
      if (tl) {
        tl.err = n.reason;
        tl.errAt = Date.now();
        tl.want = null;
        showErr(tl);
      }
      if (viewer.open && viewer.key === keyOf(n.dev, n.display)) setViewerMsg(t(ERR_TEXT[n.reason] ?? "liveErr", { name: deviceName(n.dev) }), true);
      return;
    }
    case "viewEnded":
      if (viewer.open && viewer.dev === n.dev && viewer.mode === "operate") {
        viewer.operating = false;
        if (n.reason === "collabOff") {
          setMode("look");
          setViewerMsg(t("liveErrCollab", { name: deviceName(n.dev) }));
        } else if (n.reason === "released") {
          setMode("look"); // 急停：回到只看
        }
      }
      return;
    case "screenPermissionNeeded":
      return ctx.toast(t("screenPermAsked", { name: n.by }), 9000, { label: t("permissionOpen"), run: openSettingsThenOfferRelaunch });
    case "watched":
      document.body.classList.toggle("watched", n.names.length > 0);
      if (n.names.length) ctx.toast(t("watchedBy", { name: n.names.join(t("listSep")) }), 3500);
      return;
  }
}

// —— 看屏：大图、缩放平移、直接操作 ——
const viewer = { open: false, key: null, dev: null, display: null, mode: "operate", z: 1, px: 0, py: 0, W: 0, H: 0, operating: false, want: null };

function buildViewer() {
  const v = document.createElement("div");
  v.id = "viewer";
  v.className = "viewer";
  v.hidden = true;
  v.innerHTML = `
    <canvas id="vcanvas" tabindex="0"></canvas>
    <div class="vbar glass" role="toolbar">
      <button class="icon-btn" id="v-close"><svg viewBox="0 0 20 20"><path d="M6 6l8 8M14 6l-8 8"/></svg></button>
      <span class="vtitle" id="v-title"></span>
      <span class="tool-sep"></span>
      <div class="seg" role="radiogroup">
        <button role="radio" data-m="operate" id="v-op"><svg viewBox="0 0 20 20"><path d="M6 3.5v12l3.2-3 2.3 5 2-.9-2.3-4.9H15z"/></svg><span></span></button>
        <button role="radio" data-m="look" id="v-look"><svg viewBox="0 0 20 20"><path d="M2.5 10s2.8-5 7.5-5 7.5 5 7.5 5-2.8 5-7.5 5-7.5-5-7.5-5z"/><circle cx="10" cy="10" r="2.2"/></svg><span></span></button>
      </div>
      <span class="tool-sep"></span>
      <button class="icon-btn" id="v-out"><svg viewBox="0 0 20 20"><path d="M5 10h10"/></svg></button>
      <span class="zoom-level" id="v-zoom"></span>
      <button class="icon-btn" id="v-in"><svg viewBox="0 0 20 20"><path d="M5 10h10M10 5v10"/></svg></button>
      <button class="icon-btn" id="v-fit"><svg viewBox="0 0 20 20"><path d="M4 8V4h4M12 4h4v4M16 12v4h-4M8 16H4v-4"/></svg></button>
      <span class="tool-sep"></span>
      <button class="icon-btn" id="v-shot"><svg viewBox="0 0 20 20"><path d="M3.5 7.2c0-.9.7-1.6 1.6-1.6h1.6l1.1-1.6h4.4l1.1 1.6h1.6c.9 0 1.6.7 1.6 1.6v6.6c0 .9-.7 1.6-1.6 1.6H5.1c-.9 0-1.6-.7-1.6-1.6z"/><circle cx="10" cy="10.4" r="2.6"/></svg></button>
      <button class="btn small" id="v-take"></button>
    </div>
    <p class="vhint" id="v-hint"></p>
    <p class="vmsg glass" id="v-msg" role="status" hidden></p>`;
  ctx.stage.append(v);
  $("v-close").addEventListener("click", close);
  $("v-op").addEventListener("click", () => (store.set("ul.viewMode", "operate"), setMode("operate")));
  $("v-look").addEventListener("click", () => (store.set("ul.viewMode", "look"), setMode("look")));
  $("v-in").addEventListener("click", () => zoomAt(1.25));
  $("v-out").addEventListener("click", () => zoomAt(1 / 1.25));
  $("v-fit").addEventListener("click", fit);
  $("v-take").addEventListener("click", () => ctx.control(viewer.dev));
  $("v-shot").addEventListener("click", () => ctx.shot(viewer.dev, viewer.display, $("v-shot")));
  // 看屏里的鼠标、滚轮、按键都不能漏到下面的地图上（否则地图跟着平移、缩放）
  for (const t of ["pointerdown", "wheel", "keydown", "keyup"]) v.addEventListener(t, (e) => e.stopPropagation());
  const c = $("vcanvas");
  c.addEventListener("pointerdown", onDown);
  c.addEventListener("pointermove", onMove);
  c.addEventListener("pointerup", onUp);
  c.addEventListener("pointercancel", onUp);
  c.addEventListener("contextmenu", (e) => e.preventDefault());
  c.addEventListener("dblclick", (e) => viewer.mode === "look" && zoomAt(viewer.z < 1.9 ? 2 : 1 / viewer.z, ...local(e)));
  c.addEventListener("wheel", onWheel, { passive: false });
  c.addEventListener("keydown", onKey);
  c.addEventListener("keyup", onKey);
  // 焦点在大图的按钮上（刚点过「查看」「操作」）时，Esc 也能回到总览
  $("viewer").addEventListener("keydown", (e) => {
    if (e.target === c || e.key !== "Escape" || e.ctrlKey || e.altKey || viewer.mode === "operate") return;
    e.preventDefault();
    close();
  });
  c.addEventListener("blur", endOperate);
  window.addEventListener("blur", endOperate);
  new ResizeObserver(() => viewer.open && (layout(), drawViewer())).observe(v);
}

function deviceOf(dev) {
  return ctx.devices().find((d) => d.id === dev);
}

// 文件拖到打开的大图上：画面里的哪个位置（不在画面上返回 null）
export function dropTarget(x, y) {
  if (!viewer.open) return null;
  const c = $("vcanvas");
  const b = c.getBoundingClientRect();
  if (x < b.left || y < b.top || x >= b.right || y >= b.bottom) return null;
  const n = norm({ clientX: x, clientY: y });
  if (!inside(n)) return null;
  return { dev: viewer.dev, display: viewer.display, nx: n[0], ny: n[1], el: c };
}

export function isOpen() {
  return viewer.open;
}

// 点了地图上的某块屏
export async function open(r) {
  const d = deviceOf(r.dev);
  const s = d.displays[r.di];
  if (!d.online) return ctx.toast(t("controlOffline", { name: d.name }));
  if (!enabled) await setEnabled(true, true);
  Object.assign(viewer, { open: true, key: keyOf(d.id, s.id), dev: d.id, display: s.id, aspect: s.width / s.height, z: 1, operating: false, want: null });
  $("viewer").hidden = false;
  document.body.classList.add("viewing");
  $("v-title").textContent = d.displays.length > 1 ? `${d.name} · ${s.name}` : d.name;
  $("v-take").textContent = t("liveTake");
  $("v-take").title = t("controlTip", { name: d.name });
  $("v-take").hidden = d.local;
  $("v-op").querySelector("span").textContent = t("liveOperate");
  $("v-look").querySelector("span").textContent = t("liveLook");
  $("v-op").disabled = d.local; // 在画面上操作自己会无限套娃
  $("v-op").title = d.local ? t("liveOperateLocal") : t("liveOperateTip");
  $("v-look").title = t("liveLookTip");
  $("v-shot").title = t("shotScreenTip", { name: d.name });
  $("v-shot").setAttribute("aria-label", $("v-shot").title);
  for (const [id, k] of [["v-close", "liveClose"], ["v-in", "zoomIn"], ["v-out", "zoomOut"], ["v-fit", "fit"]]) {
    $(id).title = t(k);
    $(id).setAttribute("aria-label", t(k));
  }
  setViewerMsg("");
  const tl = tiles.get(viewer.key);
  if (tl?.err) setViewerMsg(t(ERR_TEXT[tl.err] ?? "liveErr", { name: d.name }), true);
  if (tl) (tl.err = null), (tl.want = null);
  // 默认先「查看」：鼠标一进画面就发过去容易误操作；点过「操作」以后记住这个选择
  setMode(d.local ? "look" : store.get("ul.viewMode") === "operate" ? "operate" : "look");
  layout();
  fit();
  $("vcanvas").focus();
}

export function close() {
  if (!viewer.open) return;
  endOperate();
  if (viewer.dev && viewer.mode === "operate") api.viewInput(viewer.dev, { type: "arm", on: false });
  viewer.open = false;
  $("viewer").hidden = true;
  document.body.classList.remove("viewing");
  const tl = tiles.get(viewer.key);
  if (tl) tl.want = null; // 回到地图的低清画面
  sync();
}

function setMode(m) {
  if (m === "operate" && deviceOf(viewer.dev)?.local) m = "look";
  if (m !== "operate") endOperate();
  // 「操作」期间核心就认急停 Ctrl+Alt+Esc（Windows 会把它当 Alt+Esc 吞掉，面板收不到）
  if (viewer.dev && (m === "operate" || viewer.mode === "operate")) api.viewInput(viewer.dev, { type: "arm", on: m === "operate" });
  viewer.mode = m;
  for (const b of document.querySelectorAll("#viewer .seg button")) b.setAttribute("aria-checked", String(b.dataset.m === m));
  $("viewer").classList.toggle("operate", m === "operate");
  $("v-hint").textContent = t(m === "operate" ? "liveHintOperate" : "liveHintLook", { key: ctx.escKey(), mod: /Mac/.test(navigator.platform) ? "⌘" : "Ctrl" });
  drawViewer();
}

// err：看不到画面的原因，画面一来就收起
function setViewerMsg(text, err = false) {
  viewer.err = err;
  $("v-msg").textContent = text;
  $("v-msg").hidden = !text;
}

// 画面区域：W×H（CSS 像素），图片位置 px,py，宽 picW = fitW × z
function layout() {
  const c = $("vcanvas");
  const box = $("viewer").getBoundingClientRect();
  viewer.W = box.width;
  viewer.H = box.height;
  c.width = Math.round(box.width * dpr());
  c.height = Math.round(box.height * dpr());
  const pad = 28;
  const top = 64;
  const bottom = 40;
  viewer.fitW = Math.max(50, Math.min(box.width - pad * 2, (box.height - top - bottom) * viewer.aspect));
  viewer.top = top;
  viewer.bottom = bottom;
  const s = deviceOf(viewer.dev)?.displays.find((x) => x.id === viewer.display);
  const px = (s?.width ?? 1920) * (deviceOf(viewer.dev)?.os === "macos" ? 2 : 1);
  viewer.maxZ = Math.max(2, Math.min(16, (px * 4) / dpr() / viewer.fitW));
}

function fit() {
  viewer.z = 1;
  const w = viewer.fitW;
  const h = w / viewer.aspect;
  viewer.px = (viewer.W - w) / 2;
  viewer.py = viewer.top + (viewer.H - viewer.top - viewer.bottom - h) / 2;
  changed();
}

function zoomAt(f, mx = viewer.W / 2, my = viewer.H / 2) {
  // 最多放大到对方的 1 个像素占 4 个屏幕点（再大只是更糊）
  const z = Math.max(0.5, Math.min(viewer.maxZ ?? 8, viewer.z * f));
  const k = z / viewer.z;
  viewer.px = mx - (mx - viewer.px) * k;
  viewer.py = my - (my - viewer.py) * k;
  viewer.z = z;
  changed();
}

function panBy(dx, dy) {
  viewer.px += dx;
  viewer.py += dy;
  changed();
}

// 镜头变了：限制别把画面整个拖出去，重画，按看得见的部分重新要画面
let wantTimer = 0;
function changed() {
  const w = viewer.fitW * viewer.z;
  const h = w / viewer.aspect;
  const keep = 80;
  viewer.px = Math.min(viewer.W - keep, Math.max(keep - w, viewer.px));
  viewer.py = Math.min(viewer.H - keep, Math.max(keep - h, viewer.py));
  $("v-zoom").textContent = `${Math.round(viewer.z * 100)}%`;
  drawViewer();
  clearTimeout(wantTimer);
  wantTimer = setTimeout(requestViewer, 120);
}

function picRect() {
  const w = viewer.fitW * viewer.z;
  return { x: viewer.px, y: viewer.py, w, h: w / viewer.aspect };
}

function requestViewer() {
  if (!viewer.open) return;
  const p = picRect();
  const x0 = Math.max(0, -p.x / p.w);
  const y0 = Math.max(0, -p.y / p.h);
  const x1 = Math.min(1, (viewer.W - p.x) / p.w);
  const y1 = Math.min(1, (viewer.H - p.y) / p.h);
  const zoomed = x0 > 0.002 || y0 > 0.002 || x1 < 0.998 || y1 < 0.998;
  const region = zoomed ? [x0, y0, x1 - x0, y1 - y0].map((v) => Math.round(v * 1000) / 1000) : null;
  const visW = (x1 - x0) * p.w;
  const visH = (y1 - y0) * p.h;
  const cap = (n) => Math.max(160, Math.min(3840, Math.ceil((n * dpr()) / 32) * 32));
  const want = { maxW: cap(visW), maxH: cap(visH), fps: 30, region };
  if (JSON.stringify(want) === JSON.stringify(viewer.want)) return;
  viewer.want = want;
  api.watchScreen(viewer.dev, viewer.display, want);
}

function drawViewer() {
  if (!viewer.open) return;
  const c = $("vcanvas");
  const g = c.getContext("2d");
  const k = dpr();
  g.setTransform(k, 0, 0, k, 0, 0);
  g.clearRect(0, 0, viewer.W, viewer.H);
  const p = picRect();
  const radius = Math.min(10, p.w / 40);
  g.save();
  g.shadowColor = "rgba(10,10,30,.35)";
  g.shadowBlur = 40;
  g.shadowOffsetY = 18;
  g.fillStyle = "#111";
  g.beginPath();
  g.roundRect(p.x, p.y, p.w, p.h, radius);
  g.fill();
  g.restore();
  g.save();
  g.beginPath();
  g.roundRect(p.x, p.y, p.w, p.h, radius);
  g.clip();
  const tl = tiles.get(viewer.key);
  g.imageSmoothingQuality = "high";
  if (tl?.base) g.drawImage(tl.base, p.x, p.y, p.w, p.h);
  if (tl?.region) {
    const r = tl.region.r;
    g.drawImage(tl.region.bmp, p.x + r[0] * p.w, p.y + r[1] * p.h, r[2] * p.w, r[3] * p.h);
  }
  // 对方的光标（自己在操作时，看自己的光标就够了）
  if (tl?.cursor && !(viewer.mode === "operate" && viewer.hover)) {
    const cx = p.x + tl.cursor[0] * p.w;
    const cy = p.y + tl.cursor[1] * p.h;
    g.beginPath();
    g.arc(cx, cy, 5, 0, Math.PI * 2);
    g.fillStyle = "rgba(255,255,255,.95)";
    g.strokeStyle = "rgba(0,0,0,.55)";
    g.lineWidth = 1.5;
    g.fill();
    g.stroke();
  }
  g.restore();
}

function local(e) {
  const b = $("vcanvas").getBoundingClientRect();
  return [e.clientX - b.left, e.clientY - b.top];
}

function norm(e) {
  const [x, y] = local(e);
  const p = picRect();
  return [(x - p.x) / p.w, (y - p.y) / p.h];
}

const inside = ([nx, ny]) => nx >= 0 && ny >= 0 && nx < 1 && ny < 1;
const BUTTON = { 0: 0, 2: 1, 1: 2, 3: 3, 4: 4 }; // 浏览器的键号 → 核心的（0 左 1 右 2 中）

let drag = null;
let pending = null;
let pendingFrame = 0;

function sendPoint(n) {
  pending = n;
  if (pendingFrame) return;
  // 每帧最多发一次位置，够跟手又不刷屏
  pendingFrame = requestAnimationFrame(() => {
    pendingFrame = 0;
    if (!pending || viewer.mode !== "operate") return;
    api.viewInput(viewer.dev, { type: "point", display: viewer.display, nx: pending[0], ny: pending[1] });
    viewer.operating = true;
    pending = null;
  });
}

function flushPoint(n) {
  cancelAnimationFrame(pendingFrame);
  pendingFrame = 0;
  pending = null;
  api.viewInput(viewer.dev, { type: "point", display: viewer.display, nx: n[0], ny: n[1] });
  viewer.operating = true;
}

function onDown(e) {
  $("vcanvas").focus();
  const n = norm(e);
  if (viewer.mode === "operate" && inside(n)) {
    e.preventDefault();
    $("vcanvas").setPointerCapture(e.pointerId);
    flushPoint(n);
    api.viewInput(viewer.dev, { type: "button", b: BUTTON[e.button] ?? 0, down: true });
    drag = { op: true };
    return;
  }
  // 查看模式（或点在画面外）：拖动平移
  $("vcanvas").setPointerCapture(e.pointerId);
  drag = { op: false, x: e.clientX, y: e.clientY };
  $("viewer").classList.add("panning");
}

function onMove(e) {
  const n = norm(e);
  const over = inside(n);
  if (viewer.hover !== over) {
    viewer.hover = over;
    drawViewer();
  }
  if (drag && !drag.op) {
    panBy(e.clientX - drag.x, e.clientY - drag.y);
    drag.x = e.clientX;
    drag.y = e.clientY;
    return;
  }
  if (viewer.mode === "operate" && (over || drag?.op)) sendPoint([Math.min(0.9999, Math.max(0, n[0])), Math.min(0.9999, Math.max(0, n[1]))]);
}

function onUp(e) {
  if (drag?.op) {
    flushPoint(norm(e).map((v) => Math.min(0.9999, Math.max(0, v))));
    api.viewInput(viewer.dev, { type: "button", b: BUTTON[e.button] ?? 0, down: false });
  }
  drag = null;
  $("viewer").classList.remove("panning");
}

// 滚轮：⌘/Ctrl + 滚轮或双指捏合 = 缩放镜头；操作模式下普通滚动给那台电脑，查看模式下用来平移/缩放
const wheelAcc = { x: 0, y: 0 };
function onWheel(e) {
  e.preventDefault();
  const [mx, my] = local(e);
  // 鼠标滚轮一格 deltaY≈100，捏合是很多个小值：每次最多放大/缩小 25%，两种都顺手
  const step = (k) => Math.min(1.25, Math.max(0.8, Math.exp(-e.deltaY * k)));
  if (e.ctrlKey || e.metaKey) return zoomAt(step(0.01), mx, my);
  if (viewer.mode === "look") {
    const trackpad = e.deltaMode === 0 && (e.deltaX !== 0 || !Number.isInteger(e.deltaY) || Math.abs(e.deltaY) < 40);
    return trackpad ? panBy(-e.deltaX, -e.deltaY) : zoomAt(step(0.0025), mx, my);
  }
  if (!inside(norm(e))) return;
  // 换成 1/120 格：鼠标滚一格浏览器给 100 像素左右
  const k = e.deltaMode === 1 ? 40 : e.deltaMode === 2 ? 400 : 1.2;
  wheelAcc.x += -e.deltaX * k;
  wheelAcc.y += -e.deltaY * k;
  const dx = Math.trunc(wheelAcc.x);
  const dy = Math.trunc(wheelAcc.y);
  if (!dx && !dy) return;
  wheelAcc.x -= dx;
  wheelAcc.y -= dy;
  if (!viewer.operating) flushPoint(norm(e));
  api.viewInput(viewer.dev, { type: "wheel", dx, dy });
}

const held = new Set();
function onKey(e) {
  const down = e.type === "keydown";
  // 急停：Ctrl+Alt+Esc
  if (down && e.code === "Escape" && e.ctrlKey && e.altKey) {
    e.preventDefault();
    setMode("look");
    return ctx.toast(t("liveStopped"), 2500);
  }
  if (viewer.mode !== "operate") {
    if (!down) return;
    if (e.key === "Escape") close();
    else if (e.key === "+" || e.key === "=") zoomAt(1.25);
    else if (e.key === "-") zoomAt(1 / 1.25);
    else if (e.key === "0") fit();
    else return;
    e.preventDefault();
    return;
  }
  const hid = HID[e.code];
  if (hid == null) return;
  e.preventDefault();
  e.stopPropagation();
  if (down && e.repeat && held.has(hid)) return; // 对方系统自己会连发
  if (down) held.add(hid);
  else if (!held.delete(hid)) return;
  if (!viewer.operating) {
    // 还没在画面上动过鼠标：先接管（光标停在原处所在的屏中间）
    flushPoint([0.5, 0.5]);
  }
  api.viewInput(viewer.dev, { type: "key", hid, down });
  // Mac 上按着 ⌘ 时，浏览器不报别的键的松开：⌘ 一松就把它们都松掉，不然对方那边一直按着
  if (!down && (hid === 0xe3 || hid === 0xe7)) {
    for (const h of [...held]) {
      if (h >= 0xe0) continue;
      held.delete(h);
      api.viewInput(viewer.dev, { type: "key", hid: h, down: false });
    }
  }
}

// 离开操作（切到查看、关掉、窗口失去焦点）：松开所有键，对方收回自己的键鼠
function endOperate() {
  held.clear();
  // 还没发出去的位置、还按着的鼠标键都作废：不然松手那一下又会把那台接管过来
  cancelAnimationFrame(pendingFrame);
  pendingFrame = 0;
  pending = null;
  if (drag?.op) drag = null;
  if (viewer.operating && viewer.dev) api.viewInput(viewer.dev, { type: "end" });
  viewer.operating = false;
}

// KeyboardEvent.code → USB HID 键码（和核心 keymap.rs 一致）
const HID = (() => {
  const m = {};
  "ABCDEFGHIJKLMNOPQRSTUVWXYZ".split("").forEach((c, i) => (m[`Key${c}`] = 0x04 + i));
  "1234567890".split("").forEach((c, i) => (m[`Digit${c}`] = 0x1e + i));
  Object.assign(m, {
    Enter: 0x28, Escape: 0x29, Backspace: 0x2a, Tab: 0x2b, Space: 0x2c, Minus: 0x2d, Equal: 0x2e, BracketLeft: 0x2f, BracketRight: 0x30,
    Backslash: 0x31, IntlHash: 0x32, Semicolon: 0x33, Quote: 0x34, Backquote: 0x35, Comma: 0x36, Period: 0x37, Slash: 0x38, CapsLock: 0x39,
    PrintScreen: 0x46, ScrollLock: 0x47, Pause: 0x48, Insert: 0x49, Home: 0x4a, PageUp: 0x4b, Delete: 0x4c, End: 0x4d, PageDown: 0x4e,
    ArrowRight: 0x4f, ArrowLeft: 0x50, ArrowDown: 0x51, ArrowUp: 0x52, NumLock: 0x53, NumpadDivide: 0x54, NumpadMultiply: 0x55,
    NumpadSubtract: 0x56, NumpadAdd: 0x57, NumpadEnter: 0x58, NumpadDecimal: 0x63, IntlBackslash: 0x64, ContextMenu: 0x65, NumpadEqual: 0x67,
    IntlRo: 0x87, KanaMode: 0x88, IntlYen: 0x89, Convert: 0x8a, NonConvert: 0x8b, Lang1: 0x90, Lang2: 0x91,
    ControlLeft: 0xe0, ShiftLeft: 0xe1, AltLeft: 0xe2, MetaLeft: 0xe3, ControlRight: 0xe4, ShiftRight: 0xe5, AltRight: 0xe6, MetaRight: 0xe7,
    OSLeft: 0xe3, OSRight: 0xe7,
  });
  for (let i = 1; i <= 12; i++) m[`F${i}`] = 0x3a + i - 1;
  for (let i = 13; i <= 24; i++) m[`F${i}`] = 0x68 + i - 13;
  "1234567890".split("").forEach((c, i) => (m[`Numpad${c}`] = 0x59 + i));
  return m;
})();
