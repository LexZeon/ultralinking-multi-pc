// 布局计算：吸附、重叠检测、连通性、邻接边。
// 坐标都用「虚拟桌面像素」，和真实分辨率一致，方便以后直接拿来做光标跨屏。

export const MIN_OVERLAP = 100; // 两块屏幕至少要共享这么多像素的边，光标才能穿过去

export function overlaps(a, b) {
  return a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y;
}

function clamp(v, lo, hi) {
  return Math.max(lo, Math.min(hi, v));
}

// 把被拖动的矩形 r 吸附到某块屏幕的边上，选离放手位置最近且不和别的屏幕重叠的位置。
export function snap(r, others, alignThreshold = 120) {
  if (others.length === 0) return { x: r.x, y: r.y };
  const candidates = [];
  for (const o of others) {
    const yRange = [o.y - r.h + MIN_OVERLAP, o.y + o.h - MIN_OVERLAP];
    const xRange = [o.x - r.w + MIN_OVERLAP, o.x + o.w - MIN_OVERLAP];
    const cy = alignY(clamp(r.y, ...yRange), r, o, alignThreshold);
    const cx = alignX(clamp(r.x, ...xRange), r, o, alignThreshold);
    candidates.push({ x: o.x - r.w, y: cy }); // 放左边
    candidates.push({ x: o.x + o.w, y: cy }); // 放右边
    candidates.push({ x: cx, y: o.y - r.h }); // 放上面
    candidates.push({ x: cx, y: o.y + o.h }); // 放下面
  }
  let best = null;
  let bestD = Infinity;
  for (const c of candidates) {
    const test = { ...r, x: c.x, y: c.y };
    if (others.some((o) => overlaps(test, o))) continue;
    const d = Math.hypot(c.x - r.x, c.y - r.y);
    if (d < bestD) {
      bestD = d;
      best = c;
    }
  }
  return best ?? { x: r.x, y: r.y };
}

// 靠近时顶边/底边/中线自动对齐，和系统显示器设置手感一样
function alignY(y, r, o, t) {
  const opts = [o.y, o.y + o.h - r.h, o.y + (o.h - r.h) / 2];
  for (const v of opts) if (Math.abs(y - v) < t) return Math.round(v);
  return Math.round(y);
}
function alignX(x, r, o, t) {
  const opts = [o.x, o.x + o.w - r.w, o.x + (o.w - r.w) / 2];
  for (const v of opts) if (Math.abs(x - v) < t) return Math.round(v);
  return Math.round(x);
}

// 找出所有相邻的边：A 的哪条边接着 B，共享了多长
export function adjacency(rects) {
  const edges = [];
  for (let i = 0; i < rects.length; i++) {
    for (let j = 0; j < rects.length; j++) {
      if (i === j) continue;
      const a = rects[i];
      const b = rects[j];
      const vShared = Math.min(a.y + a.h, b.y + b.h) - Math.max(a.y, b.y);
      const hShared = Math.min(a.x + a.w, b.x + b.w) - Math.max(a.x, b.x);
      if (a.x + a.w === b.x && vShared > 0) edges.push({ from: a.id, to: b.id, side: "right", shared: vShared });
      if (a.y + a.h === b.y && hShared > 0) edges.push({ from: a.id, to: b.id, side: "bottom", shared: hShared });
    }
  }
  return edges;
}

// 拖走一块后，可能有别的电脑和大家断开了（比如原来夹在中间的那块被拖走）。
// 像系统显示器设置一样，把断开的电脑就近吸回到主群上。anchorId 那块所在的群不动。
export function reconnect(rects, anchorId) {
  const out = rects.map((r) => ({ ...r }));
  for (let guard = 0; guard < out.length; guard++) {
    const group = component(out, anchorId);
    if (group.size === out.length) break;
    // 离主群最近的那块先吸回去
    const inGroup = out.filter((r) => group.has(r.id));
    const loose = out
      .filter((r) => !group.has(r.id))
      .map((r) => ({ r, d: Math.min(...inGroup.map((g) => gap(r, g))) }))
      .sort((a, b) => a.d - b.d)[0].r;
    const others = out.filter((o) => o !== loose);
    Object.assign(loose, snap(loose, inGroup.length ? inGroup : others, 0));
    // snap 只避开主群，确认不和其他散块重叠
    if (others.some((o) => overlaps(loose, o))) Object.assign(loose, snap(loose, others, 0));
  }
  return out;
}

function gap(a, b) {
  const dx = Math.max(0, Math.max(a.x, b.x) - Math.min(a.x + a.w, b.x + b.w));
  const dy = Math.max(0, Math.max(a.y, b.y) - Math.min(a.y + a.h, b.y + b.h));
  return Math.hypot(dx, dy);
}

function component(rects, startId) {
  const edges = adjacency(rects);
  const seen = new Set([startId]);
  const stack = [startId];
  while (stack.length) {
    const cur = stack.pop();
    for (const e of edges) {
      const next = e.from === cur ? e.to : e.to === cur ? e.from : null;
      if (next && !seen.has(next)) {
        seen.add(next);
        stack.push(next);
      }
    }
  }
  return seen;
}

export function isConnected(rects) {
  if (rects.length <= 1) return true;
  const edges = adjacency(rects);
  const seen = new Set([rects[0].id]);
  const stack = [rects[0].id];
  while (stack.length) {
    const cur = stack.pop();
    for (const e of edges) {
      const next = e.from === cur ? e.to : e.to === cur ? e.from : null;
      if (next && !seen.has(next)) {
        seen.add(next);
        stack.push(next);
      }
    }
  }
  return seen.size === rects.length;
}

// 把整体平移，让「本机」左上角在 (0,0)，和 Windows 主显示器的约定一样
export function normalize(rects, primaryId) {
  const p = rects.find((r) => r.id === primaryId) ?? rects[0];
  const dx = p.x;
  const dy = p.y;
  return rects.map((r) => ({ ...r, x: r.x - dx, y: r.y - dy }));
}

// 默认排法：一字排开
export function defaultLayout(devices) {
  let x = 0;
  return devices.map((d) => {
    const r = { id: d.id, x, y: 0, w: d.width, h: d.height };
    x += d.width;
    return r;
  });
}
