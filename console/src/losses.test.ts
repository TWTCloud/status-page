import { strict as assert } from "node:assert";
import { test } from "node:test";
import { setLocale } from "./i18n.ts";
import { lossesOf } from "./losses.ts";

test("deleting an organisation names what is lost and leaves out what there is none of", () => {
  setLocale("fr");
  assert.equal(lossesOf({ monitors: 12, pages: 1, members: 4, incidents: 3 }), "Vous perdez 12 moniteurs, 1 page de statut et 3 incidents. Les 4 membres, vous compris, n’auront plus accès.");
  assert.equal(lossesOf({ monitors: 1, pages: 0, members: 1, incidents: 0 }), "Vous perdez 1 moniteur. Vous êtes le seul membre.");
  assert.equal(lossesOf({ monitors: 0, pages: 0, members: 1, incidents: 0 }), "Vous êtes le seul membre.");
  setLocale("en");
  assert.equal(lossesOf({ monitors: 2, pages: 0, members: 2, incidents: 1 }), "You lose 2 monitors and 1 incident. All 2 members, you included, lose access.");
});
