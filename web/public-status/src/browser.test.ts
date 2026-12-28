import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { runInNewContext } from "node:vm";
import { browserSupport, changeBrowser } from "./browser.ts";

test("only HTTPS pages with push support offer notifications, with a Home Screen explanation on iOS", () => {
  const page = { protocol: "https:", embedded: false, worker: true, push: true, ios: false, standalone: false };
  assert.equal(browserSupport(page), "ready");
  assert.equal(browserSupport({ ...page, protocol: "http:" }), null);
  assert.equal(browserSupport({ ...page, embedded: true }), null);
  assert.equal(browserSupport({ ...page, worker: false }), null);
  assert.equal(browserSupport({ ...page, push: false }), null);
  assert.equal(browserSupport({ ...page, push: false, ios: true }), "install");
  assert.equal(browserSupport({ ...page, standalone: true, ios: true }), "ready");
});

test("a refusal is respected without asking again or contacting the server", async () => {
  const old = Object.getOwnPropertyDescriptor(globalThis, "Notification");
  let asked = 0;
  let permission = "default";
  Object.defineProperty(globalThis, "Notification", { configurable: true, value: {
    get permission() { return permission; },
    requestPermission() { asked++; return Promise.resolve(permission = "denied"); },
  } });
  try {
    const offer = { page: "https://example.org/p/status/", install: false, send: async () => { throw new Error("unexpected request"); } };
    assert.equal(await changeBrowser(offer, null, {}), "permission");
    assert.equal(await changeBrowser(offer, null, {}), "permission");
    assert.equal(asked, 1);
  } finally {
    if (old) Object.defineProperty(globalThis, "Notification", old);
    else Reflect.deleteProperty(globalThis, "Notification");
  }
});

test("the worker only shows and replaces notifications, and opens an incident in its scope", async () => {
  const actions = new Map<string, (event: object) => void>();
  const shown: [string, NotificationOptions][] = [];
  const opened: string[] = [];
  const scope = "https://example.org/p/status/";
  runInNewContext(readFileSync(new URL("../push-worker.js", import.meta.url), "utf8"), {
    self: {
      addEventListener: (name: string, callback: (event: object) => void) => actions.set(name, callback),
      registration: { scope, showNotification: async (title: string, options: NotificationOptions) => shown.push([title, options]) },
      clients: { openWindow: async (url: string) => opened.push(url) },
    },
  });
  assert.deepEqual([...actions.keys()], ["push", "notificationclick"]);
  const url = scope + "incidents/i-test";
  for (const title of ["Started", "Resolved"]) {
    actions.get("push")!({ data: { json: () => ({ title, tag: "topic", url }) }, waitUntil() {} });
  }
  assert.deepEqual(shown.map(([title, { tag }]) => [title, tag]), [["Started", "topic"], ["Resolved", "topic"]]);
  let closed = 0;
  for (const data of [url, scope + "incidents/../../other", "https://other.example.org/"]) {
    actions.get("notificationclick")!({ notification: { data, close: () => closed++ }, waitUntil() {} });
  }
  assert.equal(closed, 3);
  assert.deepEqual(opened, [url]);
});
