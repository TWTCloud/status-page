import { strict as assert } from "node:assert";
import { test } from "node:test";
import { loadWeek } from "./maintenance-calendar.ts";

const week = "2026-12-07";
const time_zone = "UTC";
const dates = ["2026-12-07", "2026-12-08"];
const rule = (id: number) => ({ maintenance: { id }, active: null, scheduled: null });
const days = (first: boolean, second: boolean) => [
  { date: dates[0], active: first, scheduled: false },
  { date: dates[1], active: false, scheduled: second },
];

test("the calendar reads up to 200 rules in pages of 50 and uses the marks of each rule", async (t) => {
  const requests: string[] = [];
  t.mock.method(globalThis, "fetch", async (path: string) => {
    requests.push(path);
    const query = new URL(path, "http://console.invalid").searchParams;
    assert.equal(query.get("limit"), "50");
    const cursor = Number(query.get("cursor") ?? 0);
    const items = Array.from({ length: 50 }, (_, index) => {
      const id = cursor + index + 1;
      return { ...rule(id), days: days(id === 1, id === 2) };
    });
    return Response.json({ week, time_zone, days: days(true, true), items, next_cursor: String(cursor + 50) });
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
  assert.deepEqual(result.entries[1]?.days, days(false, true));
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
