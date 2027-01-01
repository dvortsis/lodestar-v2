// The cold walk's browser (walk.sh): opens Lodestar's page, hands it to the fresh session's script,
// and keeps the login for the next run. It opens no other address.
//
//   walk-browser step.js      with step.js:  module.exports = async (page) => { ... }
const fs = require("node:fs");
const path = require("node:path");
const { chromium } = require("/app/node_modules/playwright-core");

const HOME = process.env.WALK_DIR;
const STATE = path.join(HOME, ".browser.json");
const LODESTAR = /^https?:\/\/(127\.0\.0\.1|localhost):8090(\/|$)/;

(async () => {
  const step = require(process.argv[2]);
  const browser = await chromium.launch({ channel: "chromium", args: ["--no-sandbox"] });
  const context = await browser.newContext({
    baseURL: "http://127.0.0.1:8090",
    storageState: fs.existsSync(STATE) ? STATE : undefined,
    permissions: ["clipboard-read", "clipboard-write"],
    viewport: { width: 1366, height: 900 },
  });
  await context.route(
    (url) => !LODESTAR.test(url.href),
    (route) => route.abort(),
  );
  const page = await context.newPage();
  page.setDefaultTimeout(15000);
  let failed = null;
  try {
    await page.goto("/");
    await step(page);
  } catch (error) {
    failed = error;
  }
  await page.screenshot({ path: path.join(HOME, "last.png") }).catch(() => {});
  await context.storageState({ path: STATE });
  await browser.close();
  if (failed) {
    console.error(String(failed));
    process.exit(1);
  }
})();
