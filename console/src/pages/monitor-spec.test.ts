import { strict as assert } from "node:assert";
import { test } from "node:test";
import {
  changeType, clearSecret, copyOf, editDraft, inputOf, locationBlock, locationReason, needsSecrets, newDraft, restoreSecret, secretState,
  serverErrors, setText, text, toggleHeader, toRequest, validate, type Draft, type Json,
} from "./monitor-spec.ts";
import { setLocale } from "../i18n.ts";
import { specFields, TYPE_IDS, type TypeId } from "./monitor-types.ts";

const LOCAL = 1;
const set = { set: true };
const credentials = { username: set, password: set };
const verified = { mode: "verified" };
const request = { url: "https://www.example.com/status", method: "GET", accepted_status_codes: ["200-299"], max_redirects: 10, ignore_tls: false };

/** The settings of each type as `GET /api/v1/monitors/{id}` writes them. */
const specs: Record<TypeId, Json | undefined> = {
  http: {
    ...request, method: "POST", query: set, headers: { "X-Api-Key": set }, body: set, basic_auth: credentials, accepted_status_codes: ["200-299", "301"],
    ignore_tls: true, proxy: { scheme: "http", host: "proxy.example.com", port: 3128, auth: credentials },
  },
  keyword: { http: request, check: { keyword: " Sign in ", inverted: false } },
  "json-query": { http: request, check: { path: "$.status", operator: "==", expected: "ok" } },
  dns: { host: "example.com", record_type: "MX", servers: "192.0.2.53, 2001:db8::53", port: 53, conditions: [{ operator: "contains", value: "mail" }] },
  domain: { host: "example.net", manual_expiry: "2030-07-14" },
  port: { host: "192.0.2.20", port: 443, tls: true },
  ping: { host: "192.0.2.1", packet_count: 5 },
  "websocket-upgrade": { url: "wss://live.example.com/ws", subprotocol: "json", authorization: set, query: set },
  push: undefined,
  group: undefined,
  postgres: {
    host: "192.0.2.31", port: 5432, database: "app", tls: { mode: "verified", ca_pem: "-----BEGIN CERTIFICATE-----\nabc\n-----END CERTIFICATE-----\n" },
    read: { relation: "public.status", column: "value", where_equal: { column: "id", value: 1 } }, ...credentials,
  },
  mysql: { host: "192.0.2.31", port: 3306, database: "app", tls: { mode: "plain" } },
  sqlserver: { host: "192.0.2.31", port: 1433, database: "app", tls: verified, ...credentials },
  mongodb: {
    host: "192.0.2.31", port: 27017, database: "app", auth_database: "admin", tls: verified,
    read: { collection: "status", where_equal: { field: "name", value: "api" } }, ...credentials,
  },
  redis: { host: "192.0.2.32", port: 6379, tls: { mode: "plain" }, database: 0 },
  smtp: { host: "smtp.example.com", port: 587, tls: "starttls" },
  "grpc-keyword": {
    address: { host: "api.example.com", port: 443 }, service: "example.v1.Health", method: "Check", tls: verified,
    schema: { format: "descriptor_set", data: "CgA=" }, keyword: "SERVING", inverted: false, request: set, authorization: set,
  },
  mqtt: { host: "mqtt.example.com", port: 8883, tls: verified, subscription: { topic: "site/state", payload: "" }, ...credentials },
  rabbitmq: { host: "mq.example.com", port: 5671, virtual_host: "/", tls: verified, ...credentials },
  "kafka-producer": { bootstrap: [{ host: "192.0.2.40", port: 9093 }], topic: "probe", partition: 0, tls: verified },
  snmp: {
    host: "192.0.2.2", port: 161, version: "v3", oid: "1.3.6.1.2.1.1.3.0", condition: { operator: "gt", value: 100 },
    security: "authPriv", auth_protocol: "sha256", privacy_protocol: "aes128-cfb", security_name: set, auth_passphrase: set, privacy_passphrase: set,
  },
  radius: { host: "192.0.2.5", port: 1812, ...credentials, shared_secret: set },
  "sip-options": { uri: "sip:reception@example.com", host: "192.0.2.8", port: 5060, transport: "udp", statuses: [200, 486] },
  docker: { container: "web-1", url: "http://docker-proxy:2375" },
  "game-server": { host: "192.0.2.12", port: 27015, protocol: "source" },
  "tailscale-ping": { host: "100.100.10.20" },
  globalping: { measurement: "http", target: "https://example.com/", location: "France", token: set },
};

