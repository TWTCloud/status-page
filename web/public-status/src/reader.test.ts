import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";
import { follow, frozenOf, type Reading } from "./reader.ts";
import { dateFilter, type Route } from "./route.ts";

const now = Date.parse("2026-12-12T08:45:00Z");
const page = { id: "p-example", updated_at: "2026-12-01T00:00:00Z" };
const summary = { page, status: { description: "Operational" }, components: [], incidents: [{ id: "slow" }] };
const history = { page, components: [] };
const manifest = { generation: "g1", generated_at: "2026-12-12T08:00:00Z", expires_at: "2026-12-13T08:00:00Z" };

/** Follows a page whose files are `served`: a number is the status of a failure. */
function reader(t: TestContext, served: Record<string, unknown>, route: Route = { scope: "/p/example", screen: "summary" }) {
  t.mock.timers.enable({ apis: ["setTimeout", "Date"], now });
  const shown: [Reading, boolean][] = [];
  const asked: string[] = [];
  const state = { hidden: false, unlisted: false };
  t.mock.method(globalThis, "fetch", async (address: string, options: RequestInit) => {
    const name = address.replace("/p/example/", "");
    asked.push(name);
    assert.equal(options.credentials, "omit");
    const body = served[name] ?? 404;
    return typeof body === "number" ? new Response("{}", { status: body }) : Response.json(body);
  });
  const following = follow({
    route, filter: dateFilter("", ""), source: { origin: "", scope: "", mode: "same-origin" },
    hidden: () => state.hidden, hideFromSearch: () => { state.unlisted = true; },
    show: (reading, announce) => shown.push([reading, announce]),
  });
  t.after(following.stop);
  return {
    following, shown, asked, state, served,
    last: () => shown.at(-1)![0],
    reads: () => asked.filter((name) => name === "summary.json").length,
    async pass(milliseconds: number) {
      t.mock.timers.tick(milliseconds);
      await new Promise(setImmediate);
    },
  };
}

test("the page is read again each minute, and never while it is hidden", async (t) => {
  const { following, reads, pass, state, shown } = reader(t, { "summary.json": summary, "history.json": history });
  await following.start();
  assert.deepEqual(shown.map(([reading, announce]) => [reading.screen, announce]), [["loading", false], ["summary", false]]);
  await pass(59_999);
  assert.equal(reads(), 1);
  await pass(1);
  assert.equal(reads(), 2);
  assert.equal(shown.at(-1)![1], true, "a reading that nobody asked for is announced");

  state.hidden = true;
  await pass(60_000);
  await pass(180_000);
  assert.equal(reads(), 3, "the one already planned, then none");
  state.hidden = false;
  following.resume();
  await pass(0);
  assert.equal(reads(), 4);
});

test("an outage shows the published copy until it expires", async (t) => {
  const { following, last, pass, served } = reader(t, {
    "summary.json": 503, "snapshot/manifest.json": manifest, "snapshot/g1/summary.json": summary, "snapshot/g1/history.json": history,
  });
  await following.start();
  assert.equal(frozenOf(last())?.capturedAt, manifest.generated_at);
  served["snapshot/manifest.json"] = 503;
  await pass(60_000);
  assert.equal(last().screen, "unavailable");
  served["summary.json"] = summary;
  await pass(60_000);
  assert.deepEqual([last().screen, frozenOf(last())], ["summary", undefined]);
});

test("a copy leaves the page the moment it expires", async (t) => {
  const { following, last, pass } = reader(t, {
    "summary.json": 503, "snapshot/manifest.json": { ...manifest, expires_at: "2026-12-12T08:45:30Z" },
    "snapshot/g1/summary.json": summary, "snapshot/g1/history.json": history,
  });
  await following.start();
  await pass(29_999);
  assert.equal(last().screen, "summary");
  await pass(1);
  assert.equal(last().screen, "unavailable");
});

