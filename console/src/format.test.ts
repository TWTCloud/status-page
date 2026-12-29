import { strict as assert } from "node:assert";
import { test } from "node:test";
import { count, dateTime, duration, percent, setTimeZone, since } from "./format.ts";
import { setLocale } from "./i18n.ts";

test("durations use their largest unit in both languages", () => {
  setLocale("fr");
  assert.equal(duration(45), "45 s");
  assert.equal(duration(3 * 86400), "3 j");
  assert.equal(since(0, 7200), "depuis 2 h");
  setLocale("en");
  assert.equal(duration(3 * 86400), "3 d");
  assert.equal(since(0, 120), "for 2 min");
});

test("numbers and dates follow the account", () => {
  setLocale("fr");
  setTimeZone("Europe/Paris");
  assert.equal(percent(99.987), "99,99 %");
  assert.equal(percent(null), "Aucune mesure");
  assert.equal(count(1, "moniteur", "moniteurs"), "1 moniteur");
  assert.match(dateTime(1_798_106_400), /2026/);
  setLocale("en");
  assert.equal(percent(null), "No measurement");
});
