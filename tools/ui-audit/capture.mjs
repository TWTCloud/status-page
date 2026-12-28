import { spawn } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
import { CHROME_VERSION, withBrowser } from "./browser.mjs";

const REPO = fileURLToPath(new URL("../../", import.meta.url));
const VIEWPORTS = [[1440, 900], [390, 844]];
const THEMES = ["light", "dark"];

function completion(child) {
  let failure;
  child.once("error", (error) => { failure = error; });
  return new Promise((done) => {
    child.once("close", (code, signal) => done({ code, signal, failure }));
  });
}

export async function buildFixture() {
  const build = spawn("cargo", [
    "test", "--locked", "--test", "ui_audit", "--no-run", "--message-format=json",
  ], { cwd: REPO, stdio: ["ignore", "pipe", "inherit"] });
  const exited = completion(build);
  let executable;
  for await (const line of createInterface({ input: build.stdout })) {
    const message = JSON.parse(line);
    if (message.reason === "compiler-artifact" && message.target.name === "ui_audit") executable = message.executable;
    if (message.reason === "compiler-message" && message.message.rendered) process.stderr.write(message.message.rendered);
  }
  const { code, signal, failure } = await exited;
  if (failure) throw failure;
  if (code !== 0 || !executable) throw new Error(`Could not build the capture fixture (${signal ?? code})`);
  return resolve(REPO, executable);
}

async function loadFixture(path, child) {
  const deadline = Date.now() + 30_000;
  do {
    try {
      return JSON.parse(await readFile(path, "utf8"));
    } catch (error) {
      if (error.code !== "ENOENT") throw error;
    }
    if (child.exitCode !== null || child.signalCode !== null || child.pid === undefined) {
      throw new Error("The capture fixture exited before writing its endpoint");
    }
    await delay(50);
  } while (Date.now() < deadline);
  throw new Error("Timed out waiting for the capture fixture");
}

export async function withFixture(binary, useFixture, fixtureTest = "serve_ui_audit") {
  const executable = binary ? resolve(binary) : await buildFixture();
  const root = await mkdtemp(join(tmpdir(), "twt-status-ui-audit-"));
  const endpoint = join(root, "endpoint.json");
  const child = spawn(executable, ["--ignored", "--exact", fixtureTest, "--nocapture"], {
    cwd: root,
    env: { UI_AUDIT_ENDPOINT_FILE: endpoint, TMPDIR: root },
    stdio: ["pipe", "inherit", "inherit"],
  });
  const exited = completion(child);
  child.stdin.on("error", (error) => {
    if (error.code !== "EPIPE" && error.code !== "ERR_STREAM_DESTROYED") process.stderr.write(`${error.message}\n`);
  });
  const interrupt = () => child.stdin.end();
  process.once("SIGINT", interrupt);
  process.once("SIGTERM", interrupt);
  let succeeded = false;
  try {
    const fixture = await loadFixture(endpoint, child);
    const result = await useFixture(fixture);
    if (child.exitCode !== null || child.signalCode !== null) throw new Error("The capture fixture exited during the audit");
    succeeded = true;
    return result;
  } finally {
    process.removeListener("SIGINT", interrupt);
    process.removeListener("SIGTERM", interrupt);
    child.stdin.end();
    if (await Promise.race([exited, delay(2_000, "timeout", { ref: false })]) === "timeout") child.kill("SIGKILL");
    const { code, signal } = await exited;
    await rm(root, { recursive: true, force: true });
    if (succeeded && code !== 0) throw new Error(`The capture fixture did not shut down cleanly (${signal ?? code})`);
  }
}

function validateScreens(fixture) {
  if (!Array.isArray(fixture.screens) || fixture.screens.length === 0) throw new Error("The fixture has no screens");
  const seen = new Set();
  for (const { id, session } of fixture.screens) {
    if (typeof id !== "string" || !/^[a-z0-9]+(?:-[a-z0-9]+)*$/.test(id) || seen.has(id)) {
      throw new Error(`Invalid or duplicate screen id: ${id}`);
    }
    if (session && !Object.hasOwn(fixture.sessions, session)) throw new Error(`Missing fixture session on ${id}`);
    seen.add(id);
  }
}

