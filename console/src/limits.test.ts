import { strict as assert } from "node:assert";
import { test } from "node:test";
import { setLocale } from "./i18n.ts";
import { quotaProblems, reached, readNetworks, readQuota, typedQuota, usedOf, type Quota } from "./limits.ts";

const NONE: Quota = { max_monitors: null, max_pages: null, max_collectors: null, min_interval_s: null, max_emails_per_day: null };

test("an empty limit is no limit, and zero is one", () => {
  const typed = { ...typedQuota(NONE), max_pages: "0", max_monitors: " 12 " };
  assert.deepEqual(quotaProblems(typed), {});
  assert.deepEqual(readQuota(typed), { ...NONE, max_pages: 0, max_monitors: 12 });
  assert.deepEqual(readQuota(typedQuota(readQuota(typed))), readQuota(typed));
});

test("what the server would refuse is named before sending", () => {
  const typed = { ...typedQuota(NONE), max_monitors: "-1", max_pages: "2.5", max_collectors: "1e3", max_emails_per_day: "99999999999" };
  assert.deepEqual(Object.keys(quotaProblems(typed)).sort(), ["max_collectors", "max_emails_per_day", "max_monitors", "max_pages"]);
  for (const [seconds, refused] of [["19", true], ["20", false], ["86400", false], ["86401", true]] as const)
    assert.equal("min_interval_s" in quotaProblems({ ...typedQuota(NONE), min_interval_s: seconds }), refused, seconds);
});

test("opening sign-up needs every limit", () => {
  assert.equal(Object.keys(quotaProblems(typedQuota(NONE), true)).length, 5);
  assert.deepEqual(quotaProblems(typedQuota({ max_monitors: 10, max_pages: 1, max_collectors: 0, min_interval_s: 60, max_emails_per_day: 50 }), true), {});
});

test("usage is told against its limit", () => {
  setLocale("fr");
  assert.equal(usedOf(3, 10), "3 sur 10");
  assert.equal(usedOf(3, null), "3");
  assert.equal(reached(3, null), false);
  assert.equal(reached(0, 0), false);
  // A limit lowered afterwards leaves more than it allows.
  assert.equal(reached(4, 3), true);
});

test("networks are read one a line or with commas", () => {
  assert.deepEqual(readNetworks(" 198.51.100.0/24\n2001:db8::/32, 203.0.113.9 \n"), ["198.51.100.0/24", "2001:db8::/32", "203.0.113.9"]);
  assert.deepEqual(readNetworks("  \n"), []);
});
