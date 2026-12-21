import { spawn } from "node:child_process";
import { createHash, X509Certificate } from "node:crypto";
import { once } from "node:events";
import { readFileSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

export const CHROME_VERSION = readFileSync(new URL("./chrome-version", import.meta.url), "utf8").trim();

// Chromium's debugging pipe carries NUL-delimited JSON on descriptors 3 and 4.
// It needs no debugging port, WebDriver process or JavaScript package.
class Protocol {
  #input;
  #pending = new Map();
  #buffer = "";
  #closed;
  #nextId = 0;

  constructor(child) {
    this.#input = child.stdio[3];
    this.#input.on("error", (error) => this.#disconnect(error));
    const output = child.stdio[4];
    output.setEncoding("utf8");
    output.on("data", (chunk) => this.#receive(chunk));
    output.on("error", (error) => this.#disconnect(error));
    child.once("error", (error) => this.#disconnect(error));
    child.once("close", (code, signal) =>
      this.#disconnect(new Error(`Chromium closed (${signal ?? code})`)));
  }

  #receive(chunk) {
    this.#buffer += chunk;
    let end;
    while ((end = this.#buffer.indexOf("\0")) !== -1) {
      const { id, result, error } = JSON.parse(this.#buffer.slice(0, end));
      this.#buffer = this.#buffer.slice(end + 1);
      this.#pending.get(id)?.(result, error);
    }
  }

  #disconnect(error) {
    this.#closed ??= error;
    for (const complete of this.#pending.values()) complete(undefined, error);
  }

  send(method, params = {}, sessionId) {
    if (this.#closed) return Promise.reject(this.#closed);
    const id = ++this.#nextId;
    return new Promise((resolve, reject) => {
      const timeout = setTimeout(() => {
        this.#pending.delete(id);
        reject(new Error(`Chromium timed out: ${method}`));
      }, 20_000);
      this.#pending.set(id, (result, error) => {
        clearTimeout(timeout);
        this.#pending.delete(id);
        if (error) reject(new Error(`${method}: ${error.message}`));
        else resolve(result);
      });
      this.#input.write(JSON.stringify({ id, method, params, sessionId }) + "\0");
    });
  }
}

class Page {
  constructor(protocol, origin, context, session, viewport) {
    this.protocol = protocol;
    this.origin = origin;
    this.context = context;
    this.session = session;
    this.viewport = viewport;
  }

  send(method, params) {
    return this.protocol.send(method, params, this.session);
  }

  async evaluate(expression) {
    const { result, exceptionDetails } = await this.send("Runtime.evaluate", {
      expression, returnByValue: true, awaitPromise: true,
    });
    if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
    return result.value;
  }

  async waitFor(condition, description = condition) {
    const deadline = Date.now() + 10_000;
    do {
      try {
        if (await this.evaluate(condition)) return;
      } catch (error) {
        // Navigation replaces the JavaScript context while this poll is in flight.
        if (!/context.*(destroyed|not found)|Cannot find context|Inspected target navigated/i.test(error.message)) throw error;
      }
      await delay(25);
    } while (Date.now() < deadline);
    throw new Error(`Timed out waiting for ${description}`);
  }

  async visit(path, expectedStatus = 200, ready) {
    const url = new URL(path, this.origin);
    if (!path.startsWith("/") || url.origin !== this.origin) throw new Error("Expected a fixture path");
    const previousDocument = await this.evaluate("performance.timeOrigin");
    const { errorText, loaderId } = await this.send("Page.navigate", { url: url.href });
    if (errorText) throw new Error(`Navigation failed for ${url.pathname}: ${errorText}`);
    const newDocument = loaderId ? ` && performance.timeOrigin !== ${previousDocument}` : "";
    await this.waitFor(
      `location.href === ${JSON.stringify(url.href)} && document.readyState === "complete"${newDocument}`,
      `document at ${url.pathname}`,
    );
    const status = await this.evaluate("performance.getEntriesByType('navigation')[0]?.responseStatus");
    if (status !== expectedStatus) throw new Error(`Expected HTTP ${expectedStatus} at ${url.pathname}, got ${status}`);
    if (ready) await this.waitFor(`(() => {
      const element = document.querySelector(${JSON.stringify(ready)});
      return element && (!(element instanceof HTMLImageElement) || element.naturalWidth > 0);
    })()`, ready);
  }

  async setCookie(cookie) {
    const result = await this.send("Network.setCookie", {
      ...cookie, url: this.origin, path: "/", secure: true, httpOnly: true, sameSite: "Lax",
    });
    if (!result.success) throw new Error("Chromium rejected the fixture cookie");
  }

  close() {
    return this.protocol.send("Target.disposeBrowserContext", { browserContextId: this.context });
  }

  async screenshot() {
    const layout = await this.evaluate(`(async () => {
      // The public fallback footer can display the randomly assigned fixture port.
      const host = document.querySelector("[data-public-host]");
      if (host?.textContent === location.host) host.textContent = "status.example.test";
      document.activeElement?.style?.setProperty("caret-color", "transparent", "important");
      window.scrollTo({ top: 0, left: 0, behavior: "instant" });
      await document.fonts.ready;
      await Promise.all([...document.images]
        .filter(image => image.loading !== "lazy")
        .map(image => image.decode().catch(() => {})));
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      // Reading scrollHeight forces layout in the current document.
      return {
        width: innerWidth,
        height: innerHeight,
        contentHeight: Math.max(document.documentElement.scrollHeight, document.body.scrollHeight),
      };
    })()`);
    const { width, height: viewportHeight } = this.viewport;
    if (layout.width !== width || layout.height !== viewportHeight) {
      throw new Error(`Expected a ${width}×${viewportHeight} viewport, got ${layout.width}×${layout.height}`);
    }
    const height = Math.max(viewportHeight, layout.contentHeight);
    const { data } = await this.send("Page.captureScreenshot", {
      format: "png", fromSurface: true, captureBeyondViewport: true,
      clip: { x: 0, y: 0, width, height, scale: 1 },
    });
    return { png: Buffer.from(data, "base64"), height };
  }
}

class Browser {
  constructor(protocol, origin, now) {
    this.protocol = protocol;
    this.origin = origin;
    this.now = now;
  }

  async page({ width, height, theme }) {
    const { browserContextId } = await this.protocol.send("Target.createBrowserContext", { disposeOnDetach: true });
    const { targetId } = await this.protocol.send("Target.createTarget", { url: "about:blank", browserContextId });
    const { sessionId } = await this.protocol.send("Target.attachToTarget", { targetId, flatten: true });
    const page = new Page(this.protocol, this.origin, browserContextId, sessionId, { width, height });
    await page.send("Page.enable");
    await page.send("Network.enable");
    await page.send("Network.setBypassServiceWorker", { bypass: true });
    await page.send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
    await page.send("Emulation.setEmulatedMedia", {
      features: [
        { name: "prefers-color-scheme", value: theme },
        { name: "prefers-reduced-motion", value: "reduce" },
      ],
    });
    await page.send("Emulation.setTimezoneOverride", { timezoneId: "UTC" });
    await page.send("Emulation.setLocaleOverride", { locale: "en_US" });
    await page.send("Emulation.setFocusEmulationEnabled", { enabled: true });
    await page.send("Page.addScriptToEvaluateOnNewDocument", {
      source: `{
        const now = ${this.now};
        const realDate = Date;
        const fixedNow = () => now;
        globalThis.Date = new Proxy(realDate, {
          apply: () => new realDate(now).toString(),
          construct: (target, args, type) => Reflect.construct(target, args.length ? args : [now], type),
          get: (target, key, receiver) => key === "now" ? fixedNow : Reflect.get(target, key, receiver),
        });
      }`,
    });
    return page;
  }
}

export async function withBrowser(chrome, { origin, now, certificate }, useBrowser) {
  const url = new URL(origin);
  const timestamp = Date.parse(now);
  if (url.hostname !== "127.0.0.1" || !["http:", "https:"].includes(url.protocol) || url.origin !== origin || !url.port) {
    throw new Error("The browser fixture must be an HTTP or HTTPS origin on 127.0.0.1");
  }
  let tlsArgs = [];
  if (url.protocol === "https:") {
    const cert = new X509Certificate(certificate);
    if (!cert.checkIP(url.hostname)) throw new Error("The HTTPS fixture certificate must cover 127.0.0.1");
    const publicKey = cert.publicKey.export({ type: "spki", format: "der" });
    const pin = createHash("sha256").update(publicKey).digest("base64");
    tlsArgs = [`--ignore-certificate-errors-spki-list=${pin}`];
  }
  if (!Number.isFinite(timestamp)) throw new Error("The capture fixture needs a fixed time");
  if (!chrome) throw new Error(`Pass --chrome or set UI_AUDIT_CHROME to Chromium ${CHROME_VERSION}`);

  const profile = await mkdtemp(join(tmpdir(), "status-page-chrome-"));
  // Only the fixture origin can bypass this proxy, even on loopback. Closing
  // each socket prevents redirects, subresources and background requests from
  // reaching another service.
  const denyProxy = createServer((socket) => socket.destroy());
  try {
    denyProxy.listen(0, "127.0.0.1");
    await once(denyProxy, "listening");
    const child = spawn(chrome, [
      "--remote-debugging-pipe",
      `--user-data-dir=${profile}`,
      `--proxy-server=http://127.0.0.1:${denyProxy.address().port}`,
      `--proxy-bypass-list=<-loopback>;${origin}`,
      ...tlsArgs,
      "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
      "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
      "--disable-quic",
      "--disable-background-networking",
      "--disable-component-update",
      "--disable-dev-shm-usage",
      // Draw complete frames so compositor timing cannot change rounded edges.
      "--run-all-compositor-stages-before-draw",
      "--disable-partial-raster",
      "--disable-threaded-scrolling",
      "--force-color-profile=srgb",
      "--lang=en-US",
      "--no-first-run",
      // The pinned Linux headless shell ships without an installed setuid sandbox.
      ...(process.platform === "linux" ? ["--no-sandbox"] : []),
      "about:blank",
    ], { stdio: ["ignore", "ignore", "inherit", "pipe", "pipe"] });
    const protocol = new Protocol(child);
    const exited = new Promise((resolveExit) => child.once("close", resolveExit));
    const interrupt = () => child.kill();
    process.once("SIGINT", interrupt);
    process.once("SIGTERM", interrupt);
    try {
      const { product } = await protocol.send("Browser.getVersion");
      if (product.split("/").at(-1) !== CHROME_VERSION) {
        throw new Error(`Expected Chromium ${CHROME_VERSION}, got ${product}`);
      }
      return await useBrowser(new Browser(protocol, origin, timestamp));
    } finally {
      process.removeListener("SIGINT", interrupt);
      process.removeListener("SIGTERM", interrupt);
      void protocol.send("Browser.close").catch(() => {});
      if (await Promise.race([exited, delay(2_000, "timeout", { ref: false })]) === "timeout") child.kill("SIGKILL");
      await exited;
    }
  } finally {
    await new Promise((resolveClose) => denyProxy.close(resolveClose));
    await rm(profile, { recursive: true, force: true });
  }
}
