import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import test, { after } from "node:test";
import { chromium, firefox, webkit, type Browser, type BrowserContextOptions, type Page } from "playwright-core";
import { now, received, situations, start } from "./server.ts";

/** BROWSER=chromium, firefox or webkit. CI runs the three. */
const engine = { chromium, firefox, webkit }[process.env["BROWSER"] ?? "chromium"]!;
const axe = readFileSync(createRequire(import.meta.url).resolve("axe-core/axe.min.js"), "utf8");
const site = await start();
const browser: Browser = await engine.launch(process.env["BROWSER_PATH"] ? { executablePath: process.env["BROWSER_PATH"] } : {});
after(async () => {
  await browser.close();
  site.stop();
});

const wide = { width: 1280, height: 900 };
const phone = { width: 390, height: 844 };

/** Opens a page whose errors fail the test: a refused script, style or image is one. */
async function open(address: string, options: BrowserContextOptions = {}): Promise<Page> {
  const context = await browser.newContext({ viewport: wide, locale: "fr-FR", timezoneId: "Europe/Paris", ...options });
  if (options.javaScriptEnabled !== false) await context.clock.install({ time: now });
  const page = await context.newPage();
  // The browser writes in its console each answer of the server that is an error, and those are part of the tests.
  page.on("console", (message) => { if (message.type() === "error" && !/status of (404|503)/.test(message.text())) assert.fail(`${address}: ${message.text()}`); });
  page.on("pageerror", (error) => assert.fail(`${address}: ${error.message}`));
  await page.goto(address);
  if (options.javaScriptEnabled !== false) await page.locator('#view[aria-busy="false"], body > main').waitFor();
  return page;
}

