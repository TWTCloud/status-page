import { strict as assert } from "node:assert";
import { test } from "node:test";
import { nameRefused, outsiders, replacements, withoutRole, type Group } from "./groups.ts";

const group: Group = {
  id: 1,
  name: "Astreinte",
  manageable: false,
  members: [{ account_id: 7, email: "sept@example.test", active: true }],
  organisations: [
    { id: 1, name: "Atelier", role: "editor", removable: true },
    { id: 2, name: "Boutique", role: "admin", removable: false },
  ],
  assignable: [
    { id: 1, name: "Atelier", roles: [{ role: "editor" }, { role: "role-4", role_name: "Nuit" }] },
    { id: 3, name: "Chantier", roles: [{ role: "viewer" }] },
  ],
};

test("a name the server would refuse is named before sending", () => {
  for (const [name, refused] of [["Astreinte", false], ["", true], ["  ", true], ["a\tb", true], ["é".repeat(64), false], ["é".repeat(65), true], ["🔧".repeat(64), false], [` ${"a".repeat(64)} `, false]] as const)
    assert.equal(nameRefused(name), refused, JSON.stringify(name));
});

test("a role is given where the group has none, and replaced where it has one", () => {
  assert.deepEqual(withoutRole(group).map(({ id }) => id), [3]);
  assert.deepEqual(replacements(group, 1).map(({ role }) => role), ["editor", "role-4"]);
  assert.deepEqual(replacements(group, 2), []);
});

test("members and pending invitations are not offered", () => {
  const accounts = [{ id: null, email: "invite@example.test" }, { id: 7, email: "sept@example.test" }, { id: 8, email: "huit@example.test" }];
  assert.deepEqual(outsiders(accounts, group).map(({ id }) => id), [8]);
});
