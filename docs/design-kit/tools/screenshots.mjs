// Takes pictures of the sample app: npm run build && npm run screenshots -- [folder] [filter]
// Needs Playwright with Chromium: npx playwright install chromium
import { mkdirSync } from "node:fs";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
const { chromium } = createRequire(import.meta.url)("playwright");
const [out = "screenshots", only = ""] = process.argv.slice(2);
const SKINS = ["modern", "retro-90s", "minimalistic", "retro-futuristic", "futuristic"], WIDE = { width: 1600, height: 1000 };
const shots = [
  ...SKINS.flatMap(skin => ["dark", "light"].flatMap(scheme => ["home", "library"].map(page => ({ name: `${skin}-${scheme}-${page}`, skin, palette: "skin-" + scheme, page, size: WIDE })))),
  ...["sources", "tasks", "saved", "rules", "settings"].map(page => ({ name: `page-${page}`, skin: "modern", palette: "skin-light", page, size: WIDE })),
  ...["dark", "light"].map(scheme => ({ name: `rule-builder-${scheme}`, skin: "modern", palette: "skin-" + scheme, page: "rules", size: WIDE, click: ".rule-card:nth-child(2) .row-actions > button:first-child" })),
  { name: "tasks-selected", skin: "modern", palette: "skin-light", page: "tasks", size: WIDE, click: ".queue-filters > input" },
  { name: "sources-detailed", skin: "modern", palette: "skin-dark", page: "sources", size: WIDE, choose: [".queue-filters select", "detailed"] },
  { name: "library-details", skin: "modern", palette: "skin-dark", page: "library", size: WIDE, keys: ["i"] },
  { name: "page-parts", skin: "modern", palette: "skin-dark", page: "parts", size: { width: 1600, height: 2300 } },
  { name: "library-list", skin: "modern", palette: "skin-light", page: "library", size: WIDE, view: "details" },
  { name: "library-tree", skin: "modern", palette: "skin-light", page: "library", size: WIDE, view: "tree" },
  { name: "library-icons-in-top-bar", skin: "modern", palette: "skin-dark", page: "library", size: WIDE, keys: ["t"] },
  { name: "commands", skin: "modern", palette: "skin-dark", page: "home", size: WIDE, keys: ["Control+k"] },
  ...[[320, 700], [768, 1024], [2250, 1200]].map(([width, height]) =>
    ({ name: `size-${width}-rule-builder`, skin: "modern", palette: "skin-light", page: "rules", size: { width, height }, click: ".rule-card:nth-child(2) .row-actions > button:first-child" })),
  ...[[320, 700], [390, 844], [768, 1024], [1440, 800], [2250, 1200]].flatMap(([width, height]) => ["home", "library", "sources", "tasks"].map(page =>
    ({ name: `size-${width}-${page}`, skin: "modern", palette: "skin-light", page, size: { width, height } }))),
].filter(shot => shot.name.includes(only));
mkdirSync(out, { recursive: true });
const browser = await chromium.launch();
let faults = 0;
async function take({ name, skin, palette, page: at, size, view = "grid", keys = [], click, choose }) {
  const context = await browser.newContext({ viewport: size, deviceScaleFactor: Number(process.env.SCALE ?? 1) });
  await context.addInitScript(([skin, palette, view]) => { localStorage.setItem("app.skin", skin); localStorage.setItem("app.palette", palette); localStorage.setItem("app.view", view); }, [skin, palette, view]);
  const page = await context.newPage();
  page.on("console", message => { if (["error", "warning"].includes(message.type())) { faults++; console.log(name, message.text()); } });
  page.on("pageerror", error => { faults++; console.log(name, error.message); });
  await page.goto(pathToFileURL("dist/index.html").href + "#" + at);
  await page.waitForTimeout(at === "library" ? 500 : 2600);
  if (click) { await page.click(click); await page.waitForTimeout(1200); }
  if (choose) { await page.selectOption(...choose); await page.waitForTimeout(1200); }
  for (const key of keys) await page.keyboard.press(key);
  await page.waitForTimeout(300);
  const wide = await page.evaluate(() => document.documentElement.scrollWidth > innerWidth || document.querySelector("main").scrollWidth > document.querySelector("main").clientWidth);
  if (wide) { faults++; console.log(name, "is wider than the window"); }
  await page.screenshot({ path: `${out}/${name}.jpg`, type: "jpeg", quality: 82 });
  await context.close();
}
const left = [...shots];
await Promise.all([1, 2, 3, 4].map(async () => { for (let shot; (shot = left.shift());) await take(shot); }));
await browser.close();
console.log(`${shots.length} pictures in ${out}, ${faults} faults`);
process.exit(faults ? 1 : 0);
