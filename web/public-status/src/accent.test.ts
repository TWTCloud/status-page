import assert from "node:assert/strict";
import test from "node:test";
import { accent, backgrounds, contrast } from "./accent.ts";

test("any colour of the owner is kept, and readable in both themes", () => {
  for (const color of ["#0f766e", "#ffd400", "#000000", "#ffffff", "#777777", "#7a7a7a", "#FF00FF", "#1a0033"]) {
    const look = accent(color)!;
    assert.equal(look["--accent-fill"], color);
    assert.ok(contrast(look["--accent-ink"]!, color) >= 4.5, `${color}: the text of a button`);
    assert.ok(contrast(look["--accent-light"]!, backgrounds.light) >= 4.5, `${color}: a link in the light theme`);
    assert.ok(contrast(look["--accent-dark"]!, backgrounds.dark) >= 4.5, `${color}: a link in the dark theme`);
  }
  assert.equal(accent("#0f3d3a")!["--accent-light"], "#0f3d3a", "a readable colour does not move");
});

test("a page without a usable colour stays black and white", () => {
  for (const color of [undefined, null, "", "teal", "#abc", "#12345g", "#1234567", "url(//example.org)"]) assert.equal(accent(color), null);
});