/** As parsed from a response: no object is found twice, unlike in the constants above. */
const fromServer = (value: Json): Json => JSON.parse(JSON.stringify(value)) as Json;

function saved(type: TypeId, extra: Json = {}): Json {
  const spec = specs[type];
  return {
    id: 7, name: "Example", description: "Internal", active: true, location_id: LOCAL, kind: spec ? { type, spec: fromServer(spec) } : { type },
    interval: 60, retry_interval: 30, max_retries: 2, timeout: 20, resend_interval: 0, parent: 3, upside_down: false,
    expiry_notification: true, notifications: [1, 2], tags: ["public"], children: type === "group" ? [4, 5] : [],
    status: "up", unavailable_reason: null, ...extra,
  };
}

/** The body an untouched form sends: `active` and `children` are left to the server. */
function unchanged(server: Json): Json {
  const { active, children, ...rest } = inputOf(server);
  return rest;
}

function open(type: TypeId, extra: Json = {}): Draft {
  const draft = editDraft(saved(type, extra));
  assert.ok(draft);
  return draft;
}

function fill(draft: Draft, values: Record<string, string>): Draft {
  return Object.entries(values).reduce((next, [key, value]) => setText(next, key, value), draft);
}

function fieldOf(draft: Draft, key: string) {
  const field = specFields(draft.type).find((candidate) => candidate.key === key);
  assert.ok(field, key);
  return field;
}

const specOf = (draft: Draft): any => (toRequest(draft)["kind"] as Json)["spec"];

test("saving an untouched monitor changes nothing, whatever its type", () => {
  for (const id of TYPE_IDS) {
    const server = saved(id);
    const draft = editDraft(server);
    assert.ok(draft, id);
    assert.deepEqual(validate(draft), {}, id);
    if (id === "domain") {
      assert.deepEqual(toRequest(draft), {
        kind: server["kind"], name: "Example", description: "Internal", location_id: LOCAL, notifications: [1, 2], tags: ["public"],
      });
    } else {
      assert.deepEqual(toRequest(draft), unchanged(server), id);
    }
  }
});

test("settings the form does not know are sent back", () => {
  const server = saved("port");
  ((server["kind"] as Json)["spec"] as Json)["added_later"] = { kept: true };
  const draft = editDraft(server);
  assert.ok(draft);
  assert.deepEqual(specOf(setText(draft, "host", "192.0.2.21")).added_later, { kept: true });
});

test("description and parent are always sent: leaving them out would erase them", () => {
  const body = toRequest(open("http"));
  assert.equal(body["description"], "Internal");
  assert.equal(body["parent"], 3);
});

test("saved secrets stay saved unless something is typed", () => {
  const draft = fill(open("postgres"), { database: "other" });
  assert.deepEqual(specOf(draft).password, set);
  assert.equal(text(draft, "password"), "");

  const typed = setText(draft, "password", "example-only");
  assert.equal(specOf(typed).password, "example-only");
  assert.deepEqual(specOf(typed).username, set);

  assert.deepEqual(specOf(setText(typed, "password", "")).password, set);
});

test("an erased secret is left out, and can be brought back before saving", () => {
  const draft = open("websocket-upgrade");
  const field = fieldOf(draft, "authorization");
  const erased = clearSecret(draft, field);
  assert.equal(secretState(erased, field), "cleared");
  assert.equal("authorization" in specOf(erased), false);
  assert.deepEqual(specOf(erased).query, set);
  assert.deepEqual(specOf(restoreSecret(erased, field)).authorization, set);
});

