import assert from "node:assert/strict";
import test from "node:test";
import { dataSource, pageAsset } from "./source.ts";

test("a page without a data origin reads from its own origin", () => {
  assert.deepEqual(dataSource(undefined, undefined), { origin: "", scope: "", mode: "same-origin" });
  assert.deepEqual(dataSource(undefined, "ignored"), { origin: "", scope: "", mode: "same-origin" });
});

test("a page hosted elsewhere reads from the named data origin", () => {
  for (const [api, page, origin, scope] of [
    ["https://api.status.example.com", undefined, "https://api.status.example.com", ""],
    ["https://api.status.example.com/", "example", "https://api.status.example.com", "/p/example"],
    ["https://api.status.example.com:8443", "a-1", "https://api.status.example.com:8443", "/p/a-1"],
    ["http://127.0.0.1:8787", undefined, "http://127.0.0.1:8787", ""],
    ["http://localhost:8787", undefined, "http://localhost:8787", ""],
    ["http://[::1]:8787", undefined, "http://[::1]:8787", ""],
  ] as [string, string | undefined, string, string][]) {
    assert.deepEqual(dataSource(api, page), { origin, scope, mode: "cors" }, api);
  }
});

test("an unsafe data origin or page name is refused", () => {
  for (const [api, page] of [
    ["", undefined],
    ["status.example.com", undefined],
    ["http://api.status.example.com", undefined],
    ["https://api.status.example.com/v1", undefined],
    ["https://api.status.example.com/?page=example", undefined],
    ["https://api.status.example.com/#top", undefined],
    ["https://reader@api.status.example.com", undefined],
    ["javascript:alert(1)", undefined],
    ["data:text/plain,status", undefined],
    ['https://a"b.example', undefined],
    ["https://x.example,y.example", undefined],
    ["https://a&quot.example", undefined],
    ["https://api.status.example.com", ""],
    ["https://api.status.example.com", "Example"],
    ["https://api.status.example.com", "-example"],
    ["https://api.status.example.com", "example/history"],
  ] as [string, string | undefined][]) {
    assert.equal(dataSource(api, page), null, `${api} ${page}`);
  }
});

test("page images use a legacy shell path or the exact public data origin", () => {
  const origin = "https://api.example.test:8443";
  for (const url of ["/images/logo.svg", origin + "/p/example/branding/logo/123"]) {
    assert.equal(pageAsset(url, origin), url);
  }
  for (const url of [
    null,
    "//api.example.test:8443/logo.png",
    "https://api.example.test/logo.png",
    "https://other.example.test:8443/logo.png",
    "https://api.example.test:8443.example.test/logo.png",
    origin + "//other.example.test/logo.png",
    "data:image/png;base64,",
  ]) {
    assert.equal(pageAsset(url, origin), null, String(url));
  }
});
