import assert from "node:assert/strict";
import test from "node:test";
import { appearance, lastDays, responsePlot, responseSeries } from "./appearance.js";

const defaults = { barStyle: "solid", layout: "legend", theme: "auto", poweredBy: true, githubLink: true };

test("data without appearance settings keep the default look", () => {
  assert.deepEqual(appearance({ id: "p-example" }), defaults);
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
    appearance({ bar_style: "hexagons", layout: "constructor", theme: 7, powered_by: "later", future_setting: "on" }),
    defaults,
  );
});

test("a shorter period covers its own days", () => {
  const day = (uptime_percent) => ({ uptime_percent });
  const series = { id: "api", uptime_percent: 60, days: [day(0), day(null), day(100), day(98)] };
  assert.equal(lastDays(series, 4), series);
  assert.deepEqual(lastDays(series, 3), { id: "api", uptime_percent: 99, days: series.days.slice(1) });
  assert.equal(lastDays({ ...series, days: [day(100), day(null)] }, 1).uptime_percent, null);
});

const chart = {
  hourly_start: 3600,
  daily_start: 86400,
  components: { api: { hourly: Array(168).fill(null), daily: Array(90).fill(null) } },
};

test("only complete response series for the component can be displayed", () => {
  assert.equal(responseSeries(null, "api"), null);
  assert.equal(responseSeries(chart, "web"), null);
  assert.equal(responseSeries(chart, "constructor"), null);
  assert.equal(responseSeries({ ...chart, hourly_start: 3601 }, "api"), null);
  const incomplete = { ...chart, components: { api: { ...chart.components.api, daily: [12] } } };
  assert.equal(responseSeries(incomplete, "api"), null);
  assert.equal(responseSeries(chart, "api").hourly.length, 168);
});

test("the 24-hour chart uses the last 24 hourly buckets and the 90-day chart uses daily buckets", () => {
  const series = responseSeries(chart, "api");
  const hour = responsePlot(series, "24h");
  const week = responsePlot(series, "7d");
  const quarter = responsePlot(series, "90d");
  assert.equal(hour.start, week.start + 144 * hour.step);
  assert.deepEqual([hour.values.length, hour.step, week.values.length, week.step], [24, 3600, 168, 3600]);
  assert.deepEqual([quarter.start, quarter.values.length, quarter.step], [86400, 90, 86400]);
});

test("a missing bucket breaks the line and an entirely missing period has no path", () => {
  const series = responseSeries(chart, "api");
  assert.equal(responsePlot(series, "24h").path, "");
  const plot = responsePlot({ ...series, hourly: [...series.hourly.slice(0, -4), 12, null, 0, 26] }, "24h");
  assert.deepEqual(plot.values.slice(-4), [12, null, 0, 26]);
  assert.equal(plot.max, 26);
  assert.equal(plot.path.match(/M/g).length, 2);
  assert.equal(plot.path.match(/L/g).length, 1);
});
