import assert from "node:assert/strict";
import test from "node:test";
import { elapsed, formatters } from "./format.ts";
import { strings } from "./i18n.ts";

test("both languages use 24 hours, and midnight is 00:00", () => {
  for (const language of ["en", "fr"] as const) {
    const format = formatters(language);
    assert.equal(format.clock("2026-12-28T00:00:00Z"), "00:00");
    assert.match(format.dateTime("2026-12-27T23:59:00Z"), /23:59$/);
    assert.match(format.dateTime("2026-12-27T23:59:00Z"), /^27 /);
  }
});

test("the age of a message is never less than a minute", () => {
  const { ago } = formatters("en");
  const now = Date.parse("2026-12-28T12:00:00Z");
  assert.equal(ago("2026-12-28T11:59:50Z", now), "1 minute ago");
  assert.equal(ago("2026-12-28T12:00:30Z", now), "1 minute ago", "a visitor's clock may be late");
  assert.equal(ago("2026-12-28T09:10:00Z", now), "3 hours ago");
  assert.equal(ago("2026-12-26T09:10:00Z", now), "2 days ago");
});

test("a duration keeps its two or three useful units", () => {
  assert.equal(elapsed(42, strings.en), "42 s");
  assert.equal(elapsed(5_520, strings.en), "1 h 32 min");
  assert.equal(elapsed(90_000, strings.fr), "1 j 1 h");
});