async function capture(browser, fixture, output, width, viewportHeight, theme) {
  const captures = [];
  for (const { id, path, session, status = 200, ready, open, pending_submit } of fixture.screens) {
    // Full-page capture temporarily resizes Chromium's surface. Start a new
    // target for each screen so that resize ends with the captured document.
    const page = await browser.page({ width, height: viewportHeight, theme });
    try {
      if (session) await page.setCookie(fixture.sessions[session]);
      await page.visit(path, status, ready);
      if (open) await page.evaluate(`document.querySelector(${JSON.stringify(open)}).open = true`);
      if (pending_submit) await submitPending(page, pending_submit);
      const { png, height } = await page.screenshot();
      const file = `screens/${id}-${width}-${theme}.png`;
      await writeFile(join(output, file), png);
      captures.push({ id, file, width, viewportHeight, height, theme, status });
    } catch (error) {
      throw new Error(`Capture failed for ${id} at ${width}px in ${theme} mode`, { cause: error });
    } finally {
      await page.close();
    }
  }
  console.log(`Captured ${captures.length} screens at ${width}px in ${theme} mode`);
  return captures;
}

async function submitPending(page, selector) {
  const button = `document.querySelector(${JSON.stringify(selector)})`;
  const action = await page.evaluate(`${button}.form.action`);
  // Hold the form request at the browser until the screenshot is taken.
  await page.send("Fetch.enable", { patterns: [{ urlPattern: action, requestStage: "Request" }] });
  await page.evaluate(`${button}.click()`);
  await page.waitFor(`(() => {
    const button = ${button};
    return button.disabled && button.getAttribute("aria-busy") === "true" &&
      !button.getAnimations({ subtree: true }).some(animation => animation.playState === "running");
  })()`, "busy submit button without animation under reduced motion");
}

async function main() {
  const { values } = parseArgs({
    options: { chrome: { type: "string" }, fixture: { type: "string" }, output: { type: "string" }, help: { type: "boolean" } },
  });
  if (values.help) {
    console.log(`Usage: node tools/ui-audit/capture.mjs --output <new directory> [--chrome <path>] [--fixture <path>]

Take four full-page screenshots per fixture screen and write a capture manifest.
Use --chrome or UI_AUDIT_CHROME for the pinned Chromium ${CHROME_VERSION} executable.
Pass --fixture to reuse a compiled ui_audit integration test. By default Cargo builds it.
Keep local captures in target/ or outside the worktree.`);
    return;
  }
  if (!values.output) throw new Error("Pass --output with a new output directory");
  const output = resolve(values.output);
  const chrome = values.chrome ?? process.env.UI_AUDIT_CHROME;
  if (!chrome) throw new Error(`Pass --chrome or set UI_AUDIT_CHROME to Chromium ${CHROME_VERSION}`);
  await mkdir(dirname(output), { recursive: true });
  await mkdir(output);
  await mkdir(join(output, "screens"));
  const binary = values.fixture ?? await buildFixture();
  const captures = [];
  let now;
  for (const [width, viewportHeight] of VIEWPORTS) {
    for (const theme of THEMES) {
      // The fixed application clock also freezes public rate-limit buckets.
      // Start every variant with fresh data and an empty bucket.
      const variant = await withFixture(binary, (fixture) => {
        validateScreens(fixture);
        now ??= fixture.now;
        if (now !== fixture.now) throw new Error("The capture fixture changed its fixed time");
        return withBrowser(chrome, fixture, (browser) => capture(browser, fixture, output, width, viewportHeight, theme));
      });
      captures.push(...variant);
    }
  }
  const manifest = { version: 1, browser: CHROME_VERSION, now, captures };
  await writeFile(join(output, "manifest.json"), JSON.stringify(manifest, null, 2) + "\n");
  console.log(`Capture manifest written to ${output}`);
}

if (import.meta.main) {
  main().catch((error) => {
    console.error(error);
    process.exitCode = 1;
  });
}
