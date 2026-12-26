import * as api from "./api.js";
import { t, apply, setLang, lang, languages, load as loadLocales } from "./i18n.js";
import { adjacency, isolated, reconnect, normalize, defaultRects, displayRects, deviceRects, positionsOf, baseSize, inches, shift, liveSnap, overlaps, snapGroup } from "./layout.js";
import * as live from "./live.js";
import * as drop from "./drop.js";

// 「3 小时前」：离线电脑上次在线的时间
function ago(ms) {
  const s = Math.max(0, (Date.now() - ms) / 1000);
  const rtf = new Intl.RelativeTimeFormat(lang, { numeric: "auto", style: "short" });
  if (s < 60) return rtf.format(0, "second");
  if (s < 3600) return rtf.format(-Math.round(s / 60), "minute");
  if (s < 86400) return rtf.format(-Math.round(s / 3600), "hour");
  return rtf.format(-Math.round(s / 86400), "day");
}

const $ = (id) => document.getElementById(id);
const stage = $("stage");

const OS_LABEL = { windows: "Windows", macos: "macOS" };
const MIN_SCALE = 0.01;
const MAX_SCALE = 0.6;

let devices = [];
let rects = []; // 每块显示器一个矩形：{ id, dev, di, x, y, w, h }
let saved = "";
let selected = new Set(); // 选中的电脑 id（Shift/⌘ 可多选）
let focus = null; // 侧栏「鼠标走向」显示哪台
let groups = []; // [{ id, name, members: [电脑 id] }]，组内一起移动
let disabled = new Set(); // 被手动断开的连接，"屏id|屏id"
let away = new Set(); // 标成「给别的电脑用」的屏（显示器切到了另一台电脑），"电脑/屏"
let pinned = {}; // 同一块显示器接在几台电脑上时「仅给某台电脑用」：型号（monitorKey）→ 电脑 id。没有 = 自动
let view = { scale: 0.1, ox: 0, oy: 0 };
let autoFit = true; // 用户没动过视角时，窗口变化自动适配
let collab = false;
let stageBox = { left: 0, top: 0 }; // 缓存，避免滚轮事件里强制排版
// 两个页面共用一张画布：排列（摆放、谁挨着谁）和总览（看全局、直接操控所有电脑）。各记各的视角。
const VIEWS = ["arrange", "overview"];
let mode = "arrange";
const cams = {};

async function init() {
  if (api.inTauri) document.body.classList.add("native");
  await setupLang();
  devices = await api.listDevices();
  const stored = await api.loadLayout();
  groups = loadGroups(stored);
  disabled = new Set(stored?.links?.disabled ?? []);
  away = new Set(stored?.away ?? []);
  pinned = { ...(stored?.pinned ?? {}) };
  rects = mergeLayout(stored, devices);
  saved = key();
  resetHistory();
  upgradeLayout(stored);
  focus = devices.find((d) => d.local)?.id ?? devices[0]?.id;
  selected = new Set([focus]);
  setCollab(await api.getCollabMode(), false);
  api.onCollabModeChanged((on) => setCollab(on, false));
  api.onPanelShown(reloadIfClean);
  api.onPanelShown(() => api.refreshPerms());
  window.addEventListener("focus", reloadIfClean);
  maybeTrayHint();
  setupPairing();
  api.onEngine(onEngine);
  renderNearby();
  refreshPermission();
  setupWelcome();
  if (!api.inTauri) setupFakeTray();
  setupMap();
  setupMonMenu();
  const pb = $("pref-border");
  pb.checked = await api.getBorderPref();
  pb.addEventListener("change", () => api.setBorderPref(pb.checked));
  const pg = $("pref-game-edge");
  pg.checked = await api.getGameEdge();
  pg.addEventListener("change", () => api.setGameEdge(pg.checked));
  setupSwitchPrefs();
  // 保持唤醒（默认开）、一起锁屏（默认关）：所有电脑共用
  const shared = await api.sharedPrefs();
  const pk = $("pref-keep-awake");
  pk.checked = shared.keepAwake !== false;
  pk.addEventListener("change", () => api.setSharedPref("keepAwake", pk.checked));
  // 自动更新（默认开，所有电脑共用）
  const pu = $("pref-auto-update");
  pu.checked = shared.autoUpdate !== false;
  pu.addEventListener("change", () => api.setSharedPref("autoUpdate", pu.checked));
  $("update-btn").addEventListener("click", async () => {
    $("update-btn").disabled = true;
    const r = await api.updateNow("latest");
    if (r && !r.ok && r.error !== "busy") showToast(t("updateFailed", { why: updateWhy(r.error) }), 5000);
    renderUpdate();
  });
  const pl = $("pref-lock-together");
  pl.checked = shared.lockTogether === true;
  pl.addEventListener("change", () => api.setSharedPref("lockTogether", pl.checked));
  // 显示器操控：只读 / 读写（默认读写，所有电脑共用）
  setMonMode(shared.monitorControl);
  // 刷新显示器：主页工具栏上，只读时灰掉
  $("refresh-mon").addEventListener("click", async () => {
    const b = $("refresh-mon");
    b.disabled = true;
    b.classList.add("spin");
    await api.refreshMonitors();
    showToast(t("refreshMonitorsDone"), 4000);
    // 切输入 + 降分辨率再拉回大约要 8 秒，这期间别重复按
    setTimeout(() => {
      b.classList.remove("spin");
      b.disabled = monMode === "read";
    }, 8000);
  });
  for (const b of document.querySelectorAll("#mon-mode button"))
    b.addEventListener("click", () => {
      setMonMode(b.dataset.mode);
      api.setSharedPref("monitorControl", b.dataset.mode);
    });
  live.init({
    stage,
    mode: () => mode,
    devices: () => devices,
    rects: () => rects,
    view: () => view,
    toast: showToast,
    escKey,
    control: controlFromMap,
    shot: shotToClipboard,
  });
  drop.init({ stage, mode: () => mode, devices: () => devices, rects: () => rects, viewerTarget: live.dropTarget, toast: showToast });
  setupViews();
  fitView();
  render();
  new ResizeObserver(() => {
    stageBox = stage.getBoundingClientRect();
    if (autoFit) fitView();
    schedule();
  }).observe(stage);
}

// 手上正在改（拖屏、调大小、给分组起名）：这时重画会把手里的东西换掉、把改到一半的样子存出去。
// 先记着有通知来过，改完再读
let holding = false; // 正在拖屏或调大小
let refreshLater = false;
const editing = () => holding || !!document.querySelector(".group-input");
function editDone() {
  if (!refreshLater || editing()) return;
  refreshLater = false;
  refreshDevices();
}

// 面板没有未保存的改动时，重新读一遍布局（命令行或别的地方可能改过）
async function reloadIfClean() {
  const dirty = () => key() !== saved || saveTimer || editing();
  if (dirty()) return;
  const stored = await api.loadLayout();
  if (dirty()) return; // 读的这一会儿里用户动了手
  const next = mergeLayout(stored, devices);
  const nextGroups = loadGroups(stored);
  const nextDisabled = new Set(stored?.links?.disabled ?? []);
  const nextAway = new Set(stored?.away ?? []);
  const nextPinned = { ...(stored?.pinned ?? {}) };
  const nextKey = JSON.stringify([positionsOf(next), nextGroups, [...nextDisabled].sort(), [...nextAway].sort(), sortedPins(nextPinned)]);
  if (nextKey === saved) return;
  rects = next;
  groups = nextGroups;
  disabled = nextDisabled;
  away = nextAway;
  pinned = nextPinned;
  saved = key();
  resetHistory();
  upgradeLayout(stored);
  render();
}

// Windows 11 默认把新托盘图标收进「^」里，第一次打开面板时提醒一次
function maybeTrayHint() {
  if (!api.inTauri || !/Windows/.test(navigator.userAgent)) return;
  try {
    if (localStorage.getItem("ul.trayHint")) return;
    localStorage.setItem("ul.trayHint", "1");
  } catch {}
  setTimeout(() => showToast(t("trayHintWin"), 6000), 800);
}

// 分组只留认识的电脑（旧版本或预览数据可能留下不存在的成员）
function loadGroups(stored) {
  const known = new Set(devices.map((d) => d.id));
  return (stored?.groups ?? []).map((g) => ({ ...g, members: (g.members ?? []).filter((m) => known.has(m)) })).filter((g) => g.members.length > 1);
}

const devIndex = (id) => devices.findIndex((d) => d.id === id);
const localDev = () => devices.find((d) => d.local)?.id ?? devices[0]?.id;
const sortedPins = (p) => Object.entries(p).sort(([a], [b]) => (a < b ? -1 : 1));
const key = () => JSON.stringify([positionsOf(rects), groups, [...disabled].sort(), [...away].sort(), sortedPins(pinned)]);
// 参与互联的屏：「给别的电脑用」的屏（标的或自动认出的）占着位置，但不和任何屏相通
const isOff = (r) => away.has(r.id) || !!showsElsewhere(devices[devIndex(r.dev)], devices[devIndex(r.dev)]?.displays[r.di] ?? {});
const inUse = () => rects.filter((r) => !isOff(r));

// 读已保存的布局。v3 存每块屏的位置和大小（实际物理大小，可被用户调过）。
// v1/v2 是按像素记的电脑偏移，单位不同：按实际大小重新排一次。新出现的电脑放到最右边。
function mergeLayout(stored, devs) {
  if (!(stored?.devices?.length || stored?.displays?.length)) return defaultRects(devs);
  const v3 = stored.version >= 3;
  const pos = {};
  if (v3) for (const p of stored.displays ?? []) if (p.w > 0 && p.h > 0) pos[p.id] = p;
  const origins = v3 ? {} : v2Origins(stored, devs);
  if (v3) for (const p of stored.devices ?? []) if (Number.isFinite(p.x)) origins[p.id] = { x: p.x, y: p.y };
  const known = devs.filter((d) => origins[d.id] || d.displays.some((s) => pos[`${d.id}/${s.id}`]));
  let right = Math.max(0, ...displayRects(known, pos, origins).map((r) => r.x + r.w));
  for (const d of devs) {
    if (known.includes(d)) continue;
    const rs = deviceRects(d.displays);
    const minX = Math.min(...rs.map((r) => r.x));
    origins[d.id] = { x: right - minX, y: 0 };
    right += Math.max(...rs.map((r) => r.x + r.w)) - minX;
  }
  return normalize(displayRects(devs, pos, origins), localDev());
}

// 旧版（v2）排列：x/y 是系统像素，和现在按物理尺寸画的单位不同，不能直接拿来用。
// 核心库照 v2 的左右顺序过鼠标，所以这里按同样的左右顺序（看每台电脑的中线）一台挨一台排开、顶边对齐，
// 面板画出来的和实际过鼠标的就是同一套；随后马上存成 v3（见 upgradeLayout）。
function v2Origins(stored, devs) {
  const byId = Object.fromEntries(devs.map((d) => [d.id, d]));
  const cx = [];
  for (const p of stored.devices ?? []) {
    const d = byId[p.id];
    if (!d?.displays.length || !Number.isFinite(p.x)) continue;
    const l = Math.min(...d.displays.map((s) => s.x));
    const r = Math.max(...d.displays.map((s) => s.x + s.width));
    cx.push({ d, c: p.x + (l + r) / 2 });
  }
  cx.sort((a, b) => a.c - b.c);
  const origins = {};
  let right = 0;
  for (const { d } of cx) {
    const rs = deviceRects(d.displays);
    const minX = Math.min(...rs.map((r) => r.x));
    const minY = Math.min(...rs.map((r) => r.y));
    origins[d.id] = { x: right - minX, y: -minY };
    right += Math.max(...rs.map((r) => r.x + r.w)) - minX;
  }
  return origins;
}

// 读到的是旧格式：把面板画出来的这一份存回去，核心库和面板从此用同一份
function upgradeLayout(stored) {
  if (stored && (stored.devices?.length || stored.displays?.length) && !(stored.version >= 3)) api.saveLayout(layoutJson());
}

// —— 两个页面 ——
function viewFromHash() {
  const v = location.hash.slice(1);
  return VIEWS.includes(v) ? v : null;
}

function setupViews() {
  for (const b of document.querySelectorAll(".views button")) b.addEventListener("click", () => setView(b.dataset.view));
  // 左右方向键在切换器里换页（标签页的常规键盘操作）
  $("tab-arrange").parentElement.addEventListener("keydown", (e) => {
    if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
    const next = VIEWS[(VIEWS.indexOf(mode) + 1) % VIEWS.length];
    setView(next);
    $(`tab-${next}`).focus();
  });
  window.addEventListener("hashchange", () => viewFromHash() && setView(viewFromHash(), false));
  api.onOpenView((v) => (v === "ai" ? openAi() : v === "update" ? openSettings() : VIEWS.includes(v) && setView(v)));
  setView(viewFromHash() ?? "arrange", false, true);
}

