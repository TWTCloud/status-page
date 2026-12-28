import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { runInNewContext } from "node:vm";
import { appearance, lastDays } from "./appearance.js";
import { strings } from "./i18n.js";
import { dataSource, pageAsset, publicId } from "./source.js";

const script = readFileSync(new URL("./status.js", import.meta.url), "utf8").replace(/^import .*;\n/gm, "");
const created = "2026-12-27T23:59:00Z";
const resolved = "2026-12-28T00:00:00Z";

function element(localName) {
  return {
    localName,
    dataset: {},
    children: [],
    classList: { toggle() {} },
    setAttribute() {},
    addEventListener() {},
    querySelectorAll: () => [],
    contains: () => false,
    get childElementCount() { return this.children.length; },
    append(...children) { this.children.push(...children); },
    replaceChildren(...children) { this.children = children; },
  };
}

async function incidentCard(locale, report) {
  const elements = new Map();
  const document = {
    hidden: true,
    documentElement: { style: { removeProperty() {} } },
    querySelector(selector) {
      if (['meta[name="status-api"]', 'meta[name="status-page"]', 'link[rel="icon"]', ":target"].includes(selector)) return null;
      if (!elements.has(selector)) elements.set(selector, element("div"));
      return elements.get(selector);
    },
    querySelectorAll: () => [],
    createElement: element,
    createElementNS: (_, tag) => element(tag),
    addEventListener() {},
  };
  const data = {
    page: { id: "services", name: "Service status", locale },
    incident: {
      id: "outage", name: "Service outage", status: "resolved", impact: "major", created_at: created, resolved_at: resolved,
      components: [{ id: "api", name: "Public API", status: "operational" }],
      incident_updates: [{ status: "resolved", body: "Service restored", display_at: resolved }],
      ...(report && { report }),
    },
  };
  await runInNewContext(script, {
    appearance, lastDays, strings, dataSource, pageAsset, publicId, document,
    URL, URLSearchParams, AbortSignal, clearTimeout, scrollY: 0,
    location: new URL("https://status.example.test/p/services/incidents/outage"),
    navigator: { language: "en" },
    matchMedia: () => ({ addEventListener() {} }),
    window: { statusTheme: { shown: () => "light", onBrowserChange() {}, receive() {} }, addEventListener() {} },
    fetch: async (url) => {
      assert.equal(url, "/p/services/incidents/outage.json");
      return { ok: true, headers: new Map(), json: async () => data };
    },
  });
  return elements.get("#view").children[0];
}

test("the public incident shows a published report below the timeline as plain text", async () => {
  const copy = "Literal <strong>example</strong>";
  const card = await incidentCard("fr", {
    what_happened: copy, impact: "API inaccessible", cause: "", follow_up: "Vérification ajoutée", duration_seconds: 93_780,
  });
  const [header, timeline, report] = card.children;
  assert.equal(header.children[0].children[2].children[1].textContent, " · Public API (Opérationnel)");
  assert.equal(timeline.className, "event-timeline");
  assert.equal(report.children[0].textContent, "Compte rendu d’incident");
  assert.equal(report.children[1].children[0].children[1].dateTime, resolved);
  assert.equal(report.children[1].children[1].textContent, "Durée · 1 j 2 h 3 min");
  assert.deepEqual(report.children.slice(2).map((part) => part.children[0].textContent), ["Que s’est-il passé ?", "Impact", "Ce qui change"]);
  const paragraph = report.children[2].children[1];
  assert.equal(paragraph.textContent, copy);
  assert.deepEqual(paragraph.children, []);
});

test("the public incident without a report keeps its original layout", async () => {
  const card = await incidentCard("en");
  assert.equal(card.localName, "article");
  assert.deepEqual(card.children.map((part) => part.className), ["event-heading", "event-timeline"]);
});

test("both languages use 24 hours", async () => {
  const times = (node) => [node, ...(node.children ?? []).flatMap(times)].filter((part) => part.localName === "time");
  for (const [locale, expected] of [["en", "28 Dec 2026, 00:00\u00a0UTC"], ["fr", "28 déc. 2026, 00:00\u00a0UTC"]]) {
    const card = await incidentCard(locale);
    assert.ok(times(card).some((time) => time.textContent === expected), `${locale}: ${times(card).map((time) => time.textContent)}`);
  }
});
