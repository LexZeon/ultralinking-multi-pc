// 面板的自动测试：在真浏览器里打开面板，用一个假的核心库（window.__TAURI__）发通知、收命令。
// 重点是「正在操作时，后台来了通知」这类人手很难稳定碰上的情况。
// 用法：node scripts/test/panel.mjs（需要 playwright）
import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { extname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";
const { chromium } = createRequire(import.meta.url)("playwright");

const SRC = join(fileURLToPath(new URL(".", import.meta.url)), "../../src");
const TYPE = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".json": "application/json" };
const server = createServer(async (q, s) => {
  const p = new URL(q.url, "http://x").pathname;
  try {
    const body = await readFile(join(SRC, p === "/" ? "index.html" : p));
    s.writeHead(200, { "content-type": TYPE[extname(p)] ?? (p === "/" ? "text/html" : "application/octet-stream") }).end(body);
  } catch {
    s.writeHead(404).end();
  }
}).listen(0);
await new Promise((r) => server.once("listening", r));
const url = `http://127.0.0.1:${server.address().port}/`;

const locales = Object.fromEntries(
  await Promise.all(["en", "zh-CN", "ja"].map(async (l) => [l, JSON.parse(await readFile(join(SRC, "locales", `${l}.json`), "utf8"))])),
);

// 假的核心库：fake.emit(通知) 发给面板，fake.calls 记下面板发来的命令
function fakeCore(locales) {
  const screen = (id, x) => ({ id, name: `Display ${id}`, width: 1920, height: 1080, x, y: 0, scale: 1, physicalMm: [527, 296] });
  const devices = [
    { id: "me", name: "This PC", os: "windows", online: true, local: true, displays: [screen("1", 0)] },
    { id: "b", name: "Computer B", os: "windows", online: true, local: false, displays: [screen("1", 0)] },
    { id: "c", name: "Computer C", os: "windows", online: true, local: false, displays: [screen("1", 0)] },
  ];
  const at = (id, x) => ({ id: `${id}/1`, x, y: 0, w: 2108, h: 1186 });
  const fake = (window.fake = {
    calls: [],
    listeners: {},
    devices,
    layout: { version: 3, devices: [], displays: [at("me", 0), at("b", 2108), at("c", 4216)], groups: [{ id: "g1", name: "Desk", members: ["b", "c"] }], links: { disabled: [] }, away: [], pinned: {} },
    found: [{ id: "n", name: "Nearby PC", os: "windows" }],
    fire: (name, payload) => (fake.listeners[name] ?? []).forEach((cb) => cb({ payload })),
    emit: (n) => fake.fire("engine", n),
  });
  const answers = {
    get_locales: () => locales,
    list_devices: () => structuredClone(fake.devices),
    load_layout: () => structuredClone(fake.layout),
    save_layout: ({ layout }) => void (fake.layout = structuredClone(layout)),
    found_devices: () => structuredClone(fake.found),
    engine_status: () => ({ collab: true, permission: true }),
    get_collab_mode: () => true,
    shared_prefs: () => ({ lang: "en" }),
    needs_onboarding: () => false,
    screen_permission: () => true,
    get_border_pref: () => false,
    get_game_edge: () => false,
    update_status: () => null,
    firewall_status: () => "ok",
  };
  window.__TAURI__ = {
    core: {
      invoke: async (cmd, args = {}) => {
        fake.calls.push({ cmd, ...args });
        await new Promise((r) => setTimeout(r, 2));
        return answers[cmd]?.(args) ?? null;
      },
      Channel: class {},
    },
    event: { listen: async (name, cb) => void (fake.listeners[name] ??= []).push(cb) },
  };
}

const browser = await chromium.launch();
let failed = 0;
const only = process.argv[2];
async function test(name, run) {
  if (only && !name.includes(only)) return;
  const page = await browser.newPage({ viewport: { width: 1200, height: 760 } });
  const errors = [];
  page.on("pageerror", (e) => errors.push(String(e)));
  await page.addInitScript(fakeCore, locales);
  await page.goto(url);
  await page.waitForSelector(".monitor");
  await page.waitForTimeout(150);
  try {
    await run(page);
    if (errors.length) throw new Error(errors.join("; "));
    console.log(`ok    ${name}`);
  } catch (e) {
    failed++;
    console.log(`FAIL  ${name}\n      ${e.message}`);
  }
  await page.close();
}
const check = (ok, why) => {
  if (!ok) throw new Error(why);
};
const emit = (page, n) => page.evaluate((n) => window.fake.emit(n), n);
const calls = (page, cmd) => page.evaluate((cmd) => window.fake.calls.filter((c) => c.cmd === cmd), cmd);
const clear = (page) => page.evaluate(() => void (window.fake.calls.length = 0));
const box = (page, id) => page.locator(`.monitor[data-id="${id}"]`).boundingBox();
const settle = (page, ms = 120) => page.waitForTimeout(ms);

