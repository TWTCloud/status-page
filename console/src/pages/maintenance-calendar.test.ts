import { strict as assert } from "node:assert";
import { test } from "node:test";
import { locale, setLocale } from "../i18n.ts";
import { emptyWeekText, loadMaintenanceRule, loadWeek } from "./maintenance-calendar.ts";

const week = "2026-12-07";
const time_zone = "UTC";
const dates = ["2026-12-07", "2026-12-08"];
const rule = (id: number) => ({ maintenance: { id }, active: null, scheduled: null });
const days = (first: boolean, second: boolean) => [
  { date: dates[0], active: first, scheduled: false },
  { date: dates[1], active: false, scheduled: second },
];

test("the calendar reads 200 rules initially and keeps the remaining pages available for the same week", async (t) => {
  const requests: string[] = [];
  t.mock.method(globalThis, "fetch", async (path: string) => {
    requests.push(path);
    if (path === "/api/v1/maintenances/201") return Response.json(rule(201).maintenance);
    const query = new URL(path, "http://console.invalid").searchParams;
    if (query.get("rule_id") === "201") {
      assert.equal(query.get("limit"), "1");
      return Response.json({ week, time_zone, days: days(true, false), items: [{ ...rule(1), days: days(true, false) }], next_cursor: "1" });
    }
    assert.equal(query.get("limit"), "50");
    const cursor = Number(query.get("cursor") ?? 0);
    const items = Array.from({ length: Math.min(50, 252 - cursor) }, (_, index) => {
      const id = cursor + index + 1;
      return { ...rule(id), days: days(id === 1, id === 201) };
    });
    return Response.json({ week, time_zone, days: days(true, true), items, next_cursor: cursor + 50 < 252 ? String(cursor + 50) : null });
  });

  const result = await loadWeek(null);
  assert.deepEqual(requests, [
    "/api/v1/maintenances/calendar?limit=50",
    `/api/v1/maintenances/calendar?limit=50&week=${week}&cursor=50`,
    `/api/v1/maintenances/calendar?limit=50&week=${week}&cursor=100`,
    `/api/v1/maintenances/calendar?limit=50&week=${week}&cursor=150`,
  ]);
  assert.deepEqual(result.dates, dates);
  assert.deepEqual(result.entries.map((entry) => entry.rule.id), Array.from({ length: 200 }, (_, index) => index + 1));
  assert.deepEqual(result.entries[0]?.days, days(true, false));
  assert.deepEqual(result.entries[1]?.days, days(false, false));

  assert.ok(result.next);
  const following = await loadWeek(result.monday, { next: result.next });
  assert.deepEqual(requests.slice(4), [`/api/v1/maintenances/calendar?limit=50&week=${week}&cursor=200`]);
  assert.deepEqual(following.entries.map((entry) => entry.rule.id), Array.from({ length: 50 }, (_, index) => 201 + index));
  assert.deepEqual(following.entries[0]?.days, days(false, true));

  assert.ok(following.next);
  const last = await loadWeek(following.monday, { next: following.next });
  assert.deepEqual(requests.slice(5), [`/api/v1/maintenances/calendar?limit=50&week=${week}&cursor=250`]);
  assert.deepEqual(last.entries.map((entry) => entry.rule.id), [251, 252]);
  assert.equal(last.next, null);

  const details = await loadMaintenanceRule(201);
  assert.deepEqual(requests.slice(6), [
    "/api/v1/maintenances/calendar?limit=1&rule_id=201",
    `/api/v1/maintenances/calendar?limit=50&week=${week}`,
    ...requests.slice(1, 4),
    "/api/v1/maintenances/201",
  ]);
  assert.equal(details.rule?.id, 201);
  assert.equal(details.entry, undefined);
});

test("the creation form only reads one rule to find the organisation time zone", async (t) => {
  const requests: string[] = [];
  t.mock.method(globalThis, "fetch", async (path: string) => {
    requests.push(path);
    return Response.json({ week, time_zone: "Europe/Paris", days: days(false, false), items: [rule(1)], next_cursor: "older" });
  });

  const details = await loadMaintenanceRule(undefined);
  assert.deepEqual(requests, ["/api/v1/maintenances/calendar?limit=1"]);
  assert.equal(details.zone, "Europe/Paris");
  assert.equal(details.rule, undefined);
});

test("the detail reads the window of a running rule outside the first calendar page", async (t) => {
  const requests: string[] = [];
  const active = { starts_at: 1_786_000_000, ends_at: 1_786_000_600 };
  t.mock.method(globalThis, "fetch", async (path: string) => {
    requests.push(path);
    if (path === "/api/v1/maintenances/201") return Response.json(rule(201).maintenance);
    const query = new URL(path, "http://console.invalid").searchParams;
    const item = query.get("rule_id") === "201" ? { ...rule(201), active, days: days(true, false) } : rule(1);
    return Response.json({ week, time_zone, days: days(true, false), items: [item], next_cursor: null });
  });

  const details = await loadMaintenanceRule(201);
  assert.equal(details.rule?.id, 201);
  assert.deepEqual(details.entry?.active, active);
  assert.deepEqual(requests, ["/api/v1/maintenances/calendar?limit=1&rule_id=201"]);
});

test("an older calendar retries with one rule per page to keep their marks separate", async (t) => {
  const requests: string[] = [];
  const answers = [
    { days: days(true, true), items: [rule(1), rule(2)], next_cursor: null },
    { days: days(true, false), items: [rule(1)], next_cursor: "old-cursor" },
    { days: days(false, true), items: [rule(2)], next_cursor: null },
  ];
  t.mock.method(globalThis, "fetch", async (path: string) => {
    requests.push(path);
    const answer = answers.shift();
    assert.ok(answer);
    return Response.json({ week, time_zone, ...answer });
  });

  const result = await loadWeek(null);
  assert.deepEqual(requests, [
    "/api/v1/maintenances/calendar?limit=50",
    `/api/v1/maintenances/calendar?limit=1&week=${week}`,
    `/api/v1/maintenances/calendar?limit=1&week=${week}&cursor=old-cursor`,
  ]);
  assert.deepEqual(result.entries.map((entry) => entry.rule.id), [1, 2]);
  assert.deepEqual(result.entries[0]?.days, days(true, false));
  assert.deepEqual(result.entries[1]?.days, days(false, true));
});

test("a continuation against an older calendar still reads just one rule with its day marks", async (t) => {
  const requests: string[] = [];
  t.mock.method(globalThis, "fetch", async (path: string) => {
    requests.push(path);
    return Response.json({ week, time_zone, days: days(false, true), items: [rule(201)], next_cursor: "older" });
  });

  const result = await loadWeek(week, { next: { cursor: "old-cursor", pageSize: 1 } });
  assert.deepEqual(requests, [`/api/v1/maintenances/calendar?limit=1&week=${week}&cursor=old-cursor`]);
  assert.deepEqual(result.entries[0]?.days, days(false, true));
  assert.deepEqual(result.next, { cursor: "older", pageSize: 1 });
});

test("the empty state describes only the rules shown when more pages exist, in French and English", () => {
  const previous = locale();
  try {
    setLocale("fr");
    assert.equal(emptyWeekText(true), "Aucune fenêtre dans les règles affichées.");
    assert.equal(emptyWeekText(false), "Aucune maintenance prévue cette semaine.");
    setLocale("en");
    assert.equal(emptyWeekText(true), "No windows in the rules shown.");
    assert.equal(emptyWeekText(false), "No maintenance planned this week.");
  } finally {
    setLocale(previous);
  }
});
