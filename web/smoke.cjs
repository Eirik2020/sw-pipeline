// Browser smoke test of the editor against a running sw-server.
// Usage: SMOKE_URL=http://127.0.0.1:8787 SMOKE_SHOT=editor.png node smoke.cjs
const { chromium } = require("playwright");

const url = process.env.SMOKE_URL || "http://127.0.0.1:8787";
const shot = process.env.SMOKE_SHOT;

function check(ok, what) {
  if (!ok) throw new Error(`FAILED: ${what}`);
  console.log(`ok - ${what}`);
}

(async () => {
  const browser = await chromium.launch();
  const page = await browser.newPage({ viewport: { width: 1600, height: 900 }, deviceScaleFactor: shot ? 2 : 1 });
  const errors = [];
  page.on("pageerror", (e) => errors.push(String(e)));
  page.on("console", (m) => m.type() === "error" && errors.push(m.text()));

  await page.goto(url);
  await page.waitForSelector(".react-flow__node");
  check((await page.locator(".react-flow__node").count()) === 11, "all 11 blocks render");
  check((await page.locator(".react-flow__edge").count()) === 17, "all 17 lines render");
  await page.waitForSelector("text=Pipeline is valid");
  check(true, "the shipped pipeline validates as valid");

  await page.locator(".react-flow__node", { hasText: "research" }).first().click();
  await page.waitForSelector("#block-role");
  check((await page.inputValue("#block-role")).startsWith("Research this repository"), "inspector shows the role");

  await page.fill("#block-role", "x".repeat(700));
  await page.waitForSelector(".inspector .over");
  check(true, "a role over budget is flagged");
  await page.fill("#block-role", "Research this repository for the issue in your input context.");

  await page.click("text=+ agent");
  await page.waitForSelector("text=problem(s)");
  check(true, "an unwired new block makes the pipeline invalid");
  await page.click("text=Delete block");
  await page.waitForSelector("text=Pipeline is valid");
  check(true, "deleting it makes the pipeline valid again");

  await page.click(".react-flow__pane", { position: { x: 30, y: 30 } });
  await page.fill("#run-issue", "7");
  await page.fill("#run-repo", process.env.SMOKE_REPO || ".");
  await page.click("text=Run pipeline");
  await page.waitForSelector("text=— run passed —", { timeout: 20000 });
  check((await page.locator(".log").innerText()).includes("https://github.com/x/y/pull/1"), "a run streams its log and passes");

  if (shot) {
    await page.screenshot({ path: shot });
    console.log(`screenshot ${shot}`);
  }
  check(errors.length === 0, `no console errors${errors.length ? ": " + errors.join(" | ") : ""}`);
  await browser.close();
})().catch((e) => {
  console.error(e.message);
  process.exit(1);
});
