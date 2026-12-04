// 界面文字从 src/locales/<语言代码>.json 读取，一种语言一个文件。
// 加语言：复制 en.json，改名成新代码（如 ko.json、fr.json、zh-TW.json），翻译里面的文字，
// "_name" 写这种语言自己的名字。不用改任何代码；缺的词自动用英文。
// 桌面版编译时会把 locales 里所有文件打进程序（托盘菜单也用同一批文件）；
// 浏览器预览读 locales/index.json，它由 `npm run locales` 或桌面版编译自动生成。

const tauri = window.__TAURI__;
const FALLBACK = "en";
const KEY = "ul.lang";

let dicts = {}; // { "en": {...}, "ja": {...} }
export let lang = FALLBACK;

// 返回 { 代码: 语言名 }，用于语言菜单
export function languages() {
  return Object.fromEntries(
    Object.entries(dicts)
      .map(([k, d]) => [k, d._name ?? k])
      .sort((a, b) => (a[0] === FALLBACK ? -1 : b[0] === FALLBACK ? 1 : a[1].localeCompare(b[1]))),
  );
}

export async function load() {
  if (tauri) {
    dicts = await tauri.core.invoke("get_locales");
  } else {
    let codes = ["en", "zh-CN", "ja"];
    try {
      codes = await (await fetch("locales/index.json")).json();
    } catch {}
    const entries = await Promise.all(
      codes.map(async (c) => {
        try {
          return [c, await (await fetch(`locales/${c}.json`)).json()];
        } catch {
          return null;
        }
      }),
    );
    dicts = Object.fromEntries(entries.filter(Boolean));
  }
  let saved = null;
  try {
    saved = localStorage.getItem(KEY);
  } catch {}
  lang = pickLang(saved);
}

// 先精确匹配（zh-TW），再按主语言匹配（zh → 第一个 zh-*），最后英文
export function pickLang(pref) {
  const want = [pref, ...(navigator.languages ?? [navigator.language])].filter(Boolean);
  const codes = Object.keys(dicts);
  for (const w of want) {
    const exact = codes.find((c) => c.toLowerCase() === w.toLowerCase());
    if (exact) return exact;
    const base = w.toLowerCase().split(/[-_]/)[0];
    const same = codes.find((c) => c.toLowerCase().split("-")[0] === base);
    if (same) return same;
  }
  return FALLBACK;
}

export function setLang(l) {
  lang = dicts[l] ? l : FALLBACK;
  try {
    localStorage.setItem(KEY, lang);
  } catch {}
  apply();
}

// 所有文字都能用 {mod}：Mac 上是 ⌘，Windows/Linux 上是 Ctrl
const MOD = /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent) ? "⌘" : "Ctrl";

export function t(key, vars = {}) {
  vars = { mod: MOD, ...vars };
  const s = dicts[lang]?.[key] ?? dicts[FALLBACK]?.[key] ?? key;
  return s.replace(/\{(\w+)\}/g, (_, k) => vars[k] ?? "");
}

// 静态文字：data-i18n=文本，data-i18n-title=提示，data-i18n-aria=无障碍标签
export function apply(root = document) {
  document.documentElement.lang = lang;
  document.title = t("title");
  root.querySelectorAll("[data-i18n]").forEach((el) => (el.textContent = t(el.dataset.i18n)));
  root.querySelectorAll("[data-i18n-title]").forEach((el) => (el.title = t(el.dataset.i18nTitle)));
  root.querySelectorAll("[data-i18n-aria]").forEach((el) => el.setAttribute("aria-label", t(el.dataset.i18nAria)));
}