test("a missing page and a refused reading never ask for the copy", async (t) => {
  for (const status of [404, 429]) {
    await t.test(String(status), async (t) => {
      const { following, last, asked, state } = reader(t, { "summary.json": status, "snapshot/manifest.json": manifest });
      await following.start();
      assert.equal(last().screen, "unavailable");
      assert.ok(asked.every((name) => !name.startsWith("snapshot/")));
      assert.equal(state.unlisted, status === 404);
    });
  }
});

test("a copy of another page, or one with an unsafe address, is refused", async (t) => {
  for (const [name, files] of Object.entries({
    page: { "snapshot/manifest.json": manifest, "snapshot/g1/history.json": { page: { id: "p-other" }, components: [] } },
    address: { "snapshot/manifest.json": { ...manifest, generation: "../g1" } },
    future: { "snapshot/manifest.json": { ...manifest, generated_at: "2026-12-12T09:00:00Z" } },
  })) {
    await t.test(name, async (t) => {
      const { following, last } = reader(t, { "summary.json": 503, "snapshot/g1/summary.json": summary, "snapshot/g1/history.json": history, ...files });
      await following.start();
      assert.equal(last().screen, "unavailable");
    });
  }
});

test("the overview does without its history, and drops the series it cannot draw", async (t) => {
  const { following, last, pass, served } = reader(t, { "summary.json": summary, "history.json": 503 });
  const shownHistory = () => { const reading = last(); return reading.screen === "summary" && reading.history; };
  await following.start();
  assert.equal(shownHistory(), null);
  const day = { date: "2026-12-11", status: "operational", uptime_percent: 100, downtime_minutes: 0, incidents: [] };
  const drawn = { id: "api", uptime_percent: 100, days: Array(90).fill(day) };
  served["history.json"] = { page, components: [drawn, { ...drawn, id: "short", days: [day] }, { ...drawn, id: "odd", days: Array(90).fill({ ...day, status: "melted" }) }] };
  await pass(60_000);
  assert.deepEqual(shownHistory(), [drawn]);
});

test("charts are asked for by a page that has them, and stay during the next reading", async (t) => {
  const measured = { ...summary, page: { ...page, response_times: true } };
  const charts = { page_id: page.id, components: {} };
  const { following, shown, last, pass, served } = reader(t, { "summary.json": measured, "history.json": history, "response-times.json": charts });
  await following.start();
  const chartsOf = (reading: Reading) => reading.screen === "summary" && reading.responseTimes;
  assert.deepEqual(chartsOf(last()), charts);
  const before = shown.length;
  await pass(60_000);
  assert.ok(shown.slice(before).every(([reading]) => chartsOf(reading)), "no reading without them");
  served["response-times.json"] = { ...charts, page_id: "p-other" };
  await pass(60_000);
  assert.equal(chartsOf(last()), null);
});

test("the history takes the incidents under way from the summary of the same page", async (t) => {
  const { following, last } = reader(t, { "summary.json": summary, "incidents.json": { page, incidents: [] } }, { scope: "/p/example", screen: "archive" });
  await following.start();
  const reading = last();
  assert.deepEqual(reading.screen === "archive" && reading.ongoing, summary.incidents);
});

test("an incomplete answer counts as missing data, and the page is read again", async (t) => {
  for (const [route, name, answers] of [
    [{ scope: "/p/example", screen: "summary" }, "summary.json", [{}, { page, components: [], incidents: [] }]],
    [{ scope: "/p/example", screen: "detail", id: "slow" }, "incidents/slow.json", [{}, { page }, { page: {}, incident: { status: "identified" } }]],
  ] as [Route, string, object[]][]) for (const answer of answers) {
    await t.test(JSON.stringify(answer), async (t) => {
      const { following, last, asked, pass } = reader(t, { [name]: answer }, route);
      await following.start();
      assert.equal(last().screen, "unavailable");
      await pass(60_000);
      assert.equal(asked.filter((file) => file === name).length, 2);
    });
  }
});
