import { strict as assert } from "node:assert";
import { test } from "node:test";
import { ApiError, onSignedOut, post, setCsrf } from "./api.ts";
import { describe } from "./errors.ts";

test("only the server ends the session, not a proxy that answers in its place", async (t) => {
  let ended = 0;
  onSignedOut(() => (ended += 1));
  setCsrf("token");
  let answer = new Response("<h1>Sign in to the proxy</h1>", { status: 401, headers: { "Content-Type": "text/html" } });
  t.mock.method(globalThis, "fetch", async () => answer);

  const refused = await post("/app/account/identities/proxy").catch((error: unknown) => error);
  assert.ok(refused instanceof ApiError);
  assert.equal(ended, 0);
  assert.match(describe(refused), /proxy/);

  answer = Response.json({ code: "authentication_required" }, { status: 401 });
  await assert.rejects(post("/api/v1/pages"));
  assert.equal(ended, 1);
});
