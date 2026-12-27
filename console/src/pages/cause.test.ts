import { strict as assert } from "node:assert";
import { test } from "node:test";
import { setLocale } from "../i18n.ts";
import { causeText, type Cause } from "./cause.ts";

/** Every code without a parameter: a missing one does not compile. */
const PLAIN: Record<Exclude<Cause["code"], "http_status" | "other">, true> = {
  timeout: true, name_not_found: true, dns_error: true, dns_no_record: true, connection_refused: true, connection_failed: true, tls: true,
  redirect: true, response_too_large: true, text_missing: true, text_found: true, invalid_json: true, value_mismatch: true, query_too_costly: true, unexpected_reply: true,
  authentication_failed: true, invalid_configuration: true, target_not_allowed: true, ping_unavailable: true, probe_unavailable: true,
  container_missing: true, container_down: true, no_signal: true, reported_down: true, member_down: true, member_pending: true,
  check_failed: true, answered: true,
};

test("each code has its own sentence in both languages", () => {
  const seen = new Set<string>();
  const codes = Object.keys(PLAIN) as (keyof typeof PLAIN)[];
  for (const locale of ["fr", "en"] as const) {
    setLocale(locale);
    for (const code of codes) {
      const words = causeText({ code });
      assert.ok(words, code);
      seen.add(words);
    }
  }
  assert.equal(seen.size, codes.length * 2);
});

test("the HTTP status is part of the sentence", () => {
  setLocale("fr");
  assert.equal(causeText({ code: "http_status", status: 503 }), "Réponse HTTP 503 inattendue");
  setLocale("en");
  assert.equal(causeText({ code: "http_status", status: 503 }), "Unexpected HTTP 503 response");
});

test("a text the server does not know is shown as it is", () => {
  assert.equal(causeText({ code: "other", text: "Disk full" }), "Disk full");
});
