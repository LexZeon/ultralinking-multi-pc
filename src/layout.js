// 布局计算：吸附、重叠检测、连通性、邻接边。
// 排列的单位是「显示器」。一台电脑自己的几块屏之间的相对位置来自它的系统设置，
// 所以拖动其中一块时，这台电脑的所有屏一起移动；跨电脑的鼠标路线按每块屏的边计算。
// 坐标都是虚拟桌面像素，和真实分辨率一致。

export const MIN_OVERLAP = 100; // 两块屏至少要共享这么多像素的边，光标才能穿过去

export function overlaps(a, b) {
  return a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y;
}

function clamp(v, lo, hi) {
  return Math.max(lo, Math.min(hi, v));
}

// 把设备列表 + 每台电脑的偏移量，展开成一块块显示器矩形
export function displayRects(devices, offsets) {
  const out = [];
  for (const d of devices) {
    const o = offsets[d.id] ?? { x: 0, y: 0 };
    d.displays.forEach((s, i) => {
      out.push({ id: `${d.id}/${s.id}`, dev: d.id, di: i, x: o.x + s.x, y: o.y + s.y, w: s.width, h: s.height });
    });
  }
  return out;
}

// 反过来：从矩形算出每台电脑的偏移量（用第一块屏）
export function offsetsOf(devices, rects) {
  const out = {};
  for (const d of devices) {
    const r = rects.find((x) => x.dev === d.id && x.di === 0);
    if (r) out[d.id] = { x: r.x - d.displays[0].x, y: r.y - d.displays[0].y };
  }
  return out;
}

// 把一组屏（同一台电脑）整体吸附到别的屏边上：选位移最小、且整组都不和别人重叠的位置
export function snapGroup(moving, others, alignThreshold = 120) {
  if (others.length === 0) return { dx: 0, dy: 0 };
  const cands = [];
  for (const m of moving) {
    for (const o of others) {
      const cy = alignY(clamp(m.y, o.y - m.h + MIN_OVERLAP, o.y + o.h - MIN_OVERLAP), m, o, alignThreshold);
      const cx = alignX(clamp(m.x, o.x - m.w + MIN_OVERLAP, o.x + o.w - MIN_OVERLAP), m, o, alignThreshold);
      cands.push({ dx: o.x - m.w - m.x, dy: cy - m.y }); // 放左边
      cands.push({ dx: o.x + o.w - m.x, dy: cy - m.y }); // 放右边
      cands.push({ dx: cx - m.x, dy: o.y - m.h - m.y }); // 放上面
      cands.push({ dx: cx - m.x, dy: o.y + o.h - m.y }); // 放下面
    }
  }
  cands.sort((a, b) => Math.hypot(a.dx, a.dy) - Math.hypot(b.dx, b.dy));
  for (const c of cands) {
    const ok = moving.every((m) => others.every((o) => !overlaps({ ...m, x: m.x + c.dx, y: m.y + c.dy }, o)));
    if (ok) return c;
  }
  return { dx: 0, dy: 0 };
}

export function shift(group, { dx, dy }) {
  for (const r of group) {
    r.x = Math.round(r.x + dx);
    r.y = Math.round(r.y + dy);
  }
}

// 靠近时顶边/底边/中线自动对齐，和系统显示器设置手感一样
function alignY(y, r, o, t) {
  for (const v of [o.y, o.y + o.h - r.h, o.y + (o.h - r.h) / 2]) if (Math.abs(y - v) < t) return Math.round(v);
  return Math.round(y);
}
function alignX(x, r, o, t) {
  for (const v of [o.x, o.x + o.w - r.w, o.x + (o.w - r.w) / 2]) if (Math.abs(x - v) < t) return Math.round(v);
  return Math.round(x);
}

