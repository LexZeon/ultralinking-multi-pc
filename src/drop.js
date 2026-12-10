// 总览里拖文件：从本机的 Finder / 资源管理器把文件拖到某台电脑的实时画面上，松手的那个位置就是文件落下的位置。
// 那台电脑先把文件取完（加密、可续传），再把光标移到那里做一次真正的系统拖放——落进文件夹、桌面、聊天窗口都行。
// 拖到地图上的整块屏：按这块屏上的位置；拖到打开的大图上：按画面里的位置（放大、平移过也准）。

import * as api from "./api.js";
import { t } from "./i18n.js";

let ctx; // main.js 给的：stage、mode()、devices()、rects()、viewerTarget(x, y)、toast()
let target = null; // { dev, display, nx, ny, el }
let hint;
const sending = new Map(); // 传输编号 → { dev, el }

export function init(c) {
  ctx = c;
  hint = document.createElement("div");
  hint.className = "drop-hint glass";
  hint.hidden = true;
  ctx.stage.append(hint);
  const wv = window.__TAURI__?.webview?.getCurrentWebview?.();
  wv?.onDragDropEvent((e) => {
    const p = e.payload;
    if (p.type === "leave") return clear();
    const r = window.devicePixelRatio || 1;
    const x = (p.position?.x ?? 0) / r;
    const y = (p.position?.y ?? 0) / r;
    if (p.type === "enter" || p.type === "over") return aim(x, y);
    if (p.type === "drop") {
      aim(x, y);
      const tg = target;
      clear();
      if (tg && p.paths?.length) send(tg, p.paths);
    }
  });
}

function devName(id) {
  return ctx.devices().find((d) => d.id === id)?.name ?? id;
}

// 光标下是哪台电脑的哪块屏、在屏上的什么位置
function pick(x, y) {
  if (ctx.mode() !== "overview") return null;
  const v = ctx.viewerTarget(x, y);
  if (v) return v;
  const el = document.elementFromPoint(x, y)?.closest(".monitor");
  if (!el) return null;
  const r = ctx.rects().find((q) => q.id === el.dataset.id);
  const d = r && ctx.devices().find((q) => q.id === r.dev);
  if (!d || d.local || !d.online) return null;
  const b = el.getBoundingClientRect();
  return { dev: d.id, display: d.displays[r.di].id, nx: (x - b.left) / b.width, ny: (y - b.top) / b.height, el };
}

function aim(x, y) {
  const tg = pick(x, y);
  if (target?.el && target.el !== tg?.el) target.el.classList.remove("drop-target");
  target = tg;
  if (!tg) return (hint.hidden = true);
  tg.el?.classList.add("drop-target");
  hint.textContent = t("dropHere", { name: devName(tg.dev) });
  const sb = ctx.stage.getBoundingClientRect();
  hint.style.left = `${x - sb.left}px`;
  hint.style.top = `${y - sb.top}px`;
  hint.hidden = false;
}

function clear() {
  target?.el?.classList.remove("drop-target");
  target = null;
  hint.hidden = true;
}

async function send(tg, paths) {
  const r = await api.dropFiles(tg.dev, tg.display, tg.nx, tg.ny, paths);
  if (!r?.ok) {
    const why = t(`xferWhy_${r?.error}`);
    ctx.toast(`${t("dropFailed", { name: devName(tg.dev) })}${why.startsWith("xferWhy_") ? "" : " · " + why}`, 5000);
  }
}

// 进度：显示在那台电脑的屏上（地图上每块都显示），带取消
export function onEngine(n) {
  if (n.type !== "transfer" || n.incoming) return;
  const els = [...ctx.stage.querySelectorAll(".monitor")].filter((el) => ctx.rects().find((q) => q.id === el.dataset.id)?.dev === n.dev);
  const el = els[0];
  if (!el) return;
  let s = sending.get(n.id);
  if (!s || !s.node.isConnected) {
    s?.node.remove();
    const node = document.createElement("div");
    node.className = "xfer-pill glass";
    node.innerHTML = `<span class="xfer-text"></span><span class="xfer-bar"><span></span></span><button class="btn small xfer-cancel"></button>`;
    node.querySelector(".xfer-cancel").textContent = t("dropCancel");
    node.querySelector(".xfer-cancel").addEventListener("click", (e) => (e.stopPropagation(), api.cancelTransfer(n.id)));
    node.addEventListener("pointerdown", (e) => e.stopPropagation());
    el.append(node);
    s = { node };
    sending.set(n.id, s);
  }
  const pct = n.total ? Math.min(100, (n.done / n.total) * 100) : 100;
  const name = n.name;
  const text = {
    receiving: t("dropSending", { name }),
    retrying: t("xferRetrying", { name }),
    done: t("dropSending", { name }),
    dropped: t("dropDone", { name }),
    cancelled: t("xferCancelled"),
    failed: t("dropFailed", { name }),
  }[n.state];
  const why = n.state === "failed" || (n.state === "retrying" && n.reason === "permission") ? t(`xferWhy_${n.reason}`) : "";
  s.node.querySelector(".xfer-text").textContent = `${text} · ${n.label}${why && !why.startsWith("xferWhy_") ? " · " + why : ""}`;
  s.node.querySelector(".xfer-bar span").style.width = `${Math.max(3, pct)}%`;
  s.node.className = `xfer-pill glass ${n.state}`;
  const finished = ["dropped", "cancelled", "failed"].includes(n.state);
  s.node.querySelector(".xfer-cancel").hidden = finished;
  if (finished) {
    sending.delete(n.id);
    setTimeout(() => s.node.remove(), n.state === "failed" ? 6000 : 2500);
  }
}
