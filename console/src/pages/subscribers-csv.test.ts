import assert from "node:assert/strict";
import test from "node:test";
import { subscribersCsv } from "./subscribers-csv.ts";

const names = new Map([[1, "API"], [2, 'The "shop"']]);
const subscriber = { id: 1, email: "anna@example.net", every_update: false, component_ids: null, created_at: 1_797_242_400 };

test("one line per subscriber, with their choices", () => {
  assert.equal(
    subscribersCsv([subscriber, { ...subscriber, component_ids: [1, 2, 9], every_update: true }], names),
    '"email","services","messages","subscribed_at"\r\n' +
      '"anna@example.net","*","start_end","2026-12-14T10:00:00.000Z"\r\n' +
      '"anna@example.net","API; The ""shop""; 9","every","2026-12-14T10:00:00.000Z"\r\n',
  );
});

test("a spreadsheet does not read an address as a formula", () => {
  for (const email of ["=cmd@example.net", "+1@example.net", "-1@example.net", "@example.net"]) {
    assert.ok(subscribersCsv([{ ...subscriber, email }], names).includes(`\r\n"'${email}"`), email);
  }
});
