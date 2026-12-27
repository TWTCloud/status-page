import assert from "node:assert/strict";
import { test } from "node:test";
import { copyExact } from "./copy.ts";

test("the fallback copy gives the focus back before removing its textarea, so a dialog keeps it", async () => {
  let active: unknown;
  let lost = false;
  const element = () => ({ focus() { active = this; } });
  const buffer = { ...element(), select() {}, remove() { if (active === buffer) lost = true; } };
  const button = { ...element(), parentElement: { append() {} } };
  Object.defineProperty(globalThis, "navigator", { configurable: true, value: {} });
  Object.assign(globalThis, { document: { createElement: () => buffer, execCommand: () => true } });
  button.focus();

  assert.equal(await copyExact("secret", button as unknown as HTMLElement), true);
  assert.equal(lost, false);
  assert.equal(active, button);
});