test("secrets the server wants as a pair are erased together", () => {
  const draft = open("http");
  const spec = specOf(clearSecret(draft, fieldOf(draft, "basic_user")));
  assert.equal("basic_auth" in spec, false);
  assert.deepEqual(spec.proxy.auth, credentials);
});

test("a required secret cannot be erased", () => {
  const draft = open("radius");
  assert.ok(validate(clearSecret(draft, fieldOf(draft, "shared_secret")))["shared_secret"]);
});

test("saved headers are kept, replaced by name, added and removed", () => {
  const draft = open("http");
  assert.deepEqual(specOf(draft).headers, { "X-Api-Key": set });
  assert.deepEqual(specOf(setText(draft, "headers", "Accept: application/json")).headers, { "X-Api-Key": set, Accept: "application/json" });
  assert.deepEqual(specOf(setText(draft, "headers", "x-api-key: example-only")).headers, { "x-api-key": "example-only" });
  assert.equal("headers" in specOf(toggleHeader(draft, "X-Api-Key")), false);
});

test("clearing a setting removes it", () => {
  const body = toRequest(fill(open("http"), { description: "", parent: "", tags: "", notifications: "" }));
  assert.equal("description" in body, false);
  assert.equal(body["parent"], null);
  assert.deepEqual(body["tags"], []);
  assert.deepEqual(body["notifications"], []);
});

test("removing the proxy removes all of it, SOCKS4 only its credentials", () => {
  const draft = open("http");
  assert.equal("proxy" in specOf(setText(draft, "proxy_scheme", "")), false);
  assert.deepEqual(specOf(setText(draft, "proxy_scheme", "socks4")).proxy, { scheme: "socks4", host: "proxy.example.com", port: 3128 });
});

test("settings that no longer apply are dropped", () => {
  assert.deepEqual(specOf(setText(open("postgres"), "tls_mode", "plain")).tls, { mode: "plain" });

  const spec = specOf(fill(open("snmp"), { version: "v2c", community: "public" }));
  for (const key of ["security", "auth_protocol", "privacy_protocol", "security_name", "auth_passphrase", "privacy_passphrase"])
    assert.equal(key in spec, false, key);
  assert.equal(spec.community, "public");

  const files = specOf(fill(open("grpc-keyword"), { schema_format: "proto_files", proto_files: "{\"health.proto\":\"syntax = \\\"proto3\\\";\"}" }));
  assert.deepEqual(files.schema, { format: "proto_files", files: { "health.proto": "syntax = \"proto3\";" } });
});

test("emptied optional blocks disappear", () => {
  assert.equal("read" in specOf(fill(open("postgres"), { relation: "", column: "", where_column: "", where_value: "" })), false);
  assert.equal("subscription" in specOf(setText(open("mqtt"), "topic", "")), false);
});

test("an untouched timeout follows the frequency, a chosen one is only capped", () => {
  const usual = toRequest(setText(open("http", { timeout: 48, retry_interval: 60 }), "interval", "30"));
  assert.equal(usual["timeout"], 24);
  assert.equal(usual["retry_interval"], 30);

  const chosen = toRequest(setText(open("http"), "interval", "300"));
  assert.equal(chosen["timeout"], 20);
  assert.equal(chosen["retry_interval"], 30);

  assert.ok(validate(setText(open("http"), "timeout", "49"))["timeout"]);
});