async function ungrouped(page) {
  await page.evaluate(() => ((window.fake.layout.groups = []), window.fake.emit({ type: "layout" })));
  await settle(page);
}
async function grab(page, id) {
  const b = await box(page, id);
  const p = { x: b.x + b.width / 2, y: b.y + b.height / 2 };
  await page.mouse.move(p.x, p.y);
  await page.mouse.down();
  return { ...p, b };
}

await test("a screen being dragged keeps following when another computer's screens change", async (page) => {
  await ungrouped(page);
  const g = await grab(page, "c/1");
  await page.mouse.move(g.x + 20, g.y + 90, { steps: 3 });
  await page.evaluate(() => ((window.fake.devices[1].displays[0].width = 1600), window.fake.emit({ type: "devices" })));
  await settle(page);
  await page.mouse.move(g.x + 30, g.y + 170, { steps: 3 });
  await settle(page, 50);
  const b = await box(page, "c/1");
  check(Math.abs(b.y - g.b.y - 170) < 14, `moved ${Math.round(b.y - g.b.y)} px of 170`);
  await page.mouse.up();
  await settle(page, 400);
  const saved = await page.evaluate(() => window.fake.layout.displays.find((d) => d.id === "c/1"));
  check(saved.y > 600, `saved y = ${saved.y}`);
  check((await box(page, "c/1")) && (await calls(page, "list_devices")).length > 1, "the change was not picked up after the drop");
});

await test("nothing is saved until the screen is dropped", async (page) => {
  await ungrouped(page);
  await clear(page);
  const g = await grab(page, "c/1");
  await page.mouse.move(g.x + 20, g.y + 90, { steps: 3 });
  await emit(page, { type: "devices" });
  await settle(page, 500);
  const n = (await calls(page, "save_layout")).length;
  await page.mouse.up();
  check(n === 0, `${n} save(s) while still dragging`);
  await settle(page, 400);
  check((await calls(page, "save_layout")).length === 1, "not saved after the drop");
});

await test("naming a group is not cut short by a notification", async (page) => {
  await page.locator(".gname").dblclick();
  await page.keyboard.type("My de");
  await emit(page, { type: "devices" });
  await settle(page);
  await page.keyboard.type("sk 2");
  await page.keyboard.press("Enter");
  const name = await page.locator(".gname").textContent();
  check(name === "My desk 2", `name = ${name}`);
});

await test("Escape cancels naming a group", async (page) => {
  await page.locator(".gname").dblclick();
  await page.keyboard.type("Oops");
  await page.keyboard.press("Escape");
  const name = await page.locator(".gname").textContent();
  check(name === "Desk", `name = ${name}`);
});

await test("Connect can be pressed again after pairing fails", async (page) => {
  const b = page.locator("#nearby .ctl");
  await b.click();
  await emit(page, { type: "pairDone", ok: false, peer: "Nearby PC", reason: "unreachable" });
  await settle(page);
  check(await b.isEnabled(), "still greyed out");
});

await test("clicking outside the code box cancels the pairing", async (page) => {
  await emit(page, { type: "pairWaiting", peer: "Nearby PC" });
  await settle(page);
  await page.mouse.click(5, 755);
  await settle(page);
  check(await page.locator("#add-sheet").isHidden(), "still open");
  check((await calls(page, "pair_cancel")).length === 1, "the other computer was not told");
});

await test("the automatic update switch follows the other computers", async (page) => {
  await page.evaluate(() => window.fake.fire("prefs-changed", { rev: 5, autoUpdate: false }));
  await settle(page);
  check(!(await page.locator("#pref-auto-update").isChecked()), "still on");
});

async function openViewer(page, mode) {
  await page.evaluate((m) => localStorage.setItem("ul.viewMode", m), mode);
  await page.locator("#tab-overview").click();
  await settle(page, 400);
  const b = await box(page, "b/1");
  await page.mouse.click(b.x + b.width / 2, b.y + b.height / 2);
  await settle(page, 300);
  const v = await page.locator("#vcanvas").boundingBox();
  return { x: v.x + v.width / 2, y: v.y + v.height / 2 };
}

