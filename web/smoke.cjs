// Browser smoke test of the editor against a running sw-server.
// Start sw-server on a scratch folder that holds issue2pr.toml and an empty folder sub/, and pass that
// folder as SMOKE_DIR. Pass an empty scratch folder as --library and as SMOKE_LIB, and set SW_PIPELINE_EDITOR=true
// so that "Edit in VS Code" starts a harmless command. The test writes sub/copy.toml and functions/.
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

  const nodes = () => page.locator(".react-flow__node").count();
  const edges = () => page.locator(".react-flow__edge").count();
  const settle = () => page.waitForTimeout(300);

  const node = (id) => page.locator(`.react-flow__node[data-id="${id}"]`);
  await node("research").click();
  await page.click("#lib-save");
  check((await page.inputValue("#lib-name")) === "research", "saving one block suggests its id as the name");
  await page.click("#lib-confirm");
  await page.waitForSelector('text=Saved "research" to the library');

  await node("plan").click();
  await node("implement").click({ modifiers: ["Control"] });
  await page.click("#lib-save");
  await page.waitForSelector("text=2 blocks and the 1 line(s) between them");
  await page.fill("#lib-name", "plan-implement");
  await page.click("#lib-confirm");
  await page.waitForSelector('text=Saved "plan-implement" to the library');
  check(true, "a block and a group of blocks are saved to the library");

  await page.click("#file-new");
  await page.click("#discard-confirm");
  await page.fill("#save-name", "scratch");
  await page.click("#save-confirm");
  await page.waitForSelector("text=scratch.toml: Created scratch.toml");
  await settle();
  await page.click("#lib-open");
  await page.click(".lib-item .file:has-text('plan-implement')");
  await settle();
  check((await nodes()) === 2 && (await edges()) === 1, "a saved group is inserted into another pipeline with its line");
  for (let i = 0; i < 2; i++) {
    await page.click("#lib-open");
    await page.click(".lib-item .file:has-text('research')");
    await settle();
  }
  check((await node("research").count()) === 1 && (await node("research-2").count()) === 1, "inserting twice gives the copy a fresh id");
  await node("research-2").click();
  check((await page.inputValue("#block-role")).startsWith("Research this repository"), "the inserted copy keeps its role");

  await page.click("#lib-open");
  await page.click(".lib-item:has-text('plan-implement') .lib-remove");
  await page.waitForFunction(() => document.querySelectorAll(".lib-item").length === 1);
  check(true, "an entry can be removed from the library");
  await page.click("text=Close");

  await page.click("#file-open");
  await page.click("#discard-confirm");
  await page.click(".files .file:has-text('issue2pr.toml')");
  await page.waitForSelector("text=issue2pr.toml: Opened issue2pr.toml");
  await settle();

  const fs = require("fs");
  const fnFile = `${process.env.SMOKE_DIR}/functions/function-1.rs`;
  await page.click("text=+ function");
  await page.waitForSelector("text=Created functions/function-1.rs");
  check(fs.readFileSync(fnFile, "utf8").includes("pub fn run(input: &str)"), "a new function block gets a code file from the template");
  fs.writeFileSync(
    fnFile,
    "pub struct Out { pub title: String, pub body: String }\n" +
      "pub fn run(issue: &str, research: &str) -> Result<Out, String> { Err(format!(\"{issue}{research}\")) }\n",
  );
  await page.click("#fn-sync");
  await page.waitForSelector("text=Ports of function-1 updated");
  const ports = await page.locator("table.ports tr td:first-child").allInnerTexts();
  check(ports.join(",") === "issue,research,title,body,fail", "ports follow the function signature");
  await page.click("#fn-edit");
  await page.waitForSelector("text=in VS Code");
  check(true, "Edit in VS Code starts the editor on the code file");

  const lib = process.env.SMOKE_LIB;
  await page.click("#lib-save");
  await page.fill("#lib-name", "fnlib");
  await page.click("#lib-confirm");
  await page.waitForSelector('text=Saved "fnlib" to the library');
  check(
    fs.readFileSync(`${lib}/fnlib/functions/function-1.rs`, "utf8").includes("pub struct Out"),
    "a saved function block carries its code in the library entry",
  );
  fs.unlinkSync(fnFile);
  await page.click("text=Delete block");
  await page.waitForSelector("text=Pipeline is valid");

  const pyFile = `${process.env.SMOKE_DIR}/functions/function-1.py`;
  await page.click("text=+ python");
  await page.waitForSelector("text=Created functions/function-1.py");
  check(fs.readFileSync(pyFile, "utf8").includes("def run(input: str) -> str:"), "a new Python function block gets a Python template");
  fs.writeFileSync(
    pyFile,
    "from dataclasses import dataclass\n\n@dataclass\nclass Out:\n    title: str\n    body: str\n\n" +
      "def run(issue: str, research: str) -> Out:\n    raise Exception(issue + research)\n",
  );
  await page.click("#fn-sync");
  await page.waitForSelector("text=Ports of function-1 updated");
  const pyPorts = await page.locator("table.ports tr td:first-child").allInnerTexts();
  check(pyPorts.join(",") === "issue,research,title,body,fail", "ports follow the Python signature");
  fs.unlinkSync(pyFile);
  await page.click("text=Delete block");
  await page.waitForSelector("text=Pipeline is valid");

  const otherDir = `${process.env.SMOKE_DIR}/other`;
  fs.mkdirSync(otherDir, { recursive: true });
  fs.writeFileSync(`${otherDir}/flow.toml`, "");
  await page.click("#file-open");
  await page.click("#discard-confirm");
  await page.fill("#fs-path", otherDir);
  await page.press("#fs-path", "Enter");
  await page.click(".files .file:has-text('flow.toml')");
  await page.waitForSelector("text=flow.toml: Opened flow.toml");
  for (let i = 0; i < 2; i++) {
    await page.click("#lib-open");
    await page.click(".lib-item .file:has-text('fnlib')");
    await page.waitForSelector('text=Inserted "fnlib" from the library');
    await settle();
  }
  check(
    fs.readFileSync(`${otherDir}/functions/function-1.rs`, "utf8").includes("pub struct Out") &&
      fs.readFileSync(`${otherDir}/functions/function-1-2.rs`, "utf8").includes("pub struct Out"),
    "each inserted copy gets its own code file in the other pipeline's folder, after the original was deleted",
  );
  check((await page.inputValue("#block-source")) === "functions/function-1-2.rs", "the copy points at its own file");
  const copyPorts = await page.locator("table.ports tr td:first-child").allInnerTexts();
  check(copyPorts.join(",") === "issue,research,title,body,fail", "the copy keeps the ports of its code");
  await page.waitForFunction(() => !document.body.innerText.includes("ports do not match the code"));
  check(true, "the copies validate against their own code");

  await page.click("#file-open");
  await page.click("#discard-confirm");
  await page.fill("#fs-path", process.env.SMOKE_DIR);
  await page.press("#fs-path", "Enter");
  await page.click(".files .file:has-text('issue2pr.toml')");
  await page.waitForSelector("text=issue2pr.toml: Opened issue2pr.toml");
  await page.waitForSelector("text=Pipeline is valid");

  await page.click("text=+ subsystem");
  await page.waitForSelector("text=Created subsystems/subsystem-1.toml");
  check(fs.existsSync(`${process.env.SMOKE_DIR}/subsystems/subsystem-1.toml`), "a new subsystem block gets an inner pipeline file");
  await settle();
  check(!(await page.locator("text=ports do not match").count()), "its ports match the inner pipeline");
  await node("subsystem-1").dblclick();
  await page.waitForSelector("text=subsystem-1.toml: Opened subsystem-1.toml");
  await settle();
  check((await page.locator(".trail").innerText()).includes("issue2pr.toml"), "double-click opens the subsystem, with a trail back up");
  check((await nodes()) === 3, "the inner pipeline is shown");
  await node("output").click();
  await page.fill("#block-id", "result");
  await page.click("text=Rename");
  await page.click(".trail .crumb");
  await page.waitForSelector("text=issue2pr.toml: Opened issue2pr.toml");
  check(
    fs.readFileSync(`${process.env.SMOKE_DIR}/subsystems/subsystem-1.toml`, "utf8").includes('id = "result"'),
    "going back up saves the inner pipeline",
  );
  await page.waitForSelector("text=ports do not match subsystems/subsystem-1.toml");
  check(true, "the outer pipeline flags ports that no longer match the inner pipeline");
  await node("subsystem-1").click();
  await page.click("#fn-sync");
  await page.waitForSelector("text=Ports of subsystem-1 updated");
  const subPorts = await page.locator("table.ports tr td:first-child").allInnerTexts();
  check(subPorts.join(",") === "input,result,fail", "Update ports from pipeline follows the inner start and pass blocks");
  await page.click("text=Delete block");
  await page.waitForSelector("text=Pipeline is valid");
  await page.click("#file-save");
  await page.waitForSelector("text=Saved issue2pr.toml, pipeline is valid");

  await page.click(".react-flow__pane", { position: { x: 30, y: 30 } });
  const mid = await page.locator(".react-flow__edge .react-flow__edge-path").first().evaluate((path) => {
    const p = path.getPointAtLength(path.getTotalLength() / 2).matrixTransform(path.getScreenCTM());
    return { x: p.x, y: p.y };
  });
  await page.mouse.click(mid.x, mid.y);
  await page.keyboard.press("Delete");
  await settle();
  check((await edges()) === 16, "the Delete key removes the selected line");

  await page.locator(".react-flow__node", { hasText: "verify-pr" }).first().click();
  await page.click("#edit-delete");
  await settle();
  check((await nodes()) === 10, "the Delete button removes the selected block");

  await page.click("#file-save-as");
  await page.waitForSelector(".files .file");
  await page.click(".files .dir:has-text('sub/')");
  await page.waitForSelector(".files .empty");
  await page.fill("#save-name", "copy");
  await page.click("#save-confirm");
  await page.waitForSelector("text=copy.toml: Saved copy.toml");
  check(true, "Save as writes a copy into another folder");

  await page.reload();
  await page.waitForSelector("text=copy.toml: Opened copy.toml");
  check((await nodes()) === 10, "a reload returns to the file that was open");

  await page.click("#file-open");
  await page.waitForSelector(".files .file:has-text('copy.toml')");
  await page.click("#fs-up");
  await page.click(".files .file:has-text('issue2pr.toml')");
  await page.waitForSelector("text=issue2pr.toml: Opened issue2pr.toml");
  await settle();
  check((await nodes()) === 11 && (await edges()) === 17, "Open browses up a folder and loads the untouched original");

  await page.click("text=+ agent");
  await page.click("#file-new");
  await page.waitForSelector("#discard-confirm");
  check(true, "New asks before discarding unsaved changes");
  await page.click("#discard-confirm");
  await page.waitForSelector("text=New pipeline");
  check(true, "New asks where to save the new pipeline");
  await page.fill("#save-name", "fresh");
  await page.click("#save-confirm");
  await page.waitForSelector("text=fresh.toml: Created fresh.toml");
  await settle();
  check((await nodes()) === 0, "New gives an empty pipeline");
  check(
    require("fs").existsSync(`${process.env.SMOKE_DIR}/fresh.toml`),
    "the new pipeline is saved to disk straight away",
  );
  check(await page.locator("#run-button").isDisabled(), "an empty pipeline cannot be run");

  await page.click("#file-open");
  await page.fill("#fs-path", process.env.SMOKE_DIR || ".");
  await page.press("#fs-path", "Enter");
  await page.click(".files .file:has-text('issue2pr.toml')");
  await page.waitForSelector("text=issue2pr.toml: Opened issue2pr.toml");
  await page.waitForSelector("text=Pipeline is valid");

  const other = await page.request.get(`${url}/api/pipeline?file=/etc/hostname`);
  check(other.status() === 400, "the server only reads and writes .toml files");

  await page.click(".react-flow__pane", { position: { x: 30, y: 30 } });
  const runInputs = await page.locator("[id^=run-in-]").evaluateAll((els) => els.map((e) => e.id));
  check(runInputs.join(",") === "run-in-issue", "the run form asks for each input of the pipeline (its start blocks)");
  await page.fill("#run-in-issue", "7");
  await page.fill("#run-repo", process.env.SMOKE_REPO || ".");
  await page.click("#run-button");
  await page.waitForSelector("text=— run passed —", { timeout: 20000 });
  const runLog = await page.locator(".log").innerText();
  check(runLog.includes("https://github.com/x/y/pull/1"), "a run streams its log and passes");
  check(runLog.includes('issue="7"'), "the run is called with the named input");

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