function setView(next, push = true, first = false) {
  if (next === mode && !first) return;
  if (!first) cams[mode] = { view: { ...view }, autoFit };
  mode = next;
  document.body.classList.toggle("view-arrange", mode === "arrange");
  document.body.classList.toggle("view-overview", mode === "overview");
  for (const b of document.querySelectorAll(".views button")) {
    const on = b.dataset.view === mode;
    b.setAttribute("aria-selected", String(on));
    b.tabIndex = on ? 0 : -1;
  }
  if (push && location.hash !== "#" + mode) history.replaceState(null, "", "#" + mode);
  if (mode !== "overview") live.close();
  live.sync();
  if (first) return;
  guides = [];
  const cam = cams[mode];
  if (cam && !cam.autoFit) {
    view = { ...cam.view };
    autoFit = false;
  } else {
    autoFit = true;
    fitView();
  }
  render();
}

// —— 视角：像地图一样缩放和平移 ——
function fitView(only = rects, maxScale = 0.14) {
  const pad = 56;
  const W = stage.clientWidth;
  const H = stage.clientHeight;
  if (!W || !H || !only.length) return;
  const minX = Math.min(...only.map((r) => r.x));
  const minY = Math.min(...only.map((r) => r.y));
  const maxX = Math.max(...only.map((r) => r.x + r.w));
  const maxY = Math.max(...only.map((r) => r.y + r.h));
  const scale = Math.min((W - pad * 2) / (maxX - minX), (H - pad * 2) / (maxY - minY), maxScale);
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
  // 拖空白处平移；总览里屏不能拖，拖屏也是平移，没动就算点了那块屏
  stage.addEventListener("pointerdown", (e) => {
    if (e.button !== 0 || e.target.closest(".map-tools, .toast")) return;
    const mon = e.target.closest(".monitor");
    if (mon && mode === "arrange") return;
    stage.setPointerCapture(e.pointerId);
    const start = { x: e.clientX, y: e.clientY, ox: view.ox, oy: view.oy };
    let panned = false;
    const move = (ev) => {
      if (!panned && Math.hypot(ev.clientX - start.x, ev.clientY - start.y) < 4) return;
      if (!panned) stage.classList.add("panning");
      panned = true;
      view.ox = start.ox + ev.clientX - start.x;
      view.oy = start.oy + ev.clientY - start.y;
      autoFit = false;
      moving();
      schedule();
    };
    const up = (ev) => {
      stage.classList.remove("panning");
      // 总览里点一块屏 = 打开它的实时画面（可以直接在画面上操作）
      if (!panned && mon && ev.type === "pointerup") live.open(rects.find((x) => x.id === mon.dataset.id));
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
    if (e.target.closest("input, select, textarea, #viewer") || live.isOpen()) return;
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
let linkEls = []; // [{ el, line, e }] 跨电脑的连接点
let bridgeEls = []; // [{ el, b }] 跳过暂时不在的电脑、临时接上的两台之间的虚线

// 光标能不能推进这台：在线、没锁屏/睡着/没授权（核心库的 absent）
const usable = (d) => !!d && (d.local || (d.online && !d.absent));
const skipText = (d) => (!d.online ? offlineText(d) : t(`skip_${d.absent}`));

// 像拔掉一块显示器：某台暂时不在时，它左右（上下）两边挨着它的电脑临时接上（和核心库 geometry.rs 的 routes 一样）。
// 只往右、往下找，每对只画一次；只穿过真挨着的电脑，不跨空白，不穿用户断开的连接
function bridges() {
  const rs = inUse();
  const devOf = (r) => devices[devIndex(r.dev)];
  const touch = (a, b, side) => {
    if (a === b || blocked(a.id, b.id)) return null;
    const ok = side === "right" ? a.x + a.w === b.x : a.y + a.h === b.y;
    if (!ok) return null;
    const lo = side === "right" ? Math.max(a.y, b.y) : Math.max(a.x, b.x);
    const hi = side === "right" ? Math.min(a.y + a.h, b.y + b.h) : Math.min(a.x + a.w, b.x + b.w);
    return hi > lo ? [lo, hi] : null;
  };
  const out = [];
  for (const a of rs) {
    if (!usable(devOf(a))) continue;
    for (const side of ["right", "bottom"]) {
      const walk = (s, via, depth) => {
        if (depth > 8) return;
        for (const c of rs) {
          if (c.dev === a.dev || !touch(s, c, side)) continue;
          if (usable(devOf(c))) {
            // 中间那台不在了，两边直接对上：共享段按 a 和 c 自己的重叠算
            const lo = side === "right" ? Math.max(a.y, c.y) : Math.max(a.x, c.x);
            const hi = side === "right" ? Math.min(a.y + a.h, c.y + c.h) : Math.min(a.x + a.w, c.x + c.w);
            if (hi > lo && !out.some((o) => o.a === a && o.c === c)) out.push({ a, c, side, lo, hi, via });
          } else walk(c, via.includes(c.dev) ? via : [...via, c.dev], depth + 1);
        }
      };
      for (const b of rs) {
        if (b.dev === a.dev || usable(devOf(b)) || !touch(a, b, side)) continue;
        walk(b, [b.dev], 0);
      }
    }
  }
  return out;
}
let frameEls = []; // [{ el, g }] 分组外框
let guideEls = []; // 参考线
let guides = []; // 当前要画的参考线（世界坐标）
let frame = 0;
let zoomText = "";

function schedule() {
  if (!frame) frame = requestAnimationFrame(() => ((frame = 0), place()));
}

function render() {
  applyPins();
  alignTwins();
  build();
  renderSide();
}

function build() {
  stage.querySelectorAll(".monitor").forEach((m) => m.remove());
  els.clear();
  const frag = document.createDocumentFragment();
  // 给别的电脑用的屏先画：同一块显示器的两份叠在一起时，正在用的那份在上面
  for (const r of [...rects].sort((a, b) => isOff(b) - isOff(a))) {
    const d = devices[devIndex(r.dev)];
    const s = d.displays[r.di];
    const n = devIndex(r.dev) + 1;
    const multi = d.displays.length > 1;
    const el = document.createElement("div");
    el.className = `monitor d${r.di}`;
    el.classList.toggle("selected", selected.has(r.dev));
    el.classList.toggle("offline", !usable(d));
    // 自动识别：同一块显示器接在两台电脑上，此刻切到了另一台（读显示器的输入源得知）
    const shows = showsElsewhere(d, s);
    // 显示器关着 / 待机（读显示器得知）：像拔掉一样，光标跳过它
    const dark = !!d.dark?.includes(s.id);
    el.classList.toggle("away", away.has(r.id) || !!shows || dark);
    el.classList.toggle("elsewhere", !!shows);
    el.dataset.id = r.id;
    el.innerHTML = `<span class="art a${(n - 1) % 5}"></span><span class="num"></span>
      <span class="label"><span class="name"></span><span class="meta"></span></span>`;
    // 离线（关机、软件没开、断网）：屏幕中间写明，键鼠不会穿过去；上线后自动恢复
    // 锁屏、要睡、没授权：同样变淡，写明光标暂时跳过它
    if (!usable(d)) {
      const pill = document.createElement("span");
      pill.className = "off-pill";
      pill.textContent = skipText(d);
      el.append(pill);
    }
    if (shows && d.online) {
      const pill = document.createElement("span");
      pill.className = "off-pill";
      pill.textContent = shows === true ? t("elsewhereAny") : t("elsewhereTag", { name: shows });
      el.append(pill);
      el.title = t("elsewhereTip", { screen: s.name });
    } else if (dark && usable(d)) {
      const pill = document.createElement("span");
      pill.className = "off-pill";
      pill.textContent = t("darkTag");
      el.append(pill);
      el.title = t("darkTip", { screen: s.name });
    }
    // 遮罩开着：人眼里是黑的，电脑照常干活
    if (d.online && d.masked?.includes(s.id)) {
      el.classList.add("masked");
      if (!el.querySelector(".off-pill")) {
        const pill = document.createElement("span");
        pill.className = "off-pill";
        pill.textContent = t("maskTag");
        el.append(pill);
      }
      el.title = t("maskTag");
    }
    const num = multi ? `${n}·${r.di + 1}` : String(n);
    el.querySelector(".num").textContent = num;
    el.querySelector(".name").textContent = r.di === 0 ? d.name + (d.local ? t("local") : "") : s.name;
    const twins = copiesOf(r); // 同一块显示器在别的电脑上的那几份（叠在它下面）
    const inch = inches(s);
    const pct = Math.round((r.w / baseSize(s).w) * 100);
    el.querySelector(".meta").textContent =
      `${r.di === 0 ? (OS_LABEL[d.os] ?? d.os) + " · " : ""}${inch ? inch + "″ · " : ""}${s.width}×${s.height}${pct !== 100 ? " · " + pct + "%" : ""}${away.has(r.id) && !shows ? " · " + t("awayTag") : ""}${twins.length && !isOff(r) ? " · " + t("twinAlso", { name: twins.map((x) => devices[devIndex(x.dev)].name).join("、") }) : ""}`;
    el.querySelector(".meta").title = el.querySelector(".meta").textContent; // 屏小被截断时，悬停看全
    // 左上角：「这块屏现在给别的电脑用」开关（显示器切到了另一台电脑的输入）
    const ab = document.createElement("button");
    ab.className = "away-btn";
    ab.title = t(away.has(r.id) ? "awayOffTip" : "awayOnTip", { screen: s.name, name: d.name });
    ab.setAttribute("aria-label", ab.title);
    ab.setAttribute("aria-pressed", String(away.has(r.id)));
    ab.innerHTML = `<svg viewBox="0 0 20 20" aria-hidden="true"><rect x="3" y="4" width="14" height="10" rx="2"/><path d="M7.5 17h5M10 14v3"/>${away.has(r.id) ? "" : `<path d="M3 3l14 14"/>`}</svg><span class="away-txt"></span>`;
    // 光一个图标看不懂：悬停时展开文字说明
    ab.querySelector(".away-txt").textContent = t(away.has(r.id) ? "awayBack" : "awayTag");
    ab.addEventListener("pointerdown", (e) => e.stopPropagation());
    ab.addEventListener("click", () => toggleAway(r.id));
    el.append(ab);
    // 右下角的把手：拖动调大小（保持比例），双击恢复实际大小。只在排列页、选中的电脑上出现
    const grip = document.createElement("span");
    grip.className = "grip";
    grip.title = t("resizeTip");
    grip.addEventListener("pointerdown", (e) => mode === "arrange" && startResize(e, rects.find((x) => x.id === el.dataset.id)));
    grip.addEventListener("dblclick", (e) => {
      e.stopPropagation();
      resetSize([rects.find((x) => x.id === el.dataset.id)]);
    });
    el.append(grip);
    live.decorate(el, r, d);
    el.setAttribute("aria-label", t("monitorAria", { n: num, name: `${d.name} ${s.name}` }));
    el.addEventListener("pointerdown", (e) => mode === "arrange" && startDrag(e, rects.find((x) => x.id === el.dataset.id)));
    els.set(r.id, el);
    frag.appendChild(el);
  }
  stage.prepend(frag);
  buildOverlays();
  place();
}

// —— 连接点和分组外框：只在结构变化时重建 ——
function buildOverlays() {
  linkEls.forEach(({ el, line }) => (el.remove(), line.remove()));
  frameEls.forEach(({ el, label }) => (el.remove(), label?.remove()));
  linkEls = [];
  frameEls = [];
  bridgeEls.forEach(({ el }) => el.remove());
  bridgeEls = [];
  for (const b of bridges()) {
    const el = document.createElement("div");
    el.className = `bridge ${b.side === "right" ? "h" : "v"}`;
    const names = b.via.map((id) => devices[devIndex(id)]?.name ?? id);
    el.title = t("bridgeTip", { skipped: names.join("、"), a: devices[devIndex(b.a.dev)].name, b: devices[devIndex(b.c.dev)].name });
    el.setAttribute("aria-label", el.title);
    stage.append(el);
    bridgeEls.push({ el, b });
  }
  const devOf = Object.fromEntries(rects.map((r) => [r.id, r.dev]));
  for (const e of adjacency(inUse())) {
    if (devOf[e.from] === devOf[e.to]) continue; // 电脑内部的屏之间由系统处理
    const off = disabled.has(linkKey(e.from, e.to));
    // 一头的电脑离线：这条边现在走不通，画成灰色虚线；上线后自动接上
    const down = [devOf[e.from], devOf[e.to]].map((id) => devices.find((d) => d.id === id)).find((d) => d && !usable(d));
    const line = document.createElement("div");
    line.className = `link-line ${e.side === "right" ? "v" : "h"}${off ? " off" : ""}${down && !off ? " idle" : ""}`;
    const el = document.createElement("button");
    el.className = `link${off ? " off" : ""}${down && !off ? " idle" : ""}`;
    el.title = t(off ? "linkOff" : "linkOn", { a: screenName(e.from), b: screenName(e.to) }) + (down && !off ? " " + t(down.online ? "linkAway" : "linkIdle", { name: down.name }) : "");
    el.setAttribute("aria-label", el.title);
    el.setAttribute("aria-pressed", String(!off));
    el.innerHTML = off
      ? `<svg viewBox="0 0 20 20"><path d="M8 6.5 9.5 5a3.2 3.2 0 0 1 4.5 4.5L12.5 11M7.5 9 6 10.5A3.2 3.2 0 0 0 10.5 15L12 13.5M4 4l12 12"/></svg>`
      : `<svg viewBox="0 0 20 20"><path d="m9 6.5 1-1a3.2 3.2 0 0 1 4.5 4.5l-1 1M11 13.5l-1 1A3.2 3.2 0 0 1 5.5 10l1-1M8 12l4-4"/></svg>`;
    el.addEventListener("pointerdown", (ev) => ev.stopPropagation());
    el.addEventListener("click", () => toggleLink(e.from, e.to));
    stage.append(line, el);
    linkEls.push({ el, line, e });
  }
  // 每台成员电脑各画一圈虚线框（组员不一定挨着，用一个大框会把别人也圈进去），组名标在第一台上
  for (const g of groups) {
    g.members.forEach((dev, i) => {
      const el = document.createElement("div");
      el.className = "group-frame";
      // 组名单独放在屏幕之上，免得被上面那块屏挡住一半
      let label = null;
      if (i === 0) {
        label = document.createElement("span");
        label.className = "group-name";
        label.textContent = g.name;
        stage.append(label);
      }
      stage.prepend(el);
      frameEls.push({ el, dev, label });
    });
  }
}

function place() {
  const k = view.scale;
  const X = (x) => view.ox + x * k;
  const Y = (y) => view.oy + y * k;
  for (const r of rects) {
    const el = els.get(r.id);
    if (!el) continue;
    const w = r.w * k;
    const h = r.h * k;
    el.style.transform = `translate3d(${X(r.x)}px, ${Y(r.y)}px, 0)`;
    el.style.width = `${w}px`;
    el.style.height = `${h}px`;
    el.classList.toggle("small", w < 210);
    el.classList.toggle("tiny", w < 90 || h < 56);
  }
  const byId = Object.fromEntries(rects.map((r) => [r.id, r]));
  for (const { el, line, e } of linkEls) {
    const a = byId[e.from];
    const b = byId[e.to];
    let x, y, len;
    if (e.side === "right") {
      const top = Math.max(a.y, b.y);
      x = a.x + a.w;
      y = top + e.shared / 2;
      len = e.shared * k;
      line.style.transform = `translate3d(${X(x) - 1}px, ${Y(top)}px, 0)`;
      line.style.height = `${len}px`;
    } else {
      const left = Math.max(a.x, b.x);
      x = left + e.shared / 2;
      y = a.y + a.h;
      len = e.shared * k;
      line.style.transform = `translate3d(${X(left)}px, ${Y(y) - 1}px, 0)`;
      line.style.width = `${len}px`;
    }
    // 缩得很小时连接点也缩小，别把屏盖住
    const mini = len < 70;
    if (el.classList.contains("mini") !== mini) el.classList.toggle("mini", mini);
    const half = mini ? 9 : 13;
    el.style.transform = `translate3d(${X(x) - half}px, ${Y(y) - half}px, 0)`;
  }
  for (const { el, b } of bridgeEls) {
    // 从 a 的边画到 c 的边，横穿被跳过的电脑，在重叠段中间
    const mid = (b.lo + b.hi) / 2;
    if (b.side === "right") {
      const x0 = X(b.a.x + b.a.w);
      el.style.transform = `translate3d(${x0}px, ${Y(mid) - 11}px, 0)`;
      el.style.width = `${Math.max(0, X(b.c.x) - x0)}px`;
      el.style.height = "";
    } else {
      const y0 = Y(b.a.y + b.a.h);
      el.style.transform = `translate3d(${X(mid) - 11}px, ${y0}px, 0)`;
      el.style.height = `${Math.max(0, Y(b.c.y) - y0)}px`;
      el.style.width = "";
    }
  }
  for (const { el, dev, label } of frameEls) {
    const rs = rects.filter((r) => r.dev === dev);
    if (!rs.length) continue;
    const pad = 8;
    const x0 = X(Math.min(...rs.map((r) => r.x))) - pad;
    const y0 = Y(Math.min(...rs.map((r) => r.y))) - pad;
    const x1 = X(Math.max(...rs.map((r) => r.x + r.w))) + pad;
    const y1 = Y(Math.max(...rs.map((r) => r.y + r.h))) + pad;
    el.style.transform = `translate3d(${x0}px, ${y0}px, 0)`;
    el.style.width = `${x1 - x0}px`;
    el.style.height = `${y1 - y0}px`;
    if (label) label.style.transform = `translate3d(${x0 + 12}px, ${y0 - 8}px, 0)`;
  }
  // 参考线：元素池，够用就复用
  while (guideEls.length < guides.length) {
    const el = document.createElement("div");
    el.className = "guide";
    stage.append(el);
    guideEls.push(el);
  }
  guideEls.forEach((el, i) => {
    const g = guides[i];
    el.hidden = !g;
    if (!g) return;
    if (g.axis === "x") {
      el.className = "guide v";
      el.style.transform = `translate3d(${X(g.at) - 0.5}px, ${Y(g.from) - 12}px, 0)`;
      el.style.height = `${(g.to - g.from) * k + 24}px`;
      el.style.width = "";
    } else {
      el.className = "guide h";
      el.style.transform = `translate3d(${X(g.from) - 12}px, ${Y(g.at) - 0.5}px, 0)`;
      el.style.width = `${(g.to - g.from) * k + 24}px`;
      el.style.height = "";
    }
  });
  const z = `${Math.round((k / 0.1) * 100)}%`;
  if (zoomText !== z) $("zoom-level").textContent = zoomText = z;
  live.sync();
}

// 平移、缩放时关掉位置动画，避免拖影；停下 120ms 后再打开
let movingTimer = 0;
function moving() {
  if (!stage.classList.contains("moving")) stage.classList.add("moving");
  clearTimeout(movingTimer);
  movingTimer = setTimeout(() => stage.classList.remove("moving"), 120);
}

// —— 从地图直接操控：不管挨不挨着，双击哪块屏就把键鼠交给哪台电脑 ——
let toastTimer = 0;
function showToast(text, ms = 2600, action = null) {
  const toast = $("toast");
  toast.textContent = text;
  if (action) {
    const b = document.createElement("button");
    b.className = "btn small";
    b.textContent = action.label;
    b.addEventListener("click", action.run);
    b.addEventListener("pointerdown", (e) => e.stopPropagation());
    toast.append(b);
  }
  toast.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (toast.hidden = true), ms);
}

// 系统里某个鼠标键一直按着（点不动）：提示并给一个「松开」，面板弹出来时按钮已经选中，按回车就行（鼠标可能点不了）
function showStuck(buttons) {
  const toast = $("toast");
  if (!buttons.length) {
    if (toast.dataset.stuck) {
      delete toast.dataset.stuck;
      toast.hidden = true;
    }
    return;
  }
  const names = buttons.map((b) => t(["stuckLeft", "stuckRight", "stuckMiddle"][b] || "stuckRight")).join(t("listSep"));
  showToast(t("stuckButton", { b: names }), 120000, {
    label: t("stuckRelease"),
    run: async () => {
      await api.releaseStuckButtons();
      delete toast.dataset.stuck;
      showToast(t("stuckReleased"));
    },
  });
  toast.dataset.stuck = "1";
  const btn = toast.querySelector("button");
  if (btn) setTimeout(() => btn.focus(), 50);
}

async function controlFromMap(dev) {
  const d = devices[devIndex(dev)];
  if (!selected.has(dev) || selected.size > 1) {
    select(dev, false);
    render();
  }
  if (d.local || !d.online) return showToast(t(d.local ? "controlLocal" : "controlOffline", { name: d.name }));
  // 用户已经明确说了要操控这台：协同模式没开就顺手打开，不让人再去找开关
  const wasOff = !collab;
  if (wasOff) await setCollab(true);
  // Mac 没给辅助功能权限时键鼠交不过去：直接给去系统设置的按钮
  const s = await api.engineStatus();
  if (s && !s.permission && isMac()) {
    return showToast(t("controlNeedsPermission"), 8000, { label: t("permissionOpen"), run: () => api.openPermissionSettings() });
  }
  // 不受「挨着才互联」的限制：键鼠直接跳过去，急停键回来
  api.takeControl(dev);
  showToast((wasOff ? t("collabAutoOn") : "") + t("controlSent", { name: d.name, key: escKey() }), 5000);
}

// 「离线 · 12 分钟前」：核心库知道上次在线时间（lastSeen，毫秒）时带上
function offlineText(d) {
  return d.lastSeen ? `${t("offline")} · ${ago(d.lastSeen)}` : t("offline");
}

function isMac() {
  return /Mac/.test(navigator.platform || navigator.userAgent);
}
const escKey = () => (isMac() ? "⌃⌥⎋" : "Ctrl+Alt+Esc");

// —— 右键点显示器：遮罩 ——
// 同一块显示器接着几台电脑：几份一起遮，切到哪台的输入都是黑的
const maskTargets = (r) => [r, ...copiesOf(r)].map((x) => ({ d: devices[devIndex(x.dev)], s: devices[devIndex(x.dev)]?.displays[x.di] })).filter((x) => x.d?.online && x.s);
const isMasked = ({ d, s }) => !!d.masked?.includes(s.id);
const allScreens = () => devices.filter((d) => d.online).flatMap((d) => d.displays.map((s) => ({ d, s })));

function setupMonMenu() {
  const menu = $("mon-menu");
  let target = [];
  const close = () => (menu.hidden = true);
  stage.addEventListener("contextmenu", (e) => {
    const el = e.target.closest(".monitor");
    if (!el) return;
    e.preventDefault();
    const r = rects.find((x) => x.id === el.dataset.id);
    target = r ? maskTargets(r) : [];
    if (!target.length) return close();
    $("mask-one").firstElementChild.textContent = t(target.some(isMasked) ? "maskOff" : "maskOn");
    $("mask-one").lastElementChild.textContent = target.some(isMasked) ? "Shift+Esc" : "";
    $("mask-all").firstElementChild.textContent = t(allScreens().every(isMasked) ? "maskAllOff" : "maskAll");
    menu.hidden = false;
    menu.style.left = `${Math.max(8, Math.min(e.clientX, innerWidth - menu.offsetWidth - 8))}px`;
    menu.style.top = `${Math.max(8, Math.min(e.clientY, innerHeight - menu.offsetHeight - 8))}px`;
    $("mask-one").focus({ preventScroll: true });
  });
  const run = async (list, on) => {
    close();
    // 面板所在的这台放最后：先把别的屏都交代好
    for (const { d, s } of [...list].sort((a, b) => a.d.local - b.d.local)) if (isMasked({ d, s }) !== on) await api.maskDisplay(d.id, s.id, on);
    // Windows 的通知在普通窗口够不着的一层，遮不住：趁开的时候说一声
    if (on) list.some(({ d }) => d.os === "windows") ? showToast(t("maskDoneWindows"), 9000) : showToast(t("maskDone"), 5000);
    if (!api.inTauri) refreshDevices();
  };
  $("mask-one").addEventListener("click", () => run(target, !target.some(isMasked)));
  $("mask-all").addEventListener("click", async () => {
    if (!allScreens().every(isMasked)) return run(allScreens(), true);
    close();
    await api.unmaskAll();
    if (!api.inTauri) refreshDevices();
  });
  // 点别处、Esc、滚动、窗口失去焦点就收起
  document.addEventListener("pointerdown", (e) => !menu.contains(e.target) && close(), true);
  stage.addEventListener("wheel", close, { passive: true });
  window.addEventListener("blur", close);
  menu.addEventListener("keydown", (e) => {
    if (e.key === "Escape") close();
    else if (e.key === "ArrowDown" || e.key === "ArrowUp") $(document.activeElement === $("mask-one") ? "mask-all" : "mask-one").focus();
    else return;
    e.preventDefault();
    e.stopPropagation();
  });
  if (!api.inTauri) document.addEventListener("keydown", async (e) => e.key === "Escape" && e.shiftKey && (await api.unmaskAll(), refreshDevices()));
}

// —— 选择 ——
function select(dev, additive) {
  if (additive) {
    if (selected.has(dev) && selected.size > 1) selected.delete(dev);
    else selected.add(dev);
  } else {
    selected = new Set([dev]);
  }
  focus = dev;
}

// 拖一块屏 = 拖它所属的整台电脑（电脑内部的屏怎么摆由系统设置决定）；编了组就整组一起拖。
// 拖动中靠近别的屏的边、边线对齐、中线对齐时会轻轻吸住，并画出参考线。
const SNAP_PX = 10;
function startDrag(e, r) {
  e.preventDefault();
  e.stopPropagation();
  const additive = e.shiftKey || e.metaKey || e.ctrlKey;
  if (additive) {
    select(r.dev, true);
    render();
    return;
  }
  if (!selected.has(r.dev) || selected.size > 1) select(r.dev, false);
  focus = r.dev;
  // 每块屏可以单独挪（多屏电脑也一样）。按住 Option/Alt 拖 = 整台电脑一起挪；编了组的整组一起挪
  const u = unit(r);
  const whole = e.altKey || u !== r.dev;
  const base = whole ? rects.filter((x) => unit(x) === u) : [r];
  // 同一块显示器接在两台电脑上（已经分清给谁用了）：两份叠在一起，一起挪
  const group = [...new Set([...base, ...base.flatMap(copiesOf)])];
  const others = rects.filter((x) => !group.includes(x));
  const gEls = group.map((g) => els.get(g.id));
  els.forEach((m, id) => m.classList.toggle("selected", selected.has(rects.find((x) => x.id === id)?.dev)));
  stage.classList.add("dragging-any");
  const target = e.currentTarget;
  target.setPointerCapture(e.pointerId);
  holding = true;
  const start = { px: e.clientX, py: e.clientY, pos: group.map((g) => ({ x: g.x, y: g.y })) };
  let movedAny = false;
  const move = (ev) => {
    const dx = (ev.clientX - start.px) / view.scale;
    const dy = (ev.clientY - start.py) / view.scale;
    if (!movedAny && Math.hypot(ev.clientX - start.px, ev.clientY - start.py) < 3) return;
    if (!movedAny) gEls.forEach((el) => el.classList.add("dragging"));
    movedAny = true;
    group.forEach((g, i) => {
      g.x = start.pos[i].x + dx;
      g.y = start.pos[i].y + dy;
    });
    const snapped = liveSnap(group, others, SNAP_PX / view.scale);
    shift(group, snapped);
    guides = snapped.guides;
    schedule();
  };
  const up = () => {
    target.removeEventListener("pointermove", move);
    target.removeEventListener("pointerup", up);
    target.removeEventListener("pointercancel", up);
    stage.classList.remove("dragging-any");
    holding = false;
    guides = [];
    gEls.forEach((el) => el.classList.remove("dragging"));
    if (!movedAny) {
      // 只是点了一下：不重建元素，否则双击的第二下会落到新元素上，双击就失效了
      renderSide();
      editDone();
      return;
    }
    // 松手时没贴着任何屏，就贴到最近的边上
    // 不挨着也可以：不挨着的电脑之间鼠标不穿梭，但在地图上仍然能直接操控
    // 但屏不能叠在一起：叠上了就推到最近的不重叠位置（贴边）
    if (group.some((g) => others.some((o) => overlaps(g, o)))) shift(group, snapGroup(group, others));
    // 让视角跟着 normalize 的平移，画面不跳
    const before = rects.find((x) => x.dev === localDev() && x.di === 0);
    const bx = before.x;
    const by = before.y;
    rects = normalize(rects, localDev());
    view.ox += bx * view.scale;
    view.oy += by * view.scale;
    buildOverlays();
    place();
    renderSide();
    editDone();
  };
  target.addEventListener("pointermove", move);
  target.addEventListener("pointerup", up);
  target.addEventListener("pointercancel", up);
}

// —— 调大小：拖右下角，保持比例；靠近实际大小时吸住 ——
function startResize(e, r) {
  e.preventDefault();
  e.stopPropagation();
  const d = devices[devIndex(r.dev)];
  const base = baseSize(d.displays[r.di]);
  const ar = r.h / r.w;
  const start = { px: e.clientX, py: e.clientY, w: r.w };
  const el = els.get(r.id);
  const target = e.currentTarget;
  target.setPointerCapture(e.pointerId);
  holding = true;
  el.classList.add("resizing");
  const move = (ev) => {
    const dx = (ev.clientX - start.px) / view.scale;
    const dy = (ev.clientY - start.py) / view.scale / ar;
    let w = Math.max(base.w * 0.25, Math.min(base.w * 4, start.w + (Math.abs(dx) > Math.abs(dy) ? dx : dy)));
    if (Math.abs(w / base.w - 1) < 0.04) w = base.w; // 吸到实际大小
    r.w = Math.round(w);
    r.h = Math.round(w * ar);
    el.querySelector(".meta").textContent = `${Math.round((r.w / base.w) * 100)}%${r.w === base.w ? " · " + t("actualSize") : ""}`;
    schedule();
  };
  const up = () => {
    target.removeEventListener("pointermove", move);
    target.removeEventListener("pointerup", up);
    target.removeEventListener("pointercancel", up);
    el.classList.remove("resizing");
    holding = false;
    const others = rects.filter((x) => x !== r);
    if (others.some((o) => overlaps(r, o))) shift([r], snapGroup([r], others));
    build();
    renderSide();
    editDone();
  };
  target.addEventListener("pointermove", move);
  target.addEventListener("pointerup", up);
  target.addEventListener("pointercancel", up);
}

function resetSize(list) {
  for (const r of list) {
    const b = baseSize(devices[devIndex(r.dev)].displays[r.di]);
    r.w = b.w;
    r.h = b.h;
    const others = rects.filter((x) => x !== r);
    if (others.some((o) => overlaps(r, o))) shift([r], snapGroup([r], others));
  }
  build();
  renderSide();
}

// —— 连接：两块屏挨着就默认连着；点连接点可以断开，鼠标就不会从这条边穿过去 ——
function linkKey(a, b) {
  return a < b ? `${a}|${b}` : `${b}|${a}`;
}
const blocked = (a, b) => disabled.has(linkKey(a, b));

function toggleLink(a, b) {
  const k = linkKey(a, b);
  if (disabled.has(k)) disabled.delete(k);
  else disabled.add(k);
  buildOverlays();
  place();
  renderSide();
}

// —— 分组：组内的电脑一起移动 ——
function unit(r) {
  const g = groups.find((g) => g.members.includes(r.dev));
  return g ? g.id : r.dev;
}

function makeGroup() {
  const members = [...selected];
  groups = groups
    .map((g) => ({ ...g, members: g.members.filter((m) => !members.includes(m)) }))
    .filter((g) => g.members.length > 1);
  let n = 1;
  while (groups.some((g) => g.name === t("groupName", { n }))) n++;
  groups.push({ id: `g${Date.now().toString(36)}`, name: t("groupName", { n }), members });
  render();
}

function ungroup(id) {
  groups = groups.filter((g) => g.id !== id);
  render();
}

function renameGroup(g, nameEl) {
  const input = document.createElement("input");
  input.className = "group-input";
  input.value = g.name;
  input.maxLength = 40;
  nameEl.replaceWith(input);
  input.focus();
  input.select();
  let closed = false; // 按 Esc 后输入框被拿掉，还会再来一次 blur：只算第一次
  const done = (ok) => {
    if (closed) return;
    closed = true;
    if (ok && input.value.trim()) g.name = input.value.trim();
    render();
    editDone();
  };
  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter") done(true);
    if (e.key === "Escape") done(false);
  });
  input.addEventListener("blur", () => done(true));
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

const BT_PATH = "M6.5 7l7 6-3.5 3V4l3.5 3-7 6";
function btGlyph(tipKey) {
  const s = document.createElement("span");
  s.className = "bt";
  s.innerHTML = `<svg viewBox="0 0 20 20" aria-hidden="true"><path d="${BT_PATH}"/></svg>`;
  s.title = t(tipKey);
  s.setAttribute("aria-label", s.title);
  return s;
}

// 相机：截屏放进剪贴板
const SHOT_ICON = `<svg viewBox="0 0 20 20" aria-hidden="true"><path d="M3.5 7.2c0-.9.7-1.6 1.6-1.6h1.6l1.1-1.6h4.4l1.1 1.6h1.6c.9 0 1.6.7 1.6 1.6v6.6c0 .9-.7 1.6-1.6 1.6H5.1c-.9 0-1.6-.7-1.6-1.6z"/><circle cx="10" cy="10.4" r="2.6"/></svg>`;

const SHOT_ERR = { offline: "shotOffline", oldVersion: "shotOld", collabOff: "shotCollabOff", permission: "shotPermission", bluetooth: "shotBluetooth", timeout: "shotTimeout" };
let shotBusy = false;
// 截 dev 的屏（display 为空 = 它光标所在的那块）放进本机剪贴板，结果用一句提示说
async function shotToClipboard(dev, display, btn) {
  if (shotBusy) return;
  shotBusy = true;
  btn?.classList.add("busy");
  const name = devices.find((x) => x.id === dev)?.name ?? "";
  const slow = setTimeout(() => showToast(t("shotTaking", { name }), 20000), 700);
  try {
    const r = await api.shotToClipboard(dev, display ?? null);
    clearTimeout(slow);
    if (r?.ok) showToast(t("shotDone", { name, w: r.width, h: r.height, mod: isMac() ? "⌘V" : "Ctrl+V" }), 3500);
    else showToast(t(SHOT_ERR[r?.error] ?? "shotFailed", { name }), 6000);
  } finally {
    clearTimeout(slow);
    shotBusy = false;
    btn?.classList.remove("busy");
  }
}

function deviceRow(d) {
  const i = devIndex(d.id);
  const li = document.createElement("li");
  li.className = "dev";
  li.classList.toggle("selected", selected.has(d.id));
  li.tabIndex = 0;
  li.setAttribute("aria-selected", String(selected.has(d.id)));
  li.innerHTML = `<span class="swatch a${i % 5}"></span><span class="dn"></span><span class="dot ${usable(d) ? "on" : d.online ? "away" : ""}" title="${usable(d) ? t("online") : skipText(d)}"></span>`;
  li.querySelector(".dn").textContent = d.name;
  li.title = d.build ? `${d.name} · ${shortBuild(d.build)}` : d.name;
  if (d.online && d.rttMs != null) li.querySelector(".dot").title += ` · ${d.rttMs < 1 ? d.rttMs.toFixed(1) : Math.round(d.rttMs)} ms`;
  // 走蓝牙：在线圆点换成同样绿色的蓝牙记号（不占地方）；局域网带蓝牙热备用只在提示里说
  if (usable(d) && d.link === "bluetooth") {
    const dot = li.querySelector(".dot");
    const bt = btGlyph("viaBluetooth");
    bt.title += dot.title.replace(t("online"), "");
    dot.replaceWith(bt);
  } else if (d.online && d.backup) {
    li.querySelector(".dot").title += ` · ${t("bluetoothBackup")}`;
  }
  // 名字后面的小字：本机 / 几块屏 / 离线多久。空间不够时先缩这段，名字尽量完整
  const extra = d.local ? t("localTag") : "";
  const c = document.createElement("span");
  c.className = "count";
  c.textContent = extra;
  li.querySelector(".dn").after(c);
  const pick = (e) => {
    if (mode === "overview") {
      // 总览里点侧栏的电脑 = 把地图飞到它那里
      select(d.id, false);
      fitView(rects.filter((r) => r.dev === d.id), 0.3);
      autoFit = false;
      render();
      return;
    }
    select(d.id, e.shiftKey || e.metaKey || e.ctrlKey);
    render();
  };
  const ctl = document.createElement("button");
  ctl.className = "ctl";
  ctl.textContent = t("control");
  ctl.title = t(d.online ? "controlTip" : "controlOffline", { name: d.name });
  ctl.disabled = !d.online;
  ctl.hidden = d.local; // 本机不用「操控」
  // 离线：不放一个点不了的灰按钮，直接写上次在线是什么时候
  if (!d.online && !d.local) {
    ctl.textContent = d.lastSeen ? ago(d.lastSeen) : t("offline");
    ctl.classList.add("seen");
  }
  ctl.addEventListener("click", (e) => {
    e.stopPropagation();
    controlFromMap(d.id);
  });
  ctl.addEventListener("keydown", (e) => e.stopPropagation());
  if (d.online) {
    // 总览：一键截这台电脑的屏（它光标所在的那块），全分辨率放进本机剪贴板
    const sh = document.createElement("button");
    sh.className = "shot icon-btn";
    sh.innerHTML = SHOT_ICON;
    sh.title = t("shotTip", { name: d.name });
    sh.setAttribute("aria-label", sh.title);
    sh.addEventListener("click", (e) => {
      e.stopPropagation();
      shotToClipboard(d.id, null, sh);
    });
    sh.addEventListener("keydown", (e) => e.stopPropagation());
    li.append(sh);
  }
  li.append(ctl);
  if (!d.local) {
    // 忘记这台电脑：点两下才生效，下次要重新配对
    const fg = document.createElement("button");
    fg.className = "forget icon-btn";
    fg.innerHTML = `<svg viewBox="0 0 20 20"><path d="M6 6l8 8M14 6l-8 8"/></svg>`;
    fg.title = t("forget", { name: d.name });
    fg.setAttribute("aria-label", fg.title);
    fg.addEventListener("click", (e) => {
      e.stopPropagation();
      if (!fg.classList.contains("armed")) {
        fg.classList.add("armed");
        fg.title = t("forgetConfirm", { name: d.name });
        showToast(fg.title, 2500);
        setTimeout(() => fg.classList.remove("armed"), 2500);
        return;
      }
      api.forgetDevice(d.id);
    });
    fg.addEventListener("keydown", (e) => e.stopPropagation());
    li.append(fg);
  }
  li.addEventListener("click", pick);
  li.addEventListener("keydown", (e) => (e.key === "Enter" || e.key === " ") && (e.preventDefault(), pick(e)));
  return li;
}

// 缺权限：设备下面一行，列出缺的项，一键请求。别的电脑缺的，请求会发到那台，由它弹系统授权框
const PERM_LABEL = { accessibility: "permAx", screenRecording: "permScreen", firewall: "permFw" };
function permRow(d) {
  // 可选的（屏幕录制）只在总览里提示：那是看实时画面才用的
  const need = (d.perms ?? []).filter((p) => p.state !== "ok" && (p.required || mode === "overview"));
  if (!need.length || !d.online) return null;
  const li = document.createElement("li");
  li.className = "perm-need";
  for (const p of need) {
    const what = t(PERM_LABEL[p.kind] ?? p.kind);
    const row = document.createElement("span");
    row.className = "perm-item";
    const label = document.createElement("span");
    label.textContent = `${t(p.state === "blocked" ? "permBlockedOn" : "permMissingOn", { what })}`;
    const b = document.createElement("button");
    b.className = "btn small prominent";
    b.textContent = d.local ? t("permAllow") : t("permAskRemote");
    b.title = d.local ? what : t("permAskRemoteTip", { name: d.name, what });
    b.addEventListener("click", async (e) => {
      e.stopPropagation();
      b.disabled = true;
      await api.requestPerm(d.id, p.kind);
      if (!d.local) showToast(t("permAsked", { name: d.name, what }), 4000);
      setTimeout(() => (b.disabled = false), 3000);
    });
    row.append(label, b);
    li.append(row);
  }
  return li;
}

// 线接着、系统却没启用的显示器（Windows「仅电脑屏幕」）：本机设备下面一行，一键启用
function idleRow(d) {
  if (!d.local || !d.idle?.length) return null;
  const li = document.createElement("li");
  li.className = "perm-need idle-need";
  const row = document.createElement("span");
  row.className = "perm-item idle-item";
  const label = document.createElement("span");
  const names = d.idle.map((m) => m.name).join(t("listSep"));
  const on = d.idle.find((m) => m.usedOn)?.usedOn;
  label.textContent = on ? t("idleUsedOn", { name: names, other: on }) : t("idleOn", { name: names });
  const b = document.createElement("button");
  b.className = "btn small";
  b.textContent = t("idleEnable");
  b.title = t("idleEnableTip");
  b.addEventListener("click", async (e) => {
    e.stopPropagation();
    b.disabled = true;
    await api.enableIdleMonitors();
    setTimeout(() => (b.disabled = false), 4000);
  });
  row.append(label, b);
  li.append(row);
  return li;
}

function renderSide() {
  const list = $("device-list");
  list.replaceChildren();
  for (const g of groups) {
    const head = document.createElement("li");
    head.className = "group-head";
    head.innerHTML = `<svg viewBox="0 0 20 20" aria-hidden="true"><rect x="3" y="4" width="14" height="12" rx="3"/></svg><span class="gname"></span><button class="icon-btn small-btn"><svg viewBox="0 0 20 20"><path d="M6 6l8 8M14 6l-8 8"/></svg></button>`;
    const nameEl = head.querySelector(".gname");
    nameEl.textContent = g.name;
    nameEl.title = t("renameHint");
    nameEl.addEventListener("dblclick", () => renameGroup(g, nameEl));
    const x = head.querySelector("button");
    x.title = t("ungroup");
    x.setAttribute("aria-label", t("ungroup"));
    x.addEventListener("click", () => ungroup(g.id));
    list.appendChild(head);
    for (const m of g.members) {
      const d = devices[devIndex(m)];
      if (d) {
        list.appendChild(deviceRow(d)).classList.add("in-group");
        const pr = permRow(d);
        if (pr) list.appendChild(pr).classList.add("in-group");
        const ir = idleRow(d);
        if (ir) list.appendChild(ir).classList.add("in-group");
      }
    }
  }
  for (const d of devices) {
    if (groups.some((g) => g.members.includes(d.id))) continue;
    list.appendChild(deviceRow(d));
    const pr = permRow(d);
    if (pr) list.appendChild(pr);
    const ir = idleRow(d);
    if (ir) list.appendChild(ir);
  }

  const sized = rects.filter((r) => selected.has(r.dev) && r.w !== baseSize(devices[devIndex(r.dev)].displays[r.di]).w);
  $("size-btn").hidden = !sized.length;
  $("size-btn").onclick = () => resetSize(sized);

  const gb = $("group-btn");
  const canGroup = selected.size > 1 && !groups.some((g) => [...selected].every((s) => g.members.includes(s)) && g.members.length === selected.size);
  gb.hidden = !canGroup;

  autosave();
  const lonely = isolated(inUse(), localDev(), blocked);
  $("undo").hidden = !undoStack.length;
  $("undo").title = t("undoTip", { key: isMac() ? "⌘Z" : "Ctrl+Z" });
  // 没和本机连上的电脑：只是说明，不算错误
  const note = $("lonely-note");
  note.hidden = !lonely.length;
  note.textContent = lonely.length ? t("isolatedNote", { name: lonely.map(nameOf).join(t("listSep")) }) : "";
  // 隔开放是允许的（不互联、只在总览里操控），所以不自动吸过去；给一个一键「靠过去」
  if (isolated(inUse(), localDev(), () => false).length) {
    const b = document.createElement("button");
    b.className = "btn small attach-btn";
    b.textContent = t("attachAll");
    b.addEventListener("click", attachLonely);
    note.append(b);
  }
  renderShared();
}

// —— 共享显示器 ——
// 同一块显示器接在两台电脑上（型号名一样）：提示用户它现在给谁用，一键把另一台上的标成「给别的电脑用」
const monitorKey = (name) => (name ?? "").toLowerCase().replace(/[^a-z0-9]/g, "");
function sameMonitor(a, b) {
  const x = monitorKey(a);
  const y = monitorKey(b);
  if (x.length < 4 || y.length < 4 || /^(display|built|color|retina|lcd)/.test(x) || /^(display|built|color|retina|lcd)/.test(y)) return false;
  return x === y || x.endsWith(y) || y.endsWith(x);
}

// 这块屏此刻在显示别的电脑吗：返回在显示谁的名字，不知道是谁时 true，没有就 false。
// 归属只由引擎判断（owners，见 core shared.rs），这里只照着显示
function showsElsewhere(d, s) {
  const o = d?.owners?.[s.id];
  if (o) return o === d.id ? false : nameOf(o);
  return d?.elsewhere?.includes(s.id) ? true : false;
}

// 同一块显示器在别的电脑上的那几份（每台各只有一块这个型号时才认；接几台都一样）。
// 真实世界里就是同一块屏：排列里所有份叠在同一个位置、一起挪，正在用的那份画在最上面
function copiesOf(r) {
  const g = monitorGroups().find((g) => g.copies.some((c) => c.id === r.id));
  if (!g) return [];
  return g.copies.filter((c) => c.id !== r.id).map((c) => rects.find((x) => x.id === c.id)).filter(Boolean);
}

// 放到哪份的位置：没和别的屏叠着、贴着别的电脑的屏多的那份（用户当初认真摆过的那份），一样就按电脑顺序
function alignTwins() {
  const score = (r, group) =>
    -1000 * rects.filter((o) => !group.includes(o) && !isOff(o) && overlaps(r, o)).length +
    rects.filter((o) => !group.includes(o) && o.dev !== r.dev && !isOff(o) && touches(r, o)).length;
  const done = new Set();
  for (const r of rects) {
    if (done.has(r)) continue;
    const others = copiesOf(r);
    if (!others.length) continue;
    const group = [r, ...others];
    group.forEach((g) => done.add(g));
    let from = group[0];
    for (const g of group) if (score(g, group) > score(from, group)) from = g;
    for (const to of group)
      if (to !== from && !(to.x === from.x && to.y === from.y && to.w === from.w && to.h === from.h)) Object.assign(to, { x: from.x, y: from.y, w: from.w, h: from.h });
  }
}

const touches = (a, b) => {
  const v = Math.min(a.y + a.h, b.y + b.h) - Math.max(a.y, b.y);
  const h = Math.min(a.x + a.w, b.x + b.w) - Math.max(a.x, b.x);
  return ((a.x + a.w === b.x || b.x + b.w === a.x) && v > 0) || ((a.y + a.h === b.y || b.y + b.h === a.y) && h > 0);
};

// —— 显示器给谁用 ——
// 同一块显示器接在几台电脑上（每台各一份）。每块可以设成「自动」或「仅某台电脑」：
// 仅某台 = 别的电脑上的那份一律算「给别的电脑用」（不连边、光标不进；Windows 从桌面摘掉，能 DDC/CI 的显示器顺便切输入源）；
// 自动 = 跟着显示器读到的输入源走，读不出就问一句
function monitorGroups() {
  const out = [];
  for (const d of devices) {
    // 系统里现在没有、但接着没启用或以前当过共享屏的显示器也是这台的一份（核心给的 known）：屏 id 用 "idle:型号"，和核心一致。
    // 显示器切到别的输入时有的接口（DP）连这块屏都看不到，「给谁用」里照样要能选这台
    const idle = (d.known ?? []).filter((n) => !d.displays.some((s) => sameMonitor(s.name, n))).map((n) => ({ id: `idle:${n}`, name: n, idle: true }));
    for (const s of [...d.displays, ...idle]) {
      const c = { id: `${d.id}/${s.id}`, dev: d, s, idle: !!s.idle };
      const g = out.find((g) => sameMonitor(g.name, s.name));
      if (!g) out.push({ key: monitorKey(s.name), name: s.name, copies: [c] });
      else if (g.copies.some((x) => x.dev.id === d.id)) g.twins = true;
      else g.copies.push(c);
    }
  }
  // 同一台电脑上有两块同型号的：分不清哪块是哪块，不管
  return out.filter((g) => g.copies.length > 1 && !g.twins);
}

function pinOf(name) {
  for (const [k, dev] of Object.entries(pinned)) if (sameMonitor(k, name)) return dev;
  return null;
}

// 让「给别的电脑用」和每块显示器的设置一致。以前手动标过一份的，当成「仅另一台」
function applyPins() {
  for (const g of monitorGroups()) {
    let pin = pinOf(g.name);
    const on = g.copies.filter((c) => !away.has(c.id));
    if (!pin && on.length === 1) pinned[g.key] = pin = on[0].dev.id;
    if (!pin || !g.copies.some((c) => c.dev.id === pin)) continue;
    for (const c of g.copies) {
      if (c.dev.id === pin) away.delete(c.id);
      else if (!away.has(c.id)) {
        // 不能把一台电脑唯一能用的屏也摘掉
        const left = rects.filter((r) => r.dev === c.dev.id && r.id !== c.id && !away.has(r.id));
        if (left.length) away.add(c.id);
      }
    }
  }
}

function setPin(g, dev) {
  if (dev) pinned[g.key] = dev;
  else {
    for (const k of Object.keys(pinned)) if (sameMonitor(k, g.name)) delete pinned[k];
    for (const c of g.copies) away.delete(c.id);
  }
  render();
  const off = dev ? g.copies.filter((c) => !c.idle && c.dev.id !== dev && (c.dev.os === "windows" || c.dev.os === "macos")) : [];
  if (off.length) showToast(t("awayWin", { name: off.map((c) => c.dev.name).join("、") }), 5000);
}

let monMode = "write";
function setMonMode(m) {
  monMode = m === "read" ? "read" : "write";
  const box = $("mon-mode");
  box.classList.toggle("read", monMode === "read");
  for (const b of box.querySelectorAll("button")) b.setAttribute("aria-checked", String(b.dataset.mode === monMode));
  const rb = $("refresh-mon");
  if (rb && !rb.classList.contains("spin")) rb.disabled = monMode === "read";
  try {
    renderShared();
  } catch {
    // 设备列表还没载入：载入后会画
  }
}

function renderShared() {
  const box = $("shared-note");
  box.replaceChildren();
  const list = monitorGroups();
  box.hidden = !list.length;
  if (!list.length) return;
  const h = document.createElement("h2");
  h.textContent = t("monitorsTitle");
  box.append(h);
  if (monMode === "read") {
    const p = document.createElement("p");
    p.className = "hint mon-note ask";
    p.textContent = t("monitorReadNote");
    box.append(p);
  }
  for (const g of list) {
    const pin = pinOf(g.name);
    const row = document.createElement("div");
    row.className = "mon-row";
    const name = document.createElement("div");
    name.className = "mon-name";
    name.textContent = g.name;
    // 下拉选：自动 / 仅某台（名字长、电脑多也放得下）
    const sel = document.createElement("select");
    sel.className = "mon-sel";
    sel.setAttribute("aria-label", t("monitorFor", { screen: g.name }));
    for (const opt of [null, ...g.copies.map((c) => c.dev.id)]) {
      const o = document.createElement("option");
      o.value = opt ?? "";
      o.textContent = opt ? t("monitorOnly", { name: nameOf(opt) }) : t("monitorAuto");
      o.selected = opt === pin;
      sel.append(o);
    }
    sel.title = pin ? t("monitorOnlyTip", { screen: g.name, name: nameOf(pin) }) : t("monitorAutoTip");
    sel.addEventListener("change", () => setPin(g, sel.value || null));
    const head = document.createElement("div");
    head.className = "mon-head";
    head.append(name, sel);
    // 现在的状态：仅某台 / 自动认出了在显示谁 / 自动但读不出
    const note = document.createElement("p");
    note.className = "hint mon-note";
    const owner = g.copies.map((c) => c.dev.owners?.[c.s.id]).find(Boolean);
    let fix = null;
    if (pin && owner && owner !== pin) {
      // 指定给 A，显示器却在显示 B：一键改成 B
      note.textContent = t("monitorPinOther", { name: nameOf(pin), other: nameOf(owner) });
      note.classList.add("ask");
      fix = owner;
    } else if (pin && g.copies.some((c) => c.dev.id === pin && ["userSet", "pinned"].includes(c.dev.why?.[c.s.id]))) {
      // 照你的选择给了 X，但没有哪台读得出显示器真的切过去了（有的显示器只有正在显示那台才能通话）：提醒按输入键
      note.textContent = t("monitorPinUnconfirmed", { name: nameOf(pin) });
      note.classList.add("ask");
    } else if (pin) note.textContent = t("monitorPinned", { name: nameOf(pin) });
    else if (owner) note.textContent = t("monitorSeen", { name: nameOf(owner) });
    else {
      note.textContent = t("monitorUnknown");
      note.classList.add("ask");
    }
    row.append(head, note);
    if (fix) {
      const b = document.createElement("button");
      b.className = "mon-fix";
      b.textContent = t("monitorUseOther", { name: nameOf(fix) });
      b.addEventListener("click", () => setPin(g, fix));
      row.append(b);
    }
    // 本机（Windows）那份归本机：黑屏时一键重新点亮
    const mine = g.copies.find((c) => c.dev.local && c.dev.os === "windows");
    if (monMode === "write" && mine && (owner ?? pin) === mine.dev.id) {
      const b = document.createElement("button");
      b.className = "mon-fix";
      b.textContent = t("monitorRelink");
      b.title = t("monitorRelinkTip");
      b.addEventListener("click", () => api.relinkDisplay(mine.s.id));
      row.append(b);
    }
    box.append(row);
  }
}

// 标 / 取消「给别的电脑用」，马上生效（Windows 上会把这块屏从桌面上摘掉，取消时放回来）
function toggleAway(id, on = !away.has(id)) {
  // 接在几台电脑上的同一块显示器：屏上的开关就是「给谁用」的快捷方式
  const g = monitorGroups().find((g) => g.copies.some((c) => c.id === id));
  if (g) {
    const c = g.copies.find((c) => c.id === id);
    const others = g.copies.filter((x) => x !== c);
    if (!on) return setPin(g, c.dev.id);
    if (others.length === 1) return setPin(g, others[0].dev.id);
  }
  if (on) {
    const r = rects.find((x) => x.id === id);
    const mine = rects.filter((x) => x.dev === r?.dev && !away.has(x.id));
    if (mine.length <= 1) return showToast(t("awayLast"), 4000);
    away.add(id);
  } else away.delete(id);
  render();
  const d = devices[devIndex(rects.find((x) => x.id === id)?.dev)];
  if (on && (d?.os === "windows" || d?.os === "macos")) showToast(t("awayWin", { name: d.name }), 5000);
}

// 把没挨着的电脑就近贴到本机这一群的边上（和第一次排列用的同一套规则）
function attachLonely() {
  const before = rects.find((x) => x.dev === localDev() && x.di === 0);
  const [bx, by] = [before.x, before.y];
  const anchor = unit(before);
  rects = normalize(reconnect(rects, anchor, unit), localDev());
  view.ox += bx * view.scale;
  view.oy += by * view.scale;
  render();
  showToast(t("attached", { key: isMac() ? "⌘Z" : "Ctrl+Z" }), 3000);
}

async function setCollab(on, push = true) {
  collab = on;
  $("collab").checked = on;
  // 开着时一句话说清怎么回来；关着时不用解释
  $("mode-note").textContent = on ? t("noteOn", { esc: escKey() }) : "";
  $("mode-note").hidden = !on;
  document.body.classList.toggle("collab-on", on);
  updateFakeTray();
  if (push) await api.setCollabMode(on);
}

$("collab").addEventListener("change", (e) => setCollab(e.target.checked));
$("group-btn").addEventListener("click", makeGroup);

// —— 自动保存 + 撤销：摆完就生效，不用再点「保存」；放错了按 ⌘Z / Ctrl+Z 退回去 ——
// 每次改动（拖完、调完大小、断开连接点、编组、恢复默认）都会走到 renderSide()，在那里发现改动就存。
const undoStack = []; // 每一步之前的样子
let lastSnap = null; // 上次存下的样子
let saveTimer = 0;
const MAX_UNDO = 50;

function snapshot() {
  return { pos: positionsOf(rects), groups: structuredClone(groups), disabled: [...disabled], away: [...away], pinned: { ...pinned } };
}

function layoutJson() {
  // v3：每块屏一条（位置 + 大小，单位 0.25 毫米）；devices 里是每台电脑第一块屏的位置，给只认电脑的地方用。
  // pose 留给以后的 VR/AR 版（三维位置和朝向）。
  const first = (id) => rects.find((r) => r.dev === id && r.di === 0);
  return {
    version: 3,
    devices: devices.map((d) => ({ id: d.id, x: first(d.id)?.x ?? 0, y: first(d.id)?.y ?? 0, pose: null })),
    displays: rects.map((r) => ({ id: r.id, x: r.x, y: r.y, w: r.w, h: r.h })),
    groups,
    // 只留两头都是已配对电脑的断开记录（测试或忘掉的电脑留下的不要再存）
    links: { disabled: [...disabled].filter((k) => k.split("|").every((id) => devices.some((d) => d.id === id.split("/")[0]))).sort() },
    away: [...away].sort(),
    pinned: Object.fromEntries(sortedPins(pinned)),
  };
}

// 有改动就记一步撤销，稍等一下再写盘（连续几下改动合成一次同步给别的电脑）
function autosave() {
  if (key() === saved) return;
  if (lastSnap) undoStack.push(lastSnap);
  if (undoStack.length > MAX_UNDO) undoStack.shift();
  lastSnap = snapshot();
  saved = key();
  clearTimeout(saveTimer);
  saveTimer = setTimeout(() => {
    saveTimer = 0;
    api.saveLayout(layoutJson());
  }, 250);
}

// 还没写盘的改动先写掉，免得马上读回来的是旧排列
async function flushSave() {
  if (!saveTimer) return;
  clearTimeout(saveTimer);
  saveTimer = 0;
  await api.saveLayout(layoutJson());
}

function undo() {
  const prev = undoStack.pop();
  if (!prev) return;
  for (const r of rects) {
    const p = prev.pos[r.id];
    if (p) Object.assign(r, p);
  }
  groups = prev.groups;
  disabled = new Set(prev.disabled);
  away = new Set(prev.away ?? []);
  pinned = { ...(prev.pinned ?? {}) };
  lastSnap = snapshot();
  saved = key();
  clearTimeout(saveTimer);
  saveTimer = 0;
  api.saveLayout(layoutJson());
  render();
  showToast(t("undone"), 1600);
}

// 外面（别的电脑、命令行）改了排列：以那个为准，重新开始记撤销
function resetHistory() {
  undoStack.length = 0;
  lastSnap = snapshot();
}

$("undo").addEventListener("click", undo);
document.addEventListener("keydown", (e) => {
  if (mode !== "arrange" || e.target.closest("input, select, textarea") || live.isOpen()) return;
  if ((e.metaKey || e.ctrlKey) && !e.shiftKey && e.key.toLowerCase() === "z") {
    e.preventDefault();
    undo();
  }
});

$("reset").addEventListener("click", () => {
  closeSettings();
  setView("arrange");
  rects = defaultRects(devices, unit);
  autoFit = true;
  fitView();
  render();
  showToast(t("resetDone", { key: isMac() ? "⌘Z" : "Ctrl+Z" }), 3500, { label: t("undo"), run: undo });
});

$("identify").addEventListener("click", () => {
  stage.classList.add("identify");
  setTimeout(() => stage.classList.remove("identify"), 1800);
});

// —— 设置：不常改的开关收在这里，侧栏只留电脑 ——
function openSettings() {
  $("settings-sheet").hidden = false;
  refreshAutostart();
  renderUpdate();
  renderSwitchPrefs();
  $("settings-close").focus();
}
function closeSettings() {
  $("settings-sheet").hidden = true;
}
$("settings-btn").addEventListener("click", openSettings);
$("settings-close").addEventListener("click", closeSettings);
$("settings-sheet").addEventListener("click", (e) => e.target === e.currentTarget && closeSettings());
document.addEventListener("keydown", (e) => e.key === "Escape" && !$("settings-sheet").hidden && closeSettings());
$("pref-auto-on").addEventListener("change", async (e) => {
  const now = await api.setAutostart(e.target.checked);
  if (now != null) e.target.checked = now;
});

// —— 切换电脑：热键直达、过屏边、四角、锁住光标、找光标（共用偏好，所有电脑一样）——
const SWITCH_KEYS = ["ctrlAlt", "ctrlShift", "altShift", "off"];
let switchPrefs = {};

function modsLabel(k) {
  const mac = isMac();
  return { ctrlAlt: mac ? "Ctrl+Option" : "Ctrl+Alt", ctrlShift: "Ctrl+Shift", altShift: mac ? "Option+Shift" : "Alt+Shift" }[k] ?? "";
}

async function setupSwitchPrefs() {
  switchPrefs = await api.sharedPrefs();
  const keys = $("pref-switch-keys");
  const mode = $("pref-edge-mode");
  keys.addEventListener("change", () => setSwitchPref("switchKeys", keys.value));
  mode.addEventListener("change", () => setSwitchPref("edgeMode", mode.value));
  $("pref-corners").addEventListener("change", (e) => setSwitchPref("edgeCorners", e.target.checked));
  $("pref-find").addEventListener("change", (e) => setSwitchPref("findCursor", e.target.checked));
  $("pref-lock").addEventListener("change", (e) => api.setLock(e.target.checked));
  renderSwitchPrefs();
}

function setSwitchPref(k, v) {
  switchPrefs = { ...switchPrefs, [k]: v };
  api.setSharedPref(k, v);
  renderSwitchPrefs();
}

async function renderSwitchPrefs() {
  const p = switchPrefs;
  const k = SWITCH_KEYS.includes(p.switchKeys) ? p.switchKeys : "ctrlAlt";
  const keys = $("pref-switch-keys");
  keys.replaceChildren(...SWITCH_KEYS.map((v) => new Option(v === "off" ? t("switchOff") : modsLabel(v), v)));
  keys.value = k;
  const mods = modsLabel(k === "off" ? "ctrlAlt" : k);
  $("pref-switch-tip").textContent = t("prefSwitchKeysTip", { keys: mods });
  $("pref-lock-tip").textContent = t("prefLockTip", { keys: mods });
  const mode = $("pref-edge-mode");
  mode.replaceChildren(...[["instant", "edgeInstant"], ["dwell", "edgeDwell"], ["double", "edgeDouble"]].map(([v, l]) => new Option(t(l), v)));
  mode.value = ["dwell", "double"].includes(p.edgeMode) ? p.edgeMode : "instant";
  $("pref-corners").checked = p.edgeCorners !== false;
  $("pref-find").checked = p.findCursor !== false;
  const st = await api.engineStatus();
  $("pref-lock").checked = !!st?.locked;
  await renderHotkeyNums(k !== "off");
}

// 每台电脑一个编号（1..9）：在这里改，所有电脑跟着改
async function renderHotkeyNums(on) {
  const list = $("pref-nums");
  list.hidden = !on;
  if (!on) return list.replaceChildren();
  const devs = await api.listDevices();
  const nums = Object.fromEntries(devs.map((d, i) => [d.id, d.hotkey ?? (i < 9 ? i + 1 : 0)]));
  list.replaceChildren(
    ...[...devs]
      .sort((a, b) => (nums[a.id] || 99) - (nums[b.id] || 99))
      .map((d) => {
        const li = document.createElement("li");
        const sel = document.createElement("select");
        sel.setAttribute("aria-label", d.name);
        sel.append(new Option(t("hotkeyNone"), "0"), ...[1, 2, 3, 4, 5, 6, 7, 8, 9].map((n) => new Option(String(n), String(n))));
        sel.value = String(nums[d.id] || 0);
        sel.addEventListener("change", () => {
          const n = Number(sel.value);
          const next = { ...nums };
          // 这个号原来是别的电脑的：两台对调
          const other = Object.keys(next).find((id) => id !== d.id && next[id] === n && n > 0);
          if (other) next[other] = nums[d.id];
          next[d.id] = n;
          setSwitchPref("switchNums", next);
          setTimeout(() => renderHotkeyNums(true), 300); // 等核心按新编号算完
        });
        const name = document.createElement("span");
        name.textContent = d.name;
        li.append(sel, name);
        return li;
      }),
  );
}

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
  $("tray-open").addEventListener("click", () => setView("arrange"));
  $("tray-overview").addEventListener("click", () => setView("overview"));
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
  // 在别的电脑上选过语言：这台也用它
  const shared = await api.sharedPrefs();
  if (shared.lang && languages()[shared.lang] && shared.lang !== lang) setLang(shared.lang);
  sel.value = lang;
  apply();
  api.setLanguage(lang); // 面板记住的语言可能和系统不同，托盘以面板为准
  const relang = (l) => {
    setLang(l);
    sel.value = lang;
    api.setLanguage(lang); // 托盘菜单跟着换
    render();
    renderNearby();
    setCollab(collab, false);
    renderSwitchPrefs();
  };
  sel.addEventListener("change", () => {
    relang(sel.value);
    api.setSharedPref("lang", lang); // 所有电脑一起换
  });
  api.onPrefsChanged((p) => {
    if (p.lang && languages()[p.lang] && p.lang !== lang) relang(p.lang);
    if (typeof p.ring === "boolean") $("pref-border").checked = p.ring;
    if (typeof p.gameEdge === "boolean") $("pref-game-edge").checked = p.gameEdge;
    if (p.rev) {
      switchPrefs = p;
      renderSwitchPrefs();
    }
    if (typeof p.keepAwake === "boolean") $("pref-keep-awake").checked = p.keepAwake;
    if (typeof p.autoUpdate === "boolean") $("pref-auto-update").checked = p.autoUpdate;
    if (typeof p.lockTogether === "boolean") $("pref-lock-together").checked = p.lockTogether;
    if (typeof p.monitorControl === "string") setMonMode(p.monitorControl);
  });
}

// —— 真实连接：配对、通知 ——
let pairPeer = null; // 正在配对的电脑名（本机发起）

function setupPairing() {
  $("add-btn").addEventListener("click", openAdd);
  $("add-close").addEventListener("click", closeAdd);
  $("add-sheet").addEventListener("pointerdown", (e) => {
    if (e.target !== $("add-sheet")) return;
    // 正等着输入配对码：点旁边关掉 = 取消，对方屏幕上的码也要收起来
    if (!$("add-code").hidden) api.pairCancel();
    closeAdd();
  });
  $("code-cancel").addEventListener("click", () => (api.pairCancel(), closeAdd()));
  const input = $("code-input");
  input.addEventListener("input", () => {
    // 只留数字，三位一组显示
    const digits = input.value.replace(/\D/g, "").slice(0, 6);
    input.value = digits.length > 3 ? `${digits.slice(0, 3)} ${digits.slice(3)}` : digits;
    $("code-submit").disabled = digits.length !== 6;
    $("code-error").hidden = true;
    // 输满 6 位（或粘贴进来）就直接提交，不用再点按钮
    if (digits.length === 6) $("add-code").requestSubmit();
  });
  $("add-code").addEventListener("submit", (e) => {
    e.preventDefault();
    const digits = input.value.replace(/\D/g, "");
    if (digits.length !== 6 || input.readOnly) return;
    input.readOnly = true; // 码只能试一次，交出去就锁住
    $("code-submit").disabled = true;
    api.pairCode(digits);
  });
  $("req-decline").addEventListener("click", () => (api.pairCancel(), ($("code-sheet").hidden = true)));
  $("perm-open").addEventListener("click", () => api.openPermissionSettings());
  document.addEventListener("keydown", (e) => {
    if (e.key !== "Escape") return;
    if (!$("add-sheet").hidden) (api.pairCancel(), closeAdd());
    if (!$("ai-sheet").hidden) closeAi();
  });
}

// 附近还没配对的电脑，常驻在侧栏电脑列表下面
async function renderNearby() {
  const list = await api.foundDevices();
  const ul = $("nearby");
  ul.replaceChildren(
    ...list.map((f) => {
      const li = document.createElement("li");
      li.innerHTML = `<span class="swatch"></span><span class="dn"></span><button class="ctl"></button>`;
      li.querySelector(".dn").textContent = f.name;
      li.title = `${f.name} · ${OS_LABEL[f.os] ?? f.os}`;
      const b = li.querySelector("button");
      b.textContent = t("connect");
      b.title = t("nearbyTip", { name: f.name });
      b.addEventListener("click", () => {
        b.disabled = true;
        pairPeer = f.name;
        api.pairStart(f.id);
      });
      return li;
    }),
  );
  ul.hidden = $("nearby-h").hidden = !list.length;
}

// 刚配对上：切到排列页、选中新电脑并把它指给用户看，告诉他放在了哪边、不对就拖
function showPlaced(name) {
  const d = devices.find((x) => !x.local && x.name === name);
  if (!d) return showToast(t("pairOk", { name }), 4000);
  setView("arrange");
  select(d.id, false);
  render();
  const box = (rs) => ({
    x0: Math.min(...rs.map((r) => r.x)), y0: Math.min(...rs.map((r) => r.y)),
    x1: Math.max(...rs.map((r) => r.x + r.w)), y1: Math.max(...rs.map((r) => r.y + r.h)),
  });
  const a = box(rects.filter((r) => r.dev === localDev()));
  const b = box(rects.filter((r) => r.dev === d.id));
  const side = b.x0 >= a.x1 ? "sideRight" : b.x1 <= a.x0 ? "sideLeft" : b.y0 >= a.y1 ? "sideBottom" : "sideTop";
  showToast(t("pairPlaced", { name, side: t(side) }), 7000);
  for (const r of rects) if (r.dev === d.id) els.get(r.id)?.classList.add("just-added");
  setTimeout(() => stage.querySelectorAll(".just-added").forEach((el) => el.classList.remove("just-added")), 2400);
}

let foundTimer = 0;
async function openAdd() {
  pairPeer = null;
  $("add-pick").hidden = false;
  $("add-code").hidden = true;
  $("add-close-row").hidden = false;
  $("add-sheet").hidden = false;
  await renderFound();
  clearInterval(foundTimer);
  foundTimer = setInterval(renderFound, 1500);
}

function closeAdd() {
  clearInterval(foundTimer);
  $("add-sheet").hidden = true;
  pairPeer = null;
}

async function renderFound() {
  const list = await api.foundDevices();
  const ul = $("found-list");
  ul.replaceChildren(
    ...list.map((f) => {
      const li = document.createElement("li");
      li.innerHTML = `<span class="os"></span><span class="fn"></span><button class="btn small prominent"></button>`;
      li.querySelector(".os").textContent = OS_LABEL[f.os] ?? f.os;
      li.querySelector(".fn").textContent = f.name;
      if (f.bluetooth) li.querySelector(".fn").after(btGlyph("foundBluetooth"));
      const b = li.querySelector("button");
      b.textContent = t("connect");
      b.addEventListener("click", () => {
        b.disabled = true;
        pairPeer = f.name;
        api.pairStart(f.id);
      });
      return li;
    }),
  );
  $("found-empty").hidden = list.length > 0;
}

function showCodeEntry(peer) {
  clearInterval(foundTimer);
  pairPeer = peer;
  $("add-sheet").hidden = false;
  $("add-pick").hidden = true;
  $("add-close-row").hidden = true;
  $("add-code").hidden = false;
  $("code-title").textContent = t("pairEnterTitle", { name: peer });
  $("code-sub").textContent = t("pairEnter", { name: peer });
  const input = $("code-input");
  input.value = "";
  input.readOnly = false;
  $("code-submit").disabled = true;
  $("code-error").hidden = true;
  setTimeout(() => input.focus(), 50);
}

const PAIR_REASON = { wrongCode: "pairWrong", timeout: "pairTimeout", unreachable: "pairUnreachable", cancelled: "pairCancelled" };

// —— 自更新：设置里显示每台的版本和本机的进度 ——
const shortBuild = (tag) => (tag ?? "").replace(/^v0\.1\.0-/, "").replace(/^v/, "");
const UPDATE_WHY = { offline: "updateOffline", noAsset: "updateNoAsset", checksum: "updateChecksum", size: "updateChecksum", notFound: "updateNotFound", noHealth: "updateNoHealth", sign: "updateSign", unsupported: "updateUnsupported" };
const updateWhy = (e) => t(UPDATE_WHY[e] ?? "updateOther", { e });
async function renderUpdate() {
  if ($("settings-sheet").hidden) return;
  const u = await api.updateStatus();
  if (!u) return;
  const busy = ["checking", "downloading", "ready", "installing"].includes(u.phase);
  $("update-btn").disabled = busy;
  let state = "";
  if (u.phase === "checking") state = t("updateChecking");
  else if (u.phase === "downloading") state = t("updateDownloading", { v: shortBuild(u.target), p: u.total ? Math.round((u.done / u.total) * 100) : 0 });
  else if (u.phase === "ready") state = t(u.manual ? "updateInstalling" : "updateReady", { v: shortBuild(u.target) });
  else if (u.phase === "installing") state = t("updateInstalling", { v: shortBuild(u.target) });
  else if (u.phase === "upToDate") state = t("updateUpToDate");
  else if (u.phase === "failed") state = updateWhy(u.error);
  else if (u.last && u.last.ok === false && u.last.tag !== u.build) state = t("updateRolledBack", { v: shortBuild(u.last.tag) });
  const others = devices.filter((d) => !d.local && d.build).map((d) => `${d.name} ${shortBuild(d.build)}`);
  $("update-tip").textContent = [t("updateThis", { v: shortBuild(u.build) }), ...others, state].filter(Boolean).join(" · ");
  if (u.phase === "downloading") setTimeout(renderUpdate, 1000);
}

async function onEngine(n) {
  switch (n.type) {
    case "update":
      return renderUpdate();
    case "maskNote":
      return showToast(t(`maskNote_${n.why}`, { name: n.name }), 8000);
    case "updateRestart":
      return showToast(t("updateInstalling", { v: shortBuild(n.tag) }), 8000);
    case "devices":
      await refreshDevices();
      return renderUpdate();
    case "layout":
    case "perms":
      return refreshDevices();
    case "permRequested": {
      const what = t(PERM_LABEL[n.kind] ?? n.kind);
      showToast(t("permRequestedBy", { name: n.by, what }), 8000);
      return refreshPermission();
    }
    case "parkFailed":
      return showToast(t("parkFailed"), 8000);
    case "idleEnabled":
      return n.ok ? undefined : showToast(t("idleFailed"), 8000);
    case "inputLearn": {
      const local = devices.find((d) => d.local);
      const screen = local?.displays.find((s) => s.id === n.display)?.name ?? n.display;
      return showToast(t(n.done ? "inputLearned" : "inputLearn", { screen }), n.done ? 4000 : 12000);
    }
    case "found":
      renderNearby();
      if (!$("add-sheet").hidden && !$("add-pick").hidden) renderFound();
      return;
    case "pairCode":
      $("req-sub").textContent = t("pairRequestBody", { name: n.peer });
      $("req-code").textContent = `${n.code.slice(0, 3)} ${n.code.slice(3)}`;
      $("code-sheet").hidden = false;
      return;
    case "pairWaiting":
      return showCodeEntry(n.peer);
    case "pairDone":
      $("code-sheet").hidden = true;
      if (n.ok) {
        closeAdd();
        setCollab(true, false);
        await refreshDevices();
        renderNearby();
        return showPlaced(n.peer);
      }
      renderNearby(); // 没配上：「连接」按钮要能再点
      if (n.reason === "cancelled" && $("add-sheet").hidden) return;
      if (!$("add-code").hidden && n.reason === "wrongCode") {
        // 码只能试一次：回到列表重新发起
        $("code-error").textContent = t("pairWrong");
        $("code-error").hidden = false;
        setTimeout(() => !$("add-sheet").hidden && openAdd(), 1600);
        return;
      }
      closeAdd();
      showToast(t(PAIR_REASON[n.reason] ?? "pairFailed", { name: n.peer }), 4000);
      return;
    case "locked":
      $("pref-lock").checked = n.on;
      return;
    case "focus":
      return showToast(n.dev ? t("focusRemote", { name: n.name, key: escKey() }) : t("focusBack"), n.dev ? 3500 : 1600);
    case "controlledBy":
      document.body.classList.toggle("controlled", !!n.dev);
      if (n.dev) showToast(t("controlledBy", { name: n.name }), 3000);
      return;
    case "permission":
      return refreshPermission();
    case "agentAccess":
    case "agentDriving":
      if (!$("ai-sheet").hidden) renderAgent();
      return;
    case "agentAccessRequested":
      return showAgentRequest(n);
    case "buttonStuck":
      return showStuck(n.buttons || []);
    case "agentStopped":
      showToast(t("agentStopped"), 5000);
      if (!$("ai-sheet").hidden) renderAgent();
      return;
    case "transfer":
      return drop.onEngine(n);
    case "watchError":
    case "viewEnded":
    case "screenPermissionNeeded":
    case "watched":
      return live.onEngine(n);
  }
}

async function refreshPermission() {
  const s = await api.engineStatus();
  $("perm").hidden = !s || s.permission || !isMac();
  const st = $("perm-ax-state");
  if (st) {
    const ok = !!s?.permission;
    st.textContent = t(ok ? "permOk" : "permMissing");
    st.classList.toggle("ok", ok);
    $("perm-ax-btn").hidden = ok;
  }
}

let fwBusy = false;
async function refreshFirewall() {
  if (isMac() || fwBusy) return;
  const st = await api.firewallStatus();
  showFirewall(st);
}

function showFirewall(st) {
  const ok = st === "ok" || st === "notNeeded";
  const el = $("perm-fw-state");
  el.textContent = t(ok ? "permOk" : st === "blocked" ? "permBlocked" : "permMissing");
  el.classList.toggle("ok", ok);
  $("perm-fw-btn").hidden = ok;
}

// —— 第一次打开：基础权限引导 ——
let welcomeTimer = 0;
async function setupWelcome() {
  document.body.classList.add(isMac() ? "os-mac" : "os-win");
  $("perm-ax-btn").addEventListener("click", async () => {
    await api.requestPermissions();
    api.openPermissionSettings();
  });
  $("perm-fw-btn").addEventListener("click", async () => {
    // 弹一次 Windows 管理员确认；放行后状态变「已允许」
    fwBusy = true;
    $("perm-fw-btn").disabled = true;
    try {
      showFirewall(await api.fixFirewall());
    } finally {
      fwBusy = false;
      $("perm-fw-btn").disabled = false;
    }
  });
  $("perm-auto-on").addEventListener("change", async (e) => {
    const now = await api.setAutostart(e.target.checked);
    if (now != null) e.target.checked = now;
  });
  $("welcome-done").addEventListener("click", async () => {
    await api.finishOnboarding();
    clearInterval(welcomeTimer);
    $("welcome-sheet").hidden = true;
  });
  if (await api.needsOnboarding()) openWelcome();
  api.onPanelShown(async () => {
    if ($("welcome-sheet").hidden && (await api.needsOnboarding())) openWelcome();
  });
}

async function refreshAutostart() {
  const on = await api.getAutostart();
  $("perm-auto").hidden = $("pref-auto").hidden = on == null;
  $("perm-auto-on").checked = $("pref-auto-on").checked = !!on;
}

function openWelcome() {
  $("welcome-sheet").hidden = false;
  refreshAutostart();
  refreshPermission();
  refreshFirewall();
  clearInterval(welcomeTimer);
  // 用户去系统设置里打开开关后，这里自动变成「已允许」
  welcomeTimer = setInterval(refreshPermission, 1000);
}

// 电脑列表或排列变了（新配对、上下线、别的电脑改了排列）
async function refreshDevices() {
  if (editing()) return void (refreshLater = true);
  await flushSave();
  const next = await api.listDevices();
  const stored = await api.loadLayout();
  // 读的这一会儿里用户动了手：读到的是改之前的，等改完（或存完）再读
  if (editing()) return void (refreshLater = true);
  if (saveTimer) return refreshDevices();
  const changedSet = next.map((d) => d.id).join() !== devices.map((d) => d.id).join();
  const sameGeo = JSON.stringify(next.map((d) => d.displays)) === JSON.stringify(devices.map((d) => d.displays));
  if (key() === saved || changedSet || !sameGeo) {
    // 没有未保存的改动：整个重读（包括别的电脑同步过来的排列）
    const clean = key() === saved;
    const keep = clean ? null : positionsOf(rects);
    devices = next;
    if (clean) {
      groups = loadGroups(stored);
      disabled = new Set(stored?.links?.disabled ?? []);
      away = new Set(stored?.away ?? []);
      pinned = { ...(stored?.pinned ?? {}) };
      rects = mergeLayout(stored, devices);
      saved = key();
      resetHistory();
      upgradeLayout(stored);
    } else {
      rects = mergeLayout({ version: 3, displays: Object.entries(keep).map(([id, p]) => ({ id, ...p })) }, devices);
    }
    if (!devices.some((d) => d.id === focus)) focus = localDev();
    selected = new Set([...selected].filter((id) => devices.some((d) => d.id === id)));
    if (!selected.size) selected = new Set([focus]);
    if (autoFit) fitView();
  } else {
    // 只是在线状态 / 延迟变了：只有画在屏上的东西（名字、在线）变了才重建屏幕元素。
    // 重建会把实时画面的画布换掉，频繁重建看起来就是在闪
    const look = (ds) => JSON.stringify(ds.map((d) => [d.id, d.name, d.online, d.absent ?? "", d.local, d.os, d.elsewhere ?? [], d.owners ?? {}, d.why ?? {}, d.dark ?? [], d.masked ?? [], (d.idle ?? []).map((m) => [m.name, m.usedOn ?? ""]), d.known ?? []]));
    const same = look(next) === look(devices);
    devices = next;
    if (same) return renderSide();
  }
  render();
}

init();

// —— 连接 AI 助手 ——
// 一键写进本机装了的助手的 MCP 配置；别的助手复制提示词或程序路径发过去，它自己接
let aiInfo = null;
const AI_MONO = { "claude-desktop": "C", "claude-code": "C>", cursor: "Cu", windsurf: "W", codex: "Cx", gemini: "G", vscode: "VS" };

async function openAi(asked = false) {
  $("ai-sheet").hidden = false;
  if (!asked) $("agent-ask").hidden = true;
  await Promise.all([renderAgent(), renderAi()]);
  if (!asked) $("ai-close").focus();
}
function closeAi() {
  $("ai-sheet").hidden = true;
}

async function renderAi() {
  aiInfo = await api.aiClients();
  const list = $("ai-list");
  list.replaceChildren();
  // 装了的在前；没装的只列名字，免得用户以为点了就能用
  const all = aiInfo?.clients ?? [];
  const cs = all.filter((c) => c.installed || c.connected);
  // 没装的不占一行，只在底下写一句「也支持」
  const missing = all.filter((c) => !c.installed && !c.connected);
  $("ai-more").textContent = missing.length ? t("aiAlso", { names: missing.map((c) => c.name).join(t("listSep")) }) : "";
  $("ai-more").hidden = !missing.length;
  for (const c of cs) {
    const li = document.createElement("li");
    li.classList.toggle("missing", !c.installed);
    const mono = document.createElement("span");
    mono.className = "ai-mono";
    mono.textContent = AI_MONO[c.id] ?? c.name[0];
    const text = document.createElement("span");
    text.className = "perm-text";
    const b = document.createElement("b");
    b.textContent = c.name;
    text.append(b);
    if (!c.installed) {
      const sm = document.createElement("small");
      sm.textContent = t("aiNotInstalled");
      text.append(sm);
    }
    li.append(mono, text);
    if (c.connected) {
      const st = document.createElement("span");
      st.className = "perm-state ok";
      st.textContent = t("aiConnected");
      li.append(st);
    }
    if (c.installed || c.connected) {
      const btn = document.createElement("button");
      btn.className = c.connected ? "btn small" : "btn small prominent";
      btn.textContent = t(c.connected ? "aiDisconnect" : "aiConnectBtn");
      btn.addEventListener("click", async () => {
        btn.disabled = true;
        const on = !c.connected;
        let r;
        try {
          r = await api.aiConnect([c.id], on);
        } catch (e) {
          r = { ok: false, results: [{ ok: false, error: String(e) }] };
        }
        const res = r?.results?.[0];
        if (r?.ok) showToast(t(on ? "aiDone" : "aiRemoved", { name: c.name }), on ? 5000 : 2600);
        else showToast(t("aiFailed", { name: c.name, error: res?.error ?? "?" }), 8000);
        renderAi();
      });
      li.append(btn);
    }
    list.append(li);
  }
  $("ai-none").hidden = cs.length > 0;
  $("ai-path").textContent = aiInfo?.command ?? "";
}

// —— 助手能做什么：所有电脑一起，或逐台；关 / 只看 / 操作 ——
const AGENT_LEVELS = ["off", "view", "control"];
function agentSeg(level, onPick, label) {
  const seg = document.createElement("div");
  seg.className = "seg agent-seg";
  seg.setAttribute("role", "radiogroup");
  seg.setAttribute("aria-label", label);
  for (const l of AGENT_LEVELS) {
    const b = document.createElement("button");
    b.type = "button";
    b.setAttribute("role", "radio");
    b.setAttribute("aria-checked", String(l === level));
    b.dataset.level = l;
    b.textContent = t("agent_" + l);
    b.addEventListener("click", () => l !== level && onPick(l));
    seg.append(b);
  }
  return seg;
}

async function renderAgent(info) {
  info ??= await api.agentAccess();
  if (!info?.devices) return;
  const list = $("agent-list");
  list.replaceChildren();
  const pick = async (id, level) => {
    $("agent-ask").hidden = true;
    const hours = Number($("agent-hours").value);
    // 第一次打开「操作」时说清楚怎么停
    if (level === "control") showToast(t("agentStopHint", { keys: escKey() }), 5000);
    renderAgent(await api.agentAllow(id, level, hours));
  };
  const row = (name, sub, level, id, cls) => {
    const li = document.createElement("li");
    if (cls) li.className = cls;
    const text = document.createElement("span");
    text.className = "perm-text";
    const b = document.createElement("b");
    b.textContent = name;
    text.append(b);
    if (sub) {
      const sm = document.createElement("small");
      sm.textContent = sub;
      text.append(sm);
    }
    li.dataset.id = id;
    li.append(text, agentSeg(level, (l) => pick(id, l), name));
    list.append(li);
  };
  // 「所有电脑」：逐台都一样时显示那一级，不一样时三个都不亮
  const levels = new Set(info.devices.map((d) => d.level));
  row(t("agentAll"), t("agentAllSub"), levels.size === 1 ? [...levels][0] : null, "all", "agent-all");
  for (const d of info.devices) {
    const sub = d.local ? t("agentThis") : d.online ? "" : t("agentOffline");
    row(d.name, sub, d.level, d.id, info.operating === d.id ? "agent-active" : "");
  }
  $("agent-left").textContent = info.untilMs ? t("agentUntil", { time: new Date(info.untilMs).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }) }) : "";
  const log = await api.agentLog(6);
  const items = log?.log ?? [];
  $("agent-log-box").hidden = !items.length;
  $("agent-log").replaceChildren(
    ...items.map((e) => {
      const li = document.createElement("li");
      const when = new Date(e.t).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
      const act = t("agentAct_" + e.act) === "agentAct_" + e.act ? e.act : t("agentAct_" + e.act);
      li.textContent = `${when}  ${act}${e.name && e.name !== "all" ? " · " + e.name : ""}${e.level ? " → " + t("agent_" + e.level) : ""}`;
      return li;
    }),
  );
}