await test("the large picture comes back when shared control is turned on again", async (page) => {
  await openViewer(page, "look");
  await emit(page, { type: "watchError", dev: "b", display: "1", reason: "collabOff" });
  await clear(page);
  await settle(page, 13000);
  const w = (await calls(page, "watch_screen")).filter((c) => c.dev === "b");
  check(w.length > 0, "never asked for the picture again");
});

await test("letting go of the mouse after the emergency stop does not take over again", async (page) => {
  const p = await openViewer(page, "operate");
  await page.mouse.move(p.x, p.y);
  await page.mouse.down();
  await settle(page);
  await emit(page, { type: "viewEnded", dev: "b", reason: "released" });
  await clear(page);
  await page.mouse.up();
  await settle(page);
  const sent = (await calls(page, "view_input")).map((c) => c.input.type).filter((t) => t !== "arm");
  check(!sent.length, `sent ${sent}`);
});

await test("moving the mouse just before leaving does not take over again", async (page) => {
  const p = await openViewer(page, "operate");
  await page.mouse.move(p.x, p.y);
  await settle(page);
  await clear(page);
  await page.evaluate(({ x, y }) => {
    document.getElementById("vcanvas").dispatchEvent(new PointerEvent("pointermove", { clientX: x + 5, clientY: y, bubbles: true }));
    window.dispatchEvent(new Event("blur"));
  }, p);
  await settle(page);
  const sent = (await calls(page, "view_input")).map((c) => c.input.type);
  check(sent.at(-1) === "end", `last sent: ${sent}`);
});

await test("a stuck mouse button can be released with the keyboard alone", async (page) => {
  await emit(page, { type: "buttonStuck", buttons: [1] });
  await settle(page);
  const text = await page.locator("#toast").textContent();
  check(/right/.test(text), `toast: ${text}`);
  check(await page.evaluate(() => document.activeElement?.closest("#toast") != null), "the Release button should have the keyboard focus");
  await clear(page);
  await page.keyboard.press("Enter");
  await settle(page);
  check((await calls(page, "release_stuck_buttons")).length === 1, "Enter should release");
  await emit(page, { type: "buttonStuck", buttons: [1] });
  await settle(page);
  await emit(page, { type: "buttonStuck", buttons: [] });
  await settle(page);
  check(await page.locator("#toast").isHidden(), "the prompt goes away once the button is up");
});

await test("right-click masks a screen, and the menu then offers to end it", async (page) => {
  const b = await box(page, "b/1");
  const open = () => page.mouse.click(b.x + b.width / 2, b.y + b.height / 2, { button: "right" });
  await clear(page);
  await open();
  check(await page.locator("#mon-menu").isVisible(), "the menu should open");
  await page.click("#mask-one");
  await settle(page);
  const sent = await calls(page, "mask_display");
  check(sent.length === 1 && sent[0].dev === "b" && sent[0].display === "1" && sent[0].on === true, JSON.stringify(sent));
  check((await calls(page, "save_layout")).length === 0, "right-click must not move anything");
  await page.evaluate(() => ((window.fake.devices[1].masked = ["1"]), window.fake.emit({ type: "devices" })));
  await settle(page);
  check(await page.locator('.monitor.masked[data-id="b/1"]').isVisible(), "the screen shows as masked");
  await clear(page);
  await open();
  check(/off/i.test(await page.locator("#mask-one").innerText()), "the menu should offer to turn it off");
  await page.keyboard.press("Escape");
  check(await page.locator("#mon-menu").isHidden(), "Esc closes the menu");
  await open();
  await page.click("#mask-all");
  await settle(page);
  check((await calls(page, "mask_display")).map((c) => c.dev).join() === "c,me", "every other screen, this computer last");
  await emit(page, { type: "maskNote", name: "Computer B", why: "oldVersion" });
  await settle(page);
  check(/Computer B/.test(await page.locator("#toast").innerText()), "says why it stayed off");
});

await test("keys held with Command are let go (a Mac browser reports no key-up for them)", async (page) => {
  await openViewer(page, "operate");
  await clear(page);
  await page.evaluate(() => {
    const c = document.getElementById("vcanvas");
    const k = (type, code) => c.dispatchEvent(new KeyboardEvent(type, { code, metaKey: true, bubbles: true, cancelable: true }));
    k("keydown", "MetaLeft"), k("keydown", "KeyC"), k("keyup", "MetaLeft");
  });
  await settle(page);
  const keys = (await calls(page, "view_input")).filter((c) => c.input.type === "key").map((c) => `${c.input.hid}${c.input.down ? "+" : "-"}`);
  check(keys.includes("6-"), `sent ${keys}`);
});

await browser.close();
server.close();
console.log(failed ? `${failed} failed` : "all passed");
process.exit(failed ? 1 : 0);
