import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { runInNewContext } from "node:vm";

const script = readFileSync(new URL("./theme.js", import.meta.url), "utf8");

function visit(storage, { path = "/", page, dark = false } = {}) {
  const context = {
    document: {
      documentElement: { dataset: {} },
      querySelector: () => (page ? { content: page } : null),
    },
    location: { pathname: path },
    matchMedia: () => ({ matches: dark, addEventListener() {} }),
    localStorage: storage,
  };
  context.window = context;
  runInNewContext(script, context);
  return { theme: context.statusTheme, painted: () => context.document.documentElement.dataset.theme };
}

function memory(entries = {}) {
  const values = new Map(Object.entries(entries));
  return { getItem: (key) => values.get(key) ?? null, setItem: (key, value) => values.set(key, value) };
}

test("a forced theme is painted on the next visit before the data arrive", () => {
  const storage = memory();
  const first = visit(storage);
  assert.equal(first.painted(), undefined);
  assert.equal(first.theme.shown(), "light");
  first.theme.receive("dark");
  assert.equal(first.painted(), "dark");
  assert.equal(visit(storage).painted(), "dark");
});

test("each page of a static host keeps its own theme", () => {
  const storage = memory();
  visit(storage, { path: "/p/first/", page: "root" }).theme.receive("dark");
  assert.equal(visit(storage, { path: "/p/first/history", page: "root" }).painted(), "dark");
  assert.equal(visit(storage, { path: "/p/second/", page: "root" }).painted(), undefined);
  assert.equal(visit(storage, { path: "/", page: "root" }).painted(), undefined);
  assert.equal(visit(storage, { path: "/", page: "first" }).painted(), "dark");
});

test("the visitor's choice is remembered and a forced theme ignores it", () => {
  const storage = memory();
  const { theme, painted } = visit(storage, { dark: true });
  theme.receive("auto");
  assert.equal(painted(), undefined);
  theme.toggle();
  assert.equal(painted(), "light");
  assert.equal(visit(storage, { dark: true }).painted(), "light");
  theme.receive("dark");
  assert.equal(painted(), "dark");
  theme.receive("auto");
  assert.equal(painted(), "light");
});

test("blocked storage and unreadable values are ignored", () => {
  const blocked = {
    getItem() { throw new Error("blocked"); },
    setItem() { throw new Error("blocked"); },
  };
  const { theme, painted } = visit(blocked);
  theme.receive("dark");
  assert.equal(painted(), "dark");
  for (const value of ["{", "null", "7", '{"setting":"sepia","choice":"__proto__"}']) {
    assert.equal(visit(memory({ "status-page:theme:": value })).painted(), undefined, value);
  }
});
