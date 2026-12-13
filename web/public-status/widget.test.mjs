import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { runInNewContext } from "node:vm";

const script = readFileSync(new URL("./widget.js", import.meta.url), "utf8");

test("the public widget displays the projected status and data delay", async () => {
  for (const [lang, status, projectedLabel, color, dataDelayed, expected] of [
    ["en", "major_outage", "Major outage", "#bc5264", false, "Major outage"],
    ["en", "major_outage", "Major outage", "#bc5264", true, "Major outage · Data delayed"],
    ["fr", "unknown", "Données manquantes", "#858b85", true, "Données manquantes · Données retardées"],
  ]) {
    const endpoint = "/p/overview/components/api.json";
    const label = { setAttribute() {}, before() {} };
    const widget = {
      dataset: { statusWidget: endpoint },
      querySelector: () => label,
      closest: () => ({ lang }),
    };
    let load;
    runInNewContext(script, {
      URL,
      AbortSignal,
      document: {
        baseURI: "https://status.example.com/",
        querySelectorAll: () => ({ forEach: (callback) => { load = callback(widget); } }),
        createElementNS: () => ({ append() {}, setAttribute() {} }),
      },
      fetch: async (url, options) => {
        assert.equal(url.pathname, endpoint);
        assert.equal(options.credentials, "omit");
        return {
          ok: true,
          json: async () => ({ status, label: projectedLabel, color, data_delayed: dataDelayed }),
        };
      },
    });
    await load;
    assert.equal(label.textContent, expected);
  }
});