/** The least a person types to create each type. */
const filled: Record<TypeId, Record<string, string>> = {
  http: { url: "www.example.com" },
  keyword: { url: "www.example.com", keyword: "Sign in" },
  "json-query": { url: "www.example.com", json_path: "$.status", expected: "\"ok\"" },
  dns: { host: "example.com", servers: "192.0.2.53" },
  domain: { host: "example.net" },
  port: { host: "192.0.2.20" },
  ping: { host: "192.0.2.1" },
  "websocket-upgrade": { websocket_url: "live.example.com/ws" },
  push: { name: "Nightly backup" },
  group: { name: "Public site" },
  postgres: { host: "192.0.2.31", database: "app" },
  mysql: { host: "192.0.2.31", database: "app" },
  sqlserver: { host: "192.0.2.31", database: "app", username: "probe", password: "example-only" },
  mongodb: { host: "192.0.2.31", database: "app", auth_database: "admin", username: "probe", password: "example-only" },
  redis: { host: "192.0.2.32" },
  smtp: { host: "smtp.example.com" },
  "grpc-keyword": { host: "api.example.com", service: "example.v1.Health", grpc_method: "Check", keyword: "SERVING", descriptor_set: "CgA=", request: "{}" },
  mqtt: { host: "mqtt.example.com" },
  rabbitmq: { host: "mq.example.com", username: "probe", password: "example-only" },
  "kafka-producer": { bootstrap: "[{\"host\":\"192.0.2.40\",\"port\":9093}]", topic: "probe", name: "Events" },
  snmp: { host: "192.0.2.2", oid: "1.3.6.1.2.1.1.3.0", condition: "\"router\"", community: "public" },
  radius: { host: "192.0.2.5", username: "probe", password: "example-only", shared_secret: "example-only" },
  "sip-options": { sip_uri: "sip:reception@example.com", host: "192.0.2.8" },
  docker: { container: "web-1" },
  "game-server": { host: "192.0.2.12" },
  "tailscale-ping": { host: "100.100.10.20" },
  globalping: { target: "https://example.com" },
};

test("every type can be created from its essential fields", () => {
  for (const id of TYPE_IDS) {
    const empty = newDraft(id, { local: LOCAL, notifications: [] });
    if (id !== "push" && id !== "group") assert.ok(Object.keys(validate(empty)).length > 0, id);
    const draft = fill(empty, filled[id]);
    assert.deepEqual(validate(draft), {}, id);
    const body = toRequest(draft);
    assert.equal(body["active"], true, id);
    assert.ok(body["name"], id);
    assert.equal("children" in body, id === "group", id);
  }
});

test("a new web monitor takes its name and scheme from the address", () => {
  const body = toRequest(fill(newDraft("http", { local: LOCAL, notifications: [2] }), { url: "www.example.com" }));
  assert.equal(body["name"], "www.example.com");
  assert.deepEqual(body["kind"], { type: "http", spec: { url: "https://www.example.com", method: "GET", accepted_status_codes: ["200-299"], max_redirects: 10 } });
  assert.deepEqual(body["notifications"], [2]);
});

test("a domain monitor uses the built-in location and can add or clear a manual date", () => {
  const draft = newDraft("domain", { local: LOCAL, location: 9, notifications: [2] });
  const entered = fill(draft, { host: "exämple.net", manual_expiry: "2030-07-14" });
  const body = toRequest(entered);
  assert.equal(body["location_id"], LOCAL);
  assert.deepEqual(specOf(entered), { host: "exämple.net", manual_expiry: "2030-07-14" });
  assert.deepEqual(body["notifications"], [2]);
  assert.equal("interval" in body, false);
  assert.equal("parent" in body, false);
  assert.deepEqual(specOf(setText(open("domain"), "manual_expiry", "")), { host: "example.net" });
});

test("the server can ask for confirmation of the registered name", () => {
  const draft = fill(newDraft("domain", { local: LOCAL, notifications: [] }), { host: "example.co.uk" });
  const refused = serverErrors(draft, toRequest(draft), [{ field: "host", code: "confirm_registered_domain" }]);
  assert.ok(refused.fields["confirm_registered_domain"]);
  const confirmed = setText(draft, "confirm_registered_domain", "true");
  assert.equal(specOf(confirmed).confirm_registered_domain, true);
  assert.equal(specOf(setText(confirmed, "host", "another.co.uk")).confirm_registered_domain, undefined);
  const savedConfirmed = open("domain", { kind: { type: "domain", spec: { host: "example.co.uk", confirm_registered_domain: true } } });
  assert.equal(specOf(setText(savedConfirmed, "host", "another.co.uk")).confirm_registered_domain, false);
});

