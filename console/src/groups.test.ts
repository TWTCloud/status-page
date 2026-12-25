import { strict as assert } from "node:assert";
import { test } from "node:test";
import { accessLost, nameRefused, outsiders, replacements, roleHolders, withoutRole, type Group } from "./groups.ts";
import { setLocale } from "./i18n.ts";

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

test("a role held only by a group is still in use", () => {
  setLocale("fr");
  assert.equal(roleHolders({ members: 0, invitations: 0, groups: 0 }), undefined);
  assert.equal(roleHolders({ members: 0, invitations: 0, groups: 1 }), "1 groupe");
  assert.equal(roleHolders({ members: 2, invitations: 1, groups: 3 }), "2 membres, 1 invitation et 3 groupes");
});

test("withdrawing a group says what its members lose, and nothing lost when it is empty", () => {
  setLocale("fr");
  const support = { id: 1, name: "Support", role: "editor", members: ["un@example.test", "deux@example.test"] };
  const said = accessLost(support, "Éditeur", "Atelier");
  for (const expected of ["Les 2 membres", "« Éditeur » dans Atelier", "jetons d’API", "administrateur de la plateforme"]) assert.ok(said.includes(expected), said);
  assert.match(accessLost({ ...support, members: [] }, "Éditeur", "Atelier"), /personne ne perd d’accès/);
});
