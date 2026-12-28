import assert from "node:assert/strict";
import test from "node:test";
import { calendarDate, dateFilter, pageRoute, readArchiveFilter, safeHttpUrl, withQuery } from "./route.ts";

test("the address names the screen, at the root of a host or under a page", () => {
  assert.deepEqual(pageRoute("/"), { scope: "", screen: "summary" });
  assert.deepEqual(pageRoute("/p/example"), { scope: "/p/example", screen: "summary" });
  assert.deepEqual(pageRoute("/p/example/history/"), { scope: "/p/example", screen: "archive" });
  assert.deepEqual(pageRoute("/incidents/outage"), { scope: "", screen: "detail", id: "outage" });
  for (const path of ["/p/Example/", "/p/example/incidents/", "/p/example/incidents/a%2Fb", "/p/example/incidents/a/b", "/elsewhere"]) {
    assert.equal(pageRoute(path).screen, "missing", path);
  }
});

test("a range within one month asks the server for that month", () => {
  assert.deepEqual(dateFilter("2026-11-18", "2026-11-30"), { month: "2026-11", from: "2026-11-18", to: "2026-11-30", cursor: "" });
  assert.equal(dateFilter("2026-10-31", "2026-11-01").month, "");
  assert.equal(dateFilter("2026-11-18", "").month, "");
});

test("the filter of the address is checked, and its cursor kept as it is", () => {
  assert.deepEqual(readArchiveFilter("?month=2026-11&cursor=second%2Bpage%2F%3D%3F"), { month: "2026-11", from: "", to: "", cursor: "second+page/=?" });
  assert.deepEqual(readArchiveFilter("?month=2026-13&from=2026-02-30&to=tomorrow"), { month: "", from: "", to: "", cursor: "" });
  assert.equal(calendarDate("2028-02-29"), "2028-02-29");
  assert.equal(withQuery("incidents.json", { cursor: "a+b", month: "" }), "incidents.json?cursor=a%2Bb");
});

test("a link of the owner leads to a website, without credentials", () => {
  assert.equal(safeHttpUrl("https://example.org/help")?.href, "https://example.org/help");
  for (const value of ["javascript:void(0)", "https://example.org@example.net/", "//example.org", "mailto:a@example.org", null, 7]) {
    assert.equal(safeHttpUrl(value), null, String(value));
  }
});