test("a new address with its own query replaces the saved one", () => {
  assert.equal("query" in specOf(setText(open("http"), "url", "https://www.example.com/status?probe=1")), false);
});

test("changing between web types keeps the request and its secrets", () => {
  const draft = fill(changeType(open("http"), "keyword"), { keyword: "Sign in" });
  assert.deepEqual(specOf(draft).http, specs.http);
  assert.deepEqual(toRequest(changeType(draft, "http")), unchanged(saved("http")));
});

test("changing type keeps the chosen location, even one that cannot run the new type", () => {
  const body = toRequest(changeType(fill(open("port", { location_id: 9 }), { location_id: "8" }), "push"));
  assert.equal(body["location_id"], 8);
  assert.deepEqual(body["kind"], { type: "push" });
  assert.equal(body["expiry_notification"], false);
});

test("a kept secret the server refuses is explained on its field", () => {
  const draft = setText(open("postgres"), "host", "192.0.2.99");
  const refusal = serverErrors(draft, toRequest(draft), [{ field: "password", code: "invalid" }, { field: "read", code: "invalid" }]);
  assert.ok(refusal.fields["password"]);
  assert.equal(refusal.other.length, 1);
});

test("a copy has no credential and starts paused", () => {
  const copy = copyOf(saved("http"));
  assert.equal(copy["active"], false);
  assert.deepEqual((copy["kind"] as Json)["spec"], {
    url: request.url, method: "POST", accepted_status_codes: ["200-299", "301"], max_redirects: 10, ignore_tls: true,
    proxy: { scheme: "http", host: "proxy.example.com", port: 3128 },
  });
});

test("types that cannot be saved without credentials cannot be cloned by the server", () => {
  const refused: TypeId[] = ["grpc-keyword", "mongodb", "radius", "rabbitmq", "snmp", "sqlserver"];
  for (const id of TYPE_IDS) assert.equal(needsSecrets(saved(id)), refused.includes(id), id);
});

test("a location is refused for the reason the server gives, by type and transport", () => {
  const unavailable = {
    direct: { push: "location_local_only", redis: "location_unsupported_kind" },
    proxy: { push: "location_local_only", redis: "location_unsupported_kind", http: "location_unsupported_transport" },
  };
  const web = newDraft("http", { local: LOCAL, location: 9, notifications: [] });
  assert.equal(locationBlock(web, unavailable), null);
  assert.equal(locationBlock(setText(web, "proxy_scheme", "http"), unavailable), "location_unsupported_transport");
  assert.equal(locationBlock(changeType(web, "redis"), unavailable), "location_unsupported_kind");
  assert.equal(locationBlock(changeType(web, "push"), unavailable), "location_local_only");
});

test("every reason to refuse a location has its own sentence, in both languages", () => {
  const codes = ["location_local_only", "location_policy", "location_unsupported_kind", "location_unsupported_transport", "location_suspended", "location_invalid_configuration"];
  const sentences = (["fr", "en"] as const).flatMap((language) => {
    setLocale(language);
    return codes.map(locationReason);
  });
  assert.equal(new Set(sentences).size, codes.length * 2);
});

test("a limit of the platform is explained, on its field when it has one", () => {
  setLocale("fr");
  const draft = newDraft("http", { local: LOCAL, notifications: [] });
  const refusal = serverErrors(draft, toRequest(draft), [{ field: "quota", code: "monitors_reached" }, { field: "interval", code: "below_quota" }]);
  assert.deepEqual(refusal.other, ["Cette organisation a atteint sa limite de moniteurs."]);
  assert.deepEqual(refusal.fields, { interval: "Plus court que ce que permet cette plateforme." });
});
