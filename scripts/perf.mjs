// 面板性能测量：首屏、平移/缩放的帧耗时、拖动后重排耗时、内存。
// 用法：node scripts/perf.mjs http://127.0.0.1:8765/index.html
// 需要 puppeteer-core 和本机 Chrome（CHROME=路径 可指定）。结果是 JSON，方便前后对比。
import puppeteer from "puppeteer-core";

const url = process.argv[2] ?? "http://127.0.0.1:8765/index.html";
const browser = await puppeteer.launch({
  executablePath: process.env.CHROME ?? "/usr/bin/google-chrome",
  args: ["--no-sandbox", "--disable-gpu"],
  headless: "new",
});
const page = await browser.newPage();
await page.setViewport({ width: 1280, height: 800 });
const t0 = Date.now();
await page.goto(url, { waitUntil: "networkidle0" });
await page.waitForSelector(".monitor");
const loadMs = Date.now() - t0;

// 在页面里跑：连续 240 帧，每帧发一个滚轮事件（交替平移和缩放），记录每帧间隔和每次处理耗时
const result = await page.evaluate(async () => {
  const stage = document.getElementById("stage");
  const box = stage.getBoundingClientRect();
  const frames = [];
  const handler = [];
  let last = performance.now();
  for (let i = 0; i < 240; i++) {
    await new Promise((r) => requestAnimationFrame(r));
    const now = performance.now();
    frames.push(now - last);
    last = now;
    const pan = i % 60 < 30;
    const ev = new WheelEvent("wheel", {
      bubbles: true, cancelable: true, clientX: box.left + box.width / 2, clientY: box.top + box.height / 2,
      deltaX: pan ? 3.5 : 0, deltaY: pan ? 2.5 : (i % 2 ? 40 : -40), deltaMode: 0, ctrlKey: !pan,
    });
    const h0 = performance.now();
    stage.dispatchEvent(ev);
    handler.push(performance.now() - h0);
  }
  // 拖一台电脑一段距离再松手
  const m = document.querySelectorAll(".monitor")[2].getBoundingClientRect();
  const opts = (x, y) => ({ bubbles: true, pointerId: 1, clientX: x, clientY: y, isPrimary: true });
  const el = document.querySelectorAll(".monitor")[2];
  el.dispatchEvent(new PointerEvent("pointerdown", opts(m.x + 10, m.y + 10)));
  const dragMoves = [];
  for (let i = 0; i < 60; i++) {
    const h0 = performance.now();
    el.dispatchEvent(new PointerEvent("pointermove", opts(m.x + 10 + i * 3, m.y + 10 + i * 4)));
    dragMoves.push(performance.now() - h0);
    await new Promise((r) => requestAnimationFrame(r));
  }
  const d0 = performance.now();
  el.dispatchEvent(new PointerEvent("pointerup", opts(m.x + 190, m.y + 250)));
  const dropMs = performance.now() - d0;
  const q = (a, p) => [...a].sort((x, y) => x - y)[Math.floor(a.length * p)];
  const r2 = (x) => Math.round(x * 100) / 100;
  return {
    frameP50: r2(q(frames, 0.5)), frameP95: r2(q(frames, 0.95)), frameMax: r2(Math.max(...frames)),
    wheelHandlerP95: r2(q(handler, 0.95)), dragMoveP95: r2(q(dragMoves, 0.95)), dropMs: r2(dropMs),
    domNodes: document.getElementsByTagName("*").length,
  };
});
const metrics = await page.metrics();
console.log(JSON.stringify({ loadMs, ...result, jsHeapMB: Math.round(metrics.JSHeapUsedSize / 1e5) / 10, layoutCount: metrics.LayoutCount, recalcStyleCount: metrics.RecalcStyleCount }, null, 2));
await browser.close();