async function examine(page: Page, name: string): Promise<void> {
  const found = await page.evaluate(() => {
    const width = document.documentElement.clientWidth;
    const out = [...document.querySelectorAll("body *")].filter((element) => {
      const box = element.getBoundingClientRect();
      return box.width > 1 && element.checkVisibility() && !element.closest(".sr-only, .skip") && (box.right > width + 1 || box.left < -1);
    });
    return {
      out: out.map((element) => `${element.localName}.${element.className}`),
      scroll: document.documentElement.scrollWidth - width,
      titles: document.querySelectorAll("h1").length,
      text: document.body.innerText,
    };
  });
  assert.deepEqual([found.scroll, found.out], [0, []], `${name} overflows`);
  assert.equal(found.titles, 1, `${name} has one title`);
  assert.doesNotMatch(found.text, /undefined|NaN|\[object|Invalid Date|[↗→←]/, name);
  await page.evaluate(axe);
  const violations = await page.evaluate(async () => {
    const { axe } = window as unknown as { axe: { run: () => Promise<{ violations: { id: string; nodes: { target: string[]; failureSummary: string }[] }[] }> } };
    return (await axe.run()).violations.map(({ id, nodes }) => `${id}: ${nodes[0]!.target} ${nodes[0]!.failureSummary}`);
  });
  assert.deepEqual(violations, [], name);
}

const screens = [
  "incident/", "operational/", "outage/", "long/", "empty/", "copy/", "down/", "incident/#subscribe=example-confirmation",
  "incident/history", "long/history", "empty/history", "incident/incidents/lenteurs-api", "long/incidents/lenteurs-api",
  "incident/incidents/interruption-connexion", "incident/incidents/rotation-certificats", "incident/incidents/missing", "incident/nowhere/else",
  "incident/unsubscribe", "missing/",
];
for (const [viewport, colorScheme] of [[wide, "light"], [phone, "dark"], [phone, "light"], [wide, "dark"]] as const) {
  test(`every screen fits and is accessible at ${viewport.width} px, ${colorScheme}`, async () => {
    for (const screen of screens) {
      const page = await open(site.page(screen), { viewport, colorScheme });
      await examine(page, screen);
      await page.context().close();
    }
  });
}

test("text at 200 % on a small screen does not overflow", async () => {
  const page = await open(site.page("long/"), { viewport: { width: 320, height: 800 } });
  await page.evaluate(() => { document.documentElement.style.fontSize = "200%"; });
  const width = () => page.evaluate(() => document.documentElement.scrollWidth);
  assert.equal(await width(), 320);
  for (const note of await page.locator(".component-info > summary:visible").all()) {
    await note.click();
    // The scroll bar of a computer takes some of the 320 px: fitting in the window is not enough.
    const beyond = await page.locator(".component-info[open] .component-popover").evaluate((element) => element.getBoundingClientRect().right - element.closest(".surface")!.getBoundingClientRect().right);
    assert.ok(beyond <= 0, `the note leaves its card by ${beyond} px`);
  }
  for (const days of await page.locator(".day-input:visible").all()) for (const end of ["Home", "End"]) {
    await days.focus();
    await page.keyboard.press(end);
    await page.locator(".day-tooltip").waitFor();
    assert.equal(await width(), 320, "detail of a day");
  }
  await page.context().close();
});

test("the page is there before its script, and says so without one", async () => {
  const page = await open(site.page("incident/"), { javaScriptEnabled: false });
  assert.ok(await page.getByRole("link", { name: "Subscribe" }).isVisible());
  assert.ok(await page.locator("noscript p").isVisible());
  assert.ok(await page.locator(".loading-card").isHidden());
  await page.goto(site.page("incident/unsubscribe"));
  assert.ok(await page.getByRole("button", { name: "Se désabonner" }).isVisible());
  await page.context().close();
});

test("data that the page cannot draw count as missing data", async () => {
  const page = await open(site.page("broken/"));
  await page.getByText("Données indisponibles").waitFor();
  assert.ok(await page.getByRole("button", { name: "Réessayer" }).isVisible());
  await page.context().close();
});

test("the page takes the elements that were served, without drawing them twice", async () => {
  const page = await open(site.page("incident/"));
  for (const only of ["header", "main", "footer", "#main", "#view", "#subscriptions", "noscript"]) assert.equal(await page.locator(only).count(), 1, only);
  await page.context().close();
});

test("during an incident, the healthy groups fold and name their services", async () => {
  const page = await open(site.page("incident/"));
  const groups = page.locator(".component-group");
  assert.deepEqual(await groups.evaluateAll((all) => all.map((group) => (group as HTMLDetailsElement).open)), [true, false]);
  assert.match(await groups.nth(1).locator("> summary").innerText(), /Authentification,\sNotifications/);
  await groups.nth(1).locator("> summary").click();
  assert.ok(await page.getByRole("slider", { name: /Notifications/ }).isVisible());
  // The choice of the reader outlives the next reading.
  await page.clock.runFor(61_000);
  assert.ok(await page.getByRole("slider", { name: /Notifications/ }).isVisible());
  await page.goto(site.page("operational/"));
  await page.locator(".component-group").first().waitFor();
  assert.equal(await page.locator(".component-group:not([open])").count(), 0);
  await page.context().close();
});

test("a day is read with the keyboard, the pointer and a finger", async () => {
  const page = await open(site.page("incident/"));
  const days = page.getByRole("slider", { name: /API publique/ }).first();
  const detail = page.locator(".day-tooltip");
  await days.focus();
  await page.keyboard.press("Home");
  await detail.getByText("13 septembre 2026").waitFor();
  await page.keyboard.press("ArrowRight");
  await detail.getByText("14 septembre 2026").waitFor();
  assert.match((await days.getAttribute("aria-valuetext"))!, /^14 septembre 2026\. Opérationnel/);
  await page.keyboard.press("Escape");
  await detail.waitFor({ state: "detached" });
  const box = (await days.boundingBox())!;
  await page.mouse.move(box.x + box.width - 2, box.y + 8);
  await detail.getByText("11 décembre 2026").waitFor();
  await page.context().close();

  if (engine === firefox) return; // Playwright has no touch screen there.
  const touched = await open(site.page("incident/"), { viewport: phone, hasTouch: true });
  assert.equal(await touched.locator(".daily-bars").first().locator(".day-bar").count(), 45);
  await touched.getByRole("slider", { name: /API publique/ }).first().tap();
  await touched.locator(".day-tooltip").waitFor();
  await touched.context().close();
});

test("no card cuts the detail of a day or the note of a service", async () => {
  // Playwright calls visible what an ancestor cuts.
  const cut = (element: Element) => {
    const box = element.getBoundingClientRect();
    for (let parent = element.parentElement; parent; parent = parent.parentElement) {
      const limits = parent.getBoundingClientRect();
      if (getComputedStyle(parent).overflow !== "visible" && (box.top < limits.top || box.bottom > limits.bottom)) return parent.className;
    }
    return null;
  };
  for (const name of ["incident", "operational", "outage"]) {
    const page = await open(site.page(`${name}/`));
    for (const end of ["first", "last"] as const) {
      await page.locator(".daily-bars")[end]().scrollIntoViewIfNeeded();
      await page.locator(".day-input:visible")[end]().focus();
      await page.keyboard.press("Home");
      assert.equal(await page.locator(".day-tooltip").evaluate(cut), null, `${name}: ${end} day`);
      await page.keyboard.press("Escape");
      await page.locator(".component-info > summary:visible")[end]().click();
      assert.equal(await page.locator(".component-info[open] .component-popover").evaluate(cut), null, `${name}: ${end} note`);
      await page.keyboard.press("Escape");
    }
    await page.context().close();
  }
});

test("the response times open, change of period and are listed", async () => {
  const page = await open(site.page("incident/"));
  await page.getByText("Temps de réponse moyen").click();
  await page.locator(".response-time-chart svg").waitFor();
  await page.getByText("7 jours", { exact: true }).click();
  await page.locator(".response-time-measurements summary").click();
  await page.locator(".response-time-measurements li").nth(167).waitFor();
  assert.equal(await page.locator(".response-time-measurements li").getByText("Aucune mesure").count(), 1);
  await page.context().close();
});

test("the visitor changes the theme, and the page remembers it", async () => {
  const page = await open(site.page("incident/"), { colorScheme: "light" });
  const scheme = () => page.evaluate(() => getComputedStyle(document.documentElement).colorScheme);
  assert.equal(await scheme(), "light");
  await page.getByRole("button", { name: "Passer au thème sombre" }).click();
  assert.equal(await scheme(), "dark");
  await page.reload();
  await page.getByRole("button", { name: "Passer au thème clair" }).waitFor();
  assert.equal(await scheme(), "dark");
  await page.context().close();
});

test("the main button has the colour of the owner, or black", async () => {
  for (const [name, background, text] of [["incident", "rgb(28, 28, 28)", "rgb(255, 255, 255)"], ["operational", "rgb(255, 204, 51)", "rgb(0, 0, 0)"], ["outage", "rgb(11, 107, 117)", "rgb(255, 255, 255)"]]) {
    const page = await open(site.page(`${name}/`));
    const look = await page.locator("#subscribe-link").evaluate((link) => [getComputedStyle(link).backgroundColor, getComputedStyle(link).color]);
    assert.deepEqual(look, [background, text], name);
    await page.context().close();
  }
});

test("a visitor subscribes to one service, then confirms", async () => {
  const page = await open(site.page("incident/history"));
  await page.getByRole("link", { name: "S’abonner", exact: true }).click();
  const send = page.getByRole("button", { name: "S’abonner" });
  await send.waitFor();
  await page.waitForFunction(() => scrollY > 0);
  await page.getByLabel("Adresse e-mail").fill("visiteur@example.com");
  await page.getByText("Seulement les services que je choisis").click();
  await send.click();
  await page.getByText(/Choisissez entre 1 et/).waitFor();
  await page.getByText("Services en ligne · API publique").click();
  await send.click();
  await page.locator("#email-subscription .result").getByText(/24 heures/).waitFor();
  assert.deepEqual(received.pop(), { path: "subscriptions", body: { email: "visiteur@example.com", every_update: false, components: ["api"] } });
  await page.context().close();

  const link = await open(site.page("incident/#subscribe=example-confirmation"));
  await link.getByRole("button", { name: "Confirmer" }).click();
  await link.locator("#subscription-link .result").waitFor();
  assert.deepEqual(received.pop()?.body, { token: "example-confirmation" });
  await link.context().close();
});

test("the choices of the form show the focus of the keyboard", async () => {
  const page = await open(site.page("incident/"));
  await page.getByLabel("Adresse e-mail").focus();
  for (const name of ["scope", ""]) {
    await page.keyboard.press("Tab");
    const drawn = await page.evaluate(() => {
      const input = document.activeElement as HTMLInputElement;
      return [input.name, getComputedStyle(input.nextElementSibling!).outlineStyle];
    });
    assert.deepEqual(drawn, [name, "solid"]);
  }
  await page.context().close();
});

test("the history is filtered by date, and refuses dates in the wrong order", async () => {
  const page = await open(site.page("incident/history"));
  await page.getByLabel("Du", { exact: true }).fill("2026-11-30");
  await page.getByLabel("Au", { exact: true }).fill("2026-11-18");
  await page.getByRole("button", { name: "Filtrer" }).click();
  await page.locator("#filter-error").waitFor();
  await page.getByLabel("Du", { exact: true }).fill("2026-11-02");
  await page.getByRole("button", { name: "Filtrer" }).click();
  await page.waitForURL(/from=2026-11-02&to=2026-11-18/);
  await page.context().close();
});

test("a new incident moves neither what is read nor what is typed", async (t) => {
  const page = await open(site.page("incident/"));
  const field = page.getByLabel("Adresse e-mail");
  await field.fill("visiteur@example.com");
  const top = () => page.locator("[data-component=api]").evaluate((row) => Math.round(row.getBoundingClientRect().top));
  await page.locator("[data-component=api]").evaluate((row) => scrollBy({ top: row.getBoundingClientRect().top - 20, behavior: "instant" }));
  const before = await top();
  const { incidents } = situations["incident"]!.summary;
  incidents.unshift({ ...incidents[0]!, id: "new", name: "Connexions impossibles" });
  t.after(() => incidents.shift());
  await page.clock.runFor(61_000);
  await page.getByRole("link", { name: "Connexions impossibles" }).first().waitFor();
  assert.ok(Math.abs((await top()) - before) <= 1, `moved from ${before} to ${await top()}`);
  assert.ok(await field.evaluate((input: HTMLInputElement) => input === document.activeElement && input.value === "visiteur@example.com"));
  await page.context().close();
});

/** Changes the data of a page, waits for its next reading, and gives how far an element moved. */
async function moved(page: Page, selector: string, change: () => void, news: string): Promise<number> {
  const top = () => page.locator(selector).first().evaluate((element) => element.getBoundingClientRect().top);
  const before = await top();
  change();
  await page.clock.runFor(61_000);
  await page.getByText(news).first().waitFor();
  return Math.abs((await top()) - before);
}

test("the form stays in place when an incident starts above it", async (t) => {
  const page = await open(site.page("incident/#email-subscription"), { viewport: { width: 390, height: 400 } });
  await page.getByLabel("Adresse e-mail").focus();
  const { incidents } = situations["incident"]!.summary;
  t.after(() => incidents.shift());
  assert.ok(await moved(page, "#email-subscription", () => incidents.unshift({ ...incidents[0]!, id: "new", name: "Connexions impossibles" }), "Connexions impossibles") <= 1);
  await page.context().close();
});

test("a new message does not move the timeline that is read", async (t) => {
  const page = await open(site.page("incident/incidents/lenteurs-api"), { viewport: { width: 390, height: 400 } });
  await page.locator(".timeline-step").last().evaluate((step) => step.scrollIntoView({ block: "start" }));
  assert.ok(await page.evaluate(() => scrollY > 0));
  const messages = situations["incident"]!.summary.incidents[0]!.incident_updates;
  t.after(() => messages.shift());
  assert.ok(await moved(page, ".timeline-step:last-child", () => messages.unshift({ ...messages[0]!, id: "new", body: "Un nouveau message." }), "Un nouveau message.") <= 1);
  await page.context().close();
});

test("a group that folds around the focus takes it", async (t) => {
  const page = await open(site.page("operational/"));
  await page.locator(".component-group").nth(1).locator(".component-info > summary").first().focus();
  const service = situations["operational"]!.summary.components.find(({ id }) => id === "api")!;
  t.after(() => { service.status = "operational"; });
  service.status = "major_outage";
  await page.clock.runFor(61_000);
  await page.locator(".component-group:not([open])").waitFor();
  assert.equal(await page.evaluate(() => document.activeElement!.parentElement!.className), "component-group");
  await page.context().close();
});

test("an exported page reads the data of another address", async () => {
  const page = await open(site.exported);
  await page.getByRole("heading", { name: "Performances dégradées" }).waitFor();
  assert.match((await page.locator('a[data-feed="rss"]').getAttribute("href"))!, /^http:\/\/127\.0\.0\.1:\d+\/p\/incident\/rss\.xml$/);
  await page.context().close();
});
