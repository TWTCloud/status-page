import { strict as assert } from "node:assert";
import { test } from "node:test";
import { parseRoute } from "./route.ts";

test("the route decodes path segments and keeps the full query string", () => {
  const route = parseRoute("#/members/roles/Équipe%20locale?from=link?source=copy&tab=details");

  assert.equal(route.path, "/members/roles/Équipe%20locale");
  assert.deepEqual(route.segments, ["members", "roles", "Équipe locale"]);
  assert.equal(route.params.get("from"), "link?source=copy");
  assert.equal(route.params.get("tab"), "details");
  assert.equal(route.malformed, undefined);
});

test("an invalid percent escape reaches the missing page without breaking navigation", () => {
  for (const fragment of ["#/%", "#/monitors/%E0%A4%A", "#/account/%FF"]) {
    const route = parseRoute(fragment);

    assert.equal(route.malformed, true);
    assert.deepEqual(route.segments, []);
  }
  assert.deepEqual(parseRoute("#/monitors").segments, ["monitors"]);
});
