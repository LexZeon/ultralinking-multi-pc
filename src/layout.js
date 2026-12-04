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

// 和 anchor 连通的「单位」集合。单位默认是电脑；编组后整组算一个单位（一起移动）。
// 同一单位里的屏天然连通。blocked(a, b) 为 true 的边不算（用户手动断开的连接）。
const byDev = (r) => r.dev;

function component(rects, anchor, unit = byDev, blocked = () => false) {
  const unitOf = Object.fromEntries(rects.map((r) => [r.id, unit(r)]));
  const edges = adjacency(rects).filter((e) => !blocked(e.from, e.to));
  const seen = new Set([anchor]);
  const stack = [anchor];
  while (stack.length) {
    const cur = stack.pop();
    for (const e of edges) {
      const a = unitOf[e.from];
      const b = unitOf[e.to];
      const next = a === cur ? b : b === cur ? a : null;
      if (next && !seen.has(next)) {
        seen.add(next);
        stack.push(next);
      }
    }
  }
  return seen;
}

export function isConnected(rects, unit = byDev, blocked) {
  const units = new Set(rects.map(unit));
  if (units.size <= 1) return true;
  return component(rects, unit(rects[0]), unit, blocked).size === units.size;
}

// 没有任何边能通到大家的电脑（用来提示）
export function isolated(rects, anchorDev, blocked) {
  const devs = new Set(rects.map(byDev));
  const reach = component(rects, anchorDev, byDev, blocked);
  return [...devs].filter((d) => !reach.has(d));
}

function gap(a, b) {
  const dx = Math.max(0, Math.max(a.x, b.x) - Math.min(a.x + a.w, b.x + b.w));
  const dy = Math.max(0, Math.max(a.y, b.y) - Math.min(a.y + a.h, b.y + b.h));
  return Math.hypot(dx, dy);
}

// 拖走一台后，可能有别的电脑和大家断开了（比如原来夹在中间的那台被拖走）。
// 像系统显示器设置一样，把断开的单位就近吸回主群。anchor 所在的群不动。只看几何上挨没挨着。
export function reconnect(rects, anchor, unit = byDev) {
  const out = rects.map((r) => ({ ...r }));
  const unitCount = new Set(out.map(unit)).size;
  for (let guard = 0; guard < unitCount; guard++) {
    const group = component(out, anchor, unit);
    if (group.size === unitCount) break;
    const inGroup = out.filter((r) => group.has(unit(r)));
    const loose = [...new Set(out.filter((r) => !group.has(unit(r))).map(unit))];
    const nearest = loose
      .map((u) => ({ u, d: Math.min(...out.filter((r) => unit(r) === u).flatMap((r) => inGroup.map((g) => gap(r, g)))) }))
      .sort((a, b) => a.d - b.d)[0].u;
    const moving = out.filter((r) => unit(r) === nearest);
    const others = out.filter((r) => unit(r) !== nearest);
    shift(moving, snapGroup(moving, inGroup, 0));
    if (moving.some((m) => others.some((o) => overlaps(m, o)))) shift(moving, snapGroup(moving, others, 0));
  }
  return out;
}

// 拖动中的磁吸：x、y 各自找最近的「边贴边」或「边对齐、中线对齐」，在阈值内就吸过去。
// 返回位移和要画的参考线（世界坐标）。
export function liveSnap(moving, others, threshold) {
  let bestX = null;
  let bestY = null;
  for (const m of moving) {
    for (const o of others) {
      const xs = [
        [o.x + o.w - m.x, "edge"], [o.x - (m.x + m.w), "edge"], // 贴边
        [o.x - m.x, "align"], [o.x + o.w - (m.x + m.w), "align"], // 左对左、右对右
        [o.x + o.w / 2 - (m.x + m.w / 2), "center"],
      ];
      const ys = [
        [o.y + o.h - m.y, "edge"], [o.y - (m.y + m.h), "edge"],
        [o.y - m.y, "align"], [o.y + o.h - (m.y + m.h), "align"],
        [o.y + o.h / 2 - (m.y + m.h / 2), "center"],
      ];
      for (const [d, kind] of xs) if (Math.abs(d) < threshold && (!bestX || Math.abs(d) < Math.abs(bestX.d))) bestX = { d, kind };
      for (const [d, kind] of ys) if (Math.abs(d) < threshold && (!bestY || Math.abs(d) < Math.abs(bestY.d))) bestY = { d, kind };
    }
  }
  const dx = bestX?.d ?? 0;
  const dy = bestY?.d ?? 0;
  const moved = moving.map((m) => ({ ...m, x: m.x + dx, y: m.y + dy }));
  return { dx, dy, guides: guidesFor(moved, others) };
}

// 找出完全对齐的线：竖线（x 相同）和横线（y 相同），线段覆盖相关的两块屏
export function guidesFor(moving, others) {
  const out = [];
  const seen = new Set();
  const push = (g) => {
    const k = `${g.axis}${Math.round(g.at)}`;
    if (seen.has(k)) {
      const old = out.find((x) => `${x.axis}${Math.round(x.at)}` === k);
      old.from = Math.min(old.from, g.from);
      old.to = Math.max(old.to, g.to);
    } else {
      seen.add(k);
      out.push(g);
    }
  };
  for (const m of moving) {
    for (const o of others) {
      const mx = [m.x, m.x + m.w / 2, m.x + m.w];
      const ox = [o.x, o.x + o.w / 2, o.x + o.w];
      for (const a of mx) for (const b of ox) if (Math.abs(a - b) < 0.5)
        push({ axis: "x", at: a, from: Math.min(m.y, o.y), to: Math.max(m.y + m.h, o.y + o.h) });
      const my = [m.y, m.y + m.h / 2, m.y + m.h];
      const oy = [o.y, o.y + o.h / 2, o.y + o.h];
      for (const a of my) for (const b of oy) if (Math.abs(a - b) < 0.5)
        push({ axis: "y", at: a, from: Math.min(m.x, o.x), to: Math.max(m.x + m.w, o.x + o.w) });
    }
  }
  return out;
}

export function touchesAny(moving, others) {
  return adjacency([...moving, ...others]).some(
    (e) => moving.some((m) => m.id === e.from) !== moving.some((m) => m.id === e.to),
  );
}

// 整体平移，让本机第一块屏的左上角在 (0,0)，和系统主显示器的约定一样
export function normalize(rects, localDev) {
  const p = rects.find((r) => r.dev === localDev && r.di === 0) ?? rects[0];
  const dx = p.x;
  const dy = p.y;
  return rects.map((r) => ({ ...r, x: r.x - dx, y: r.y - dy }));
}

// 默认排法：按电脑一字排开，再把没挨上的吸回来
export function defaultRects(devices, unit = byDev) {
  const offsets = {};
  let cursor = 0;
  for (const d of devices) {
    const minX = Math.min(...d.displays.map((s) => s.x));
    const maxX = Math.max(...d.displays.map((s) => s.x + s.width));
    offsets[d.id] = { x: cursor - minX, y: 0 };
    cursor += maxX - minX;
  }
  const local = devices.find((d) => d.local)?.id ?? devices[0]?.id;
  const rects = displayRects(devices, offsets);
  return normalize(reconnect(rects, unit(rects.find((r) => r.dev === local)), unit), local);
}