// 助手请求授权：打开「连接 AI 助手」滚到「助手能做什么」，把那一行标出来；点不点由人定
async function showAgentRequest(n) {
  await openAi(true);
  const msg = t(n.dev ? "agentAsks" : "agentAsksAll", { name: n.name ?? "", level: t("agent_" + n.level) }) + (n.why ? ` ${t("agentWhy", { why: n.why })}` : "");
  $("agent-ask").textContent = msg;
  $("agent-ask").hidden = false;
  const rows = [...$("agent-list").children];
  const row = n.dev ? rows.find((li) => li.dataset.id === n.dev) : rows[0];
  row?.classList.add("asked");
  row?.querySelector(`button[data-level=${n.level}]`)?.focus();
  $("agent-title").scrollIntoView({ block: "start", behavior: "smooth" });
}

function aiPrompt() {
  const path = aiInfo?.command ?? "ultralinking";
  const json = JSON.stringify({ mcpServers: { ultralinking: { command: path, args: ["mcp"] } } }, null, 2);
  // Windows 上助手多半用 PowerShell：带引号的路径前面要加 & 才能运行
  const run = /\.exe$/i.test(path) ? `& "${path}"` : `"${path}"`;
  return t("aiPrompt", { path, json, run });
}

async function copyText(text, btn) {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    // 没有剪贴板权限时退回老办法
    const ta = document.createElement("textarea");
    ta.value = text;
    document.body.append(ta);
    ta.select();
    document.execCommand("copy");
    ta.remove();
  }
  const old = btn.textContent;
  btn.textContent = t("aiCopied");
  setTimeout(() => (btn.textContent = old), 1400);
}

$("ai-btn").addEventListener("click", () => openAi());
$("ai-close").addEventListener("click", closeAi);
$("ai-sheet").addEventListener("pointerdown", (e) => e.target === $("ai-sheet") && closeAi());
$("ai-copy-prompt").addEventListener("click", (e) => copyText(aiPrompt(), e.currentTarget));
$("ai-copy-path").addEventListener("click", (e) => copyText(aiInfo?.command ?? "", e.currentTarget));
