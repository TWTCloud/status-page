import assert from "node:assert/strict";
import test from "node:test";
import { appearance, lastDays, responseLine, responseSeries, responseValues } from "./appearance.ts";
import type { Day } from "./types.ts";

const defaults = { barStyle: "solid", layout: "legend", theme: "auto", poweredBy: true, githubLink: true };

test("data without appearance settings keep the default look", () => {
  assert.deepEqual(appearance({}), defaults);
});

test("the settings of the public data are used", () => {
  assert.deepEqual(
    appearance({ bar_style: "rounded", layout: "cards", theme: "dark", powered_by: false, github_link: false }),
    { barStyle: "rounded", layout: "cards", theme: "dark", poweredBy: false, githubLink: false },
  );
  assert.equal(appearance({ bar_style: "markers" }).barStyle, "markers");
  assert.equal(appearance({ layout: "list" }).layout, "list");
  assert.equal(appearance({ theme: "light" }).theme, "light");
});

test("a newer server's unknown settings are ignored and unknown values mean the default", () => {
  assert.deepEqual(
    appearance(JSON.parse('{"bar_style":"hexagons","layout":"constructor","theme":7,"powered_by":"later","future_setting":"on"}')),
    defaults,
  );
});

test("a shorter period covers its own days", () => {
  const day = (uptime_percent: number | null): Day => ({ date: "2026-12-11", status: "operational", uptime_percent, downtime_minutes: 0, incidents: [] });
  const series = { id: "api", uptime_percent: 60, days: [day(0), day(null), day(100), day(98)] };
  assert.equal(lastDays(series, 4), series);
  assert.deepEqual(lastDays(series, 3), { id: "api", uptime_percent: 99, days: series.days.slice(1) });
  assert.equal(lastDays({ ...series, days: [day(100), day(null)] }, 1).uptime_percent, null);
});

const none: (number | null)[] = [];
const chart = {
  page_id: "p-example",
  hourly_start: 3600,
  daily_start: 86400,
  components: { api: { hourly: [...none, ...Array(168).fill(null)], daily: [...none, ...Array(90).fill(null)] } },
};
const series = responseSeries(chart, "api")!;

test("only complete response series for the component can be displayed", () => {
  assert.equal(responseSeries(null, "api"), null);
  assert.equal(responseSeries(chart, "web"), null);
  assert.equal(responseSeries(chart, "constructor"), null);
  assert.equal(responseSeries({ ...chart, hourly_start: 3601 }, "api"), null);
  assert.equal(responseSeries({ ...chart, components: { api: { ...chart.components.api, daily: [12] } } }, "api"), null);
  assert.equal(series.hourly.length, 168);
});

test("the 24-hour chart uses the last 24 hourly buckets and the 90-day chart uses daily buckets", () => {
  const [day, week, quarter] = [responseValues(series, "24h"), responseValues(series, "7d"), responseValues(series, "90d")];
  assert.equal(day.start, week.start + 144 * day.step);
  assert.deepEqual([day.values.length, day.step, week.values.length, week.step], [24, 3600, 168, 3600]);
  assert.deepEqual([quarter.start, quarter.values.length, quarter.step], [86400, 90, 86400]);
});

test("a missing bucket breaks the line and an entirely missing period has none", () => {
  const same = (value: number) => value;
  assert.equal(responseLine([null, null], same, same), "");
  const line = responseLine([12, null, 0, 26], same, same);
  assert.equal(line.match(/M/g)?.length, 2);
  assert.equal(line.match(/L/g)?.length, 1);
});
