// 生成 src/locales/index.json（浏览器预览用来知道有哪些语言）。桌面版编译时 build.rs 也会做同样的事。
import { readdirSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
const dir = fileURLToPath(new URL("../src/locales/", import.meta.url));
const codes = readdirSync(dir).filter((f) => f.endsWith(".json") && f !== "index.json").map((f) => f.slice(0, -5)).sort();
writeFileSync(dir + "index.json", JSON.stringify(codes) + "\n");
console.log("locales:", codes.join(", "));
