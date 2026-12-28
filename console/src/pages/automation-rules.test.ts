import assert from "node:assert/strict";
import { test } from "node:test";
import { withRule, type Rules } from "./automation-rules.ts";

const page = { mode: "delayed", delay_seconds: 300, title: null, body_markdown: null } as const;
const rules: Rules = { outage: page, slowdown: page, components: [] };

test("a service keeps only the rules that differ from its page", () => {
  const manual = { mode: "manual", delay_seconds: 300 } as const;
  const both = withRule(withRule(withRule(rules, 7, "outage", manual), 7, "slowdown", manual), 3, "outage", manual);
  assert.deepEqual(both.components.map((item) => item.component_id), [3, 7]);
  const one = withRule(both, 7, "outage", null);
  assert.deepEqual(one.components[1], { component_id: 7, outage: null, slowdown: manual });
  const none = withRule(withRule(one, 7, "slowdown", null), 3, "outage", null);
  assert.deepEqual(none, rules);
});