// 所有相邻的边：A 的哪条边接着 B，共享多长
export function adjacency(rects) {
  const edges = [];
  for (const a of rects) {
    for (const b of rects) {
      if (a === b) continue;
      const vShared = Math.min(a.y + a.h, b.y + b.h) - Math.max(a.y, b.y);
      const hShared = Math.min(a.x + a.w, b.x + b.w) - Math.max(a.x, b.x);
      if (a.x + a.w === b.x && vShared > 0) edges.push({ from: a.id, to: b.id, side: "right", shared: vShared });
      if (a.y + a.h === b.y && hShared > 0) edges.push({ from: a.id, to: b.id, side: "bottom", shared: hShared });
    }
  }
  return edges;
}

// 和 anchorDev 连通的电脑集合。同一台电脑的屏天然连通（系统管它们之间的鼠标）。
function component(rects, anchorDev) {
  const devOf = Object.fromEntries(rects.map((r) => [r.id, r.dev]));
  const edges = adjacency(rects);
  const seen = new Set([anchorDev]);
  const stack = [anchorDev];
  while (stack.length) {
    const cur = stack.pop();
    for (const e of edges) {
      const a = devOf[e.from];
      const b = devOf[e.to];
      const next = a === cur ? b : b === cur ? a : null;
      if (next && !seen.has(next)) {
        seen.add(next);
        stack.push(next);
      }
    }
  }
  return seen;
}

export function isConnected(rects) {
  const devs = new Set(rects.map((r) => r.dev));
  if (devs.size <= 1) return true;
  return component(rects, rects[0].dev).size === devs.size;
}

function gap(a, b) {
  const dx = Math.max(0, Math.max(a.x, b.x) - Math.min(a.x + a.w, b.x + b.w));
  const dy = Math.max(0, Math.max(a.y, b.y) - Math.min(a.y + a.h, b.y + b.h));
  return Math.hypot(dx, dy);
}

// 拖走一台后，可能有别的电脑和大家断开了（比如原来夹在中间的那台被拖走）。
// 像系统显示器设置一样，把断开的电脑就近吸回主群。anchorDev 所在的群不动。
export function reconnect(rects, anchorDev) {
  const out = rects.map((r) => ({ ...r }));
  const devCount = new Set(out.map((r) => r.dev)).size;
  for (let guard = 0; guard < devCount; guard++) {
    const group = component(out, anchorDev);
    if (group.size === devCount) break;
    const inGroup = out.filter((r) => group.has(r.dev));
    const looseDevs = [...new Set(out.filter((r) => !group.has(r.dev)).map((r) => r.dev))];
    const nearest = looseDevs
      .map((dev) => ({ dev, d: Math.min(...out.filter((r) => r.dev === dev).flatMap((r) => inGroup.map((g) => gap(r, g)))) }))
      .sort((a, b) => a.d - b.d)[0].dev;
    const moving = out.filter((r) => r.dev === nearest);
    const others = out.filter((r) => r.dev !== nearest);
    shift(moving, snapGroup(moving, inGroup, 0));
    if (moving.some((m) => others.some((o) => overlaps(m, o)))) shift(moving, snapGroup(moving, others, 0));
  }
  return out;
}

// 整体平移，让本机第一块屏的左上角在 (0,0)，和系统主显示器的约定一样
export function normalize(rects, localDev) {
  const p = rects.find((r) => r.dev === localDev && r.di === 0) ?? rects[0];
  const dx = p.x;
  const dy = p.y;
  return rects.map((r) => ({ ...r, x: r.x - dx, y: r.y - dy }));
}

// 默认排法：按电脑一字排开，再把没挨上的吸回来
export function defaultRects(devices) {
  const offsets = {};
  let cursor = 0;
  for (const d of devices) {
    const minX = Math.min(...d.displays.map((s) => s.x));
    const maxX = Math.max(...d.displays.map((s) => s.x + s.width));
    offsets[d.id] = { x: cursor - minX, y: 0 };
    cursor += maxX - minX;
  }
  const local = devices.find((d) => d.local)?.id ?? devices[0]?.id;
  return normalize(reconnect(displayRects(devices, offsets), local), local);
}
