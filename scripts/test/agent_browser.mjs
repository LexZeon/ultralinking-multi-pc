// 浏览器自动化：有界面的浏览器窗口被遮罩盖住时，网页不能以为自己看不见而停画或降速。遮着和没遮各跑一遍。
// 用法：node agent_browser.mjs（当前目录要能找到 playwright；Windows 用系统的 Edge，Mac 用 Chrome）
import { createRequire } from "node:module";
const { chromium } = createRequire(process.cwd() + "/")("playwright");
let bad = 0;
const check = (ok, what) => (console.log(`${ok ? "ok  " : "FAIL"} ${what}`), ok || bad++);
const b = await chromium.launch({
  headless: false,
  channel: process.platform === "win32" ? "msedge" : "chrome",
  // Playwright 默认关掉「被挡住就降速」；真的浏览器是开着的，这里照真的来
  ignoreDefaultArgs: ["--disable-backgrounding-occluded-windows", "--disable-renderer-backgrounding", "--disable-background-timer-throttling"],
});
const page = await b.newPage();
await page.setContent(`<body style="margin:0;background:#0c0"><button id=go onclick="window.n=(window.n||0)+1">go</button><input id=t>`);
await page.bringToFront();
// 浏览器过几秒才判断自己有没有被挡住
await page.waitForTimeout(6000);
const r = await page.evaluate(() => new Promise((ok) => {
  let n = 0;
  const t0 = performance.now();
  const f = () => (n++, performance.now() - t0 < 3000 ? requestAnimationFrame(f) : ok({ fps: Math.round(n / 3), seen: document.visibilityState }));
  setTimeout(() => ok({ fps: Math.round(n / 3), seen: document.visibilityState }), 5000);
  f();
}));
check(r.seen === "visible", `网页知道自己看得见（${r.seen}）`);
check(r.fps >= 20, `网页照常画：每秒 ${r.fps} 帧`);
await page.click("#go");
await page.click("#t");
await page.keyboard.type("hello");
check((await page.evaluate(() => window.n)) === 1 && (await page.inputValue("#t")) === "hello", "点击、打字");
check((await page.screenshot()).length > 500, "网页截图");
await b.close();
process.exit(bad);
