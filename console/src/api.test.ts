import { strict as assert } from "node:assert";
import { test } from "node:test";
import { post, setCsrf } from "./api.ts";

test("a write sends an empty object by default and nothing at all when the body is null", async (t) => {
  const sent: RequestInit[] = [];
  t.mock.method(globalThis, "fetch", async (_path: string, init: RequestInit) => {
    sent.push(init);
    return new Response(null, { status: 204 });
  });
  setCsrf("token");
  await post("/api/v1/invitations/1/resend", null);
  await post("/api/v1/pages/1/publish");
  assert.equal(sent[0]?.body, undefined);
  assert.equal(new Headers(sent[0]?.headers).has("Content-Type"), false);
  assert.equal(sent[1]?.body, "{}");
});
