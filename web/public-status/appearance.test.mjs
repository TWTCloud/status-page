import assert from "node:assert/strict";
import test from "node:test";
import { appearance, lastDays } from "./appearance.js";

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
