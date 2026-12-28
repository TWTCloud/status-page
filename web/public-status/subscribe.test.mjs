import assert from "node:assert/strict";
import test from "node:test";
import { strings } from "./i18n.js";
import { serviceChoices, subscriptionLink, subscriptionRequest } from "./subscribe.js";

const token = "Ab_-0123456789xyz";

test("the link of a message names its action", () => {
  assert.deepEqual(subscriptionLink("#subscribe=" + token), { action: "subscribe", token });
  assert.deepEqual(subscriptionLink("#unsubscribe=" + token), { action: "unsubscribe", token });
});

test("any other address asks for nothing", () => {
  for (const hash of ["", "#subscriptions", "#subscribe=", "#subscribe=short", "#leave=" + token,
    "#subscribe=" + token + "/../x", "#subscribe=" + token + "%2F", "#x#subscribe=" + token]) {
    assert.equal(subscriptionLink(hash), null, hash);
  }
});

test("a request names services only when the visitor chose some", () => {
  const choice = { email: " anna@example.net ", components: ["c-api"], everyUpdate: false };
  assert.deepEqual(subscriptionRequest({ ...choice, wholePage: true }), {
    email: "anna@example.net", every_update: false,
  });
  assert.deepEqual(subscriptionRequest({ ...choice, wholePage: false, everyUpdate: true }), {
    email: "anna@example.net", every_update: true, components: ["c-api"],
  });
});

test("services are listed in the order of the page, with their group", () => {
  assert.deepEqual(serviceChoices([
    { id: "c-shop", name: "Shop", position: 2, group: false, group_id: null },
    { id: "g-eu", name: "Europe", position: 0, group: true, group_id: null },
    { id: "c-api", name: "API", position: 1, group: false, group_id: "g-eu" },
  ]), [{ id: "c-api", name: "Europe · API" }, { id: "c-shop", name: "Shop" }]);
});

test("both languages have the same subscription texts", () => {
  const keys = (value) => Object.entries(value).flatMap(([key, entry]) =>
    entry && typeof entry === "object" ? keys(entry).map((inner) => key + "." + inner) : [key]);
  assert.deepEqual(keys(strings.fr.subscription).sort(), keys(strings.en.subscription).sort());
});
