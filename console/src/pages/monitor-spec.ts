/**
 * Turns the monitor form into the body of the API and back.
 *
 * The body starts as a copy of what the server returned, and only what was typed is written into it:
 * settings the form does not show normally go back unchanged. Secrets are read as `{"set": true}`; that marker
 * keeps the value, a string replaces it, and an absent setting erases it.
 */
import { quotaRefusal } from "../errors.ts";
import { t } from "../i18n.ts";
import { commonFields, HTTP_TYPES, isTypeId, monitorType, specFields, type Field, type TypeId } from "./monitor-types.ts";

export type Json = Record<string, unknown>;

export interface Draft {
  /** A new monitor, as opposed to the change of a saved one. */
  creating: boolean;
  /** The monitor the form started from. */
  source: Json;
  /** The copy being edited: `source`, adapted when the type changes. */
  base: Json;
  type: TypeId;
  /** What was typed, by field key. Untouched fields are not here. */
  texts: Record<string, string>;
  /** Saved secrets to erase. */
  cleared: string[];
  /** Saved headers to drop. */
  removedHeaders: string[];
}

/** Everything `POST` and `PUT /api/v1/monitors` accept. Anything else is refused. */
const INPUT_KEYS = [
  "name", "description", "active", "location_id", "kind", "interval", "retry_interval", "max_retries", "timeout",
  "resend_interval", "parent", "upside_down", "expiry_notification", "notifications", "tags", "children",
] as const;

const isObject = (value: unknown): value is Json => typeof value === "object" && value !== null && !Array.isArray(value);
const isMarker = (value: unknown): boolean => isObject(value) && value["set"] === true;
const holdsSecret = (value: unknown): boolean => isMarker(value) || (isObject(value) && Object.values(value).some(holdsSecret));

function valueAt(target: unknown, path: string[]): unknown {
  return path.reduce<unknown>((value, key) => (isObject(value) ? value[key] : undefined), target);
}

function writeAt(target: Json, path: string[], value: unknown): void {
  let node = target;
  for (const key of path.slice(0, -1)) {
    const next = node[key];
    const child: Json = isObject(next) ? next : {};
    node[key] = child;
    node = child;
  }
  node[path[path.length - 1] as string] = value;
}

/** Removes a setting, then the optional objects it leaves empty below `kind.spec`. */
function eraseAt(target: Json, path: string[]): void {
  const holder = valueAt(target, path.slice(0, -1));
  if (!isObject(holder)) return;
  delete holder[path[path.length - 1] as string];
  if (path.length > 3 && Object.keys(holder).length === 0) eraseAt(target, path.slice(0, -1));
}

export function inputOf(server: Json): Json {
  return Object.fromEntries(INPUT_KEYS.filter((key) => server[key] !== undefined).map((key) => [key, structuredClone(server[key])]));
}

function typeOf(server: Json): TypeId | null {
  const type = valueAt(server, ["kind", "type"]);
  return isTypeId(type) ? type : null;
}

const allFields = (type: TypeId): Field[] => [...commonFields(), ...specFields(type)];
const fieldOf = (type: TypeId, key: string): Field | undefined => allFields(type).find((field) => field.key === key);

/* --------------------------------------------------------------------- Drafts */

const draftOf = (source: Json, type: TypeId, creating: boolean): Draft => ({
  creating, source, base: structuredClone(source), type, texts: {}, cleared: [], removedHeaders: [],
});

function newKind(type: TypeId): Json {
  const root: Json = { kind: { type } };
  if (type !== "push" && type !== "group") {
    writeAt(root, ["kind", "spec"], {});
    const fields = specFields(type);
    const shown = (field: Field): boolean => {
      if (!field.when) return true;
      const [key, values] = field.when;
      const controller = fields.find((other) => other.key === key);
      return controller !== undefined && shown(controller) && values.includes(String(controller.initial ?? ""));
    };
    for (const field of fields) if (field.initial !== undefined && shown(field)) writeAt(root, field.path, structuredClone(field.initial));
  }
  return root["kind"] as Json;
}

export function newDraft(type: TypeId, { local, location, notifications }: { local: number; location?: number | undefined; notifications: number[] }): Draft {
  const source: Json = {
    name: "", description: null, active: true, location_id: type === "domain" ? local : location ?? local, kind: newKind(type),
    interval: 60, retry_interval: 60, max_retries: 0, timeout: 48, resend_interval: 0, parent: null, upside_down: false,
    expiry_notification: monitorType(type).certificate === true, notifications, tags: [], children: [],
  };
  return draftOf(source, type, true);
}

/** `null` for a type this console does not know: saving it would lose its settings. */
export function editDraft(server: Json): Draft | null {
  const type = typeOf(server);
  return type ? draftOf(inputOf(server), type, false) : null;
}

function forgetSecrets(node: Json): void {
  for (const [key, value] of Object.entries(node)) {
    // What `clone_configuration` drops on the server.
    if (isMarker(value) || key === "headers" || key === "basic_auth" || key === "auth") delete node[key];
    else if (isObject(value)) forgetSecrets(value);
  }
}

/** A paused copy without any credential, for the types the clone route cannot copy. */
export function copyOf(server: Json): Json {
  const copy = inputOf(server);
  const settings = valueAt(copy, ["kind", "spec"]);
  if (isObject(settings)) forgetSecrets(settings);
  return { ...copy, name: `${String(copy["name"] ?? "")} · ${t("Copie", "Copy")}`, active: false, children: [] };
}

export function copyDraft(server: Json): Draft | null {
  const type = typeOf(server);
  return type ? draftOf(copyOf(server), type, true) : null;
}

export const hasSecrets = (server: Json): boolean => holdsSecret(valueAt(server, ["kind", "spec"]));

/** The server validates a copy before saving it: without these secrets it refuses to make one. */
export function needsSecrets(server: Json): boolean {
  const draft = copyDraft(server);
  if (!draft) return false;
  const errors = validate(draft);
  return specFields(draft.type).some((field) => field.codec === "secret" && errors[field.key] !== undefined);
}

/* ------------------------------------------------------- What the form shows */

function display(field: Field, value: unknown): string {
  if (field.codec === "secret" || field.codec === "headers") return "";
  if (field.codec === "boolean") return String(value === true);
  if (value === undefined) return "";
  switch (field.codec) {
    case "json":
    case "scalar":
    case "condition":
    case "statuses":
    case "bootstrap":
      return JSON.stringify(value);
    case "files":
      return JSON.stringify(value, null, 2);
    case "codes":
    case "tags":
      return Array.isArray(value) ? value.join(", ") : "";
    case "ids":
      return Array.isArray(value) ? value.join(",") : "";
    case "conditions":
      return Array.isArray(value) ? (value as { operator: string; value: string }[]).map((condition) => `${condition.operator} ${condition.value}`).join("\n") : "";
    default:
      return value === null ? "" : String(value);
  }
}

export function visible(draft: Draft, field: Field): boolean {
  if (!field.when) return true;
  const [key, values] = field.when;
  const controller = fieldOf(draft.type, key);
  return controller !== undefined && visible(draft, controller) && values.includes(text(draft, key));
}

function controllerTouched(draft: Draft, field: Field): boolean {
  if (!field.when) return false;
  const controller = fieldOf(draft.type, field.when[0]);
  return controller !== undefined && (draft.texts[controller.key] !== undefined || controllerTouched(draft, controller));
}

function initialText(draft: Draft, field: Field): string {
  let value = valueAt(draft.base, field.path);
  if (value === undefined && (draft.creating || controllerTouched(draft, field))) value = field.initial;
  return display(field, value);
}

export const timeoutLimit = (interval: number): number => Math.floor((interval * 4) / 5);
const usualTimeout = (interval: number): number => Math.min(48, timeoutLimit(interval));

/** An untouched timeout follows the frequency: the usual one stays usual, another one is only capped. */
function followedTimeout(draft: Draft, next: number): string {
  const before = Number(draft.base["interval"]);
  const current = Number(draft.base["timeout"]);
  if (!Number.isInteger(next) || next < 20) return String(current);
  return String(current === usualTimeout(before) ? usualTimeout(next) : Math.min(current, timeoutLimit(next)));
}

/** Timing that was left alone moves with the frequency. A separate wait between attempts does not. */
function follows(draft: Draft, key: string): boolean {
  if (draft.texts["interval"] === undefined || draft.texts[key] !== undefined) return false;
  return key === "timeout" || (key === "retry_interval" && draft.base["retry_interval"] === draft.base["interval"]);
}

/** The content of an input. A secret shows only what is being typed. */
export function text(draft: Draft, key: string): string {
  const typed = draft.texts[key];
  if (typed !== undefined) return typed;
  const field = fieldOf(draft.type, key);
  if (!field) return "";
  if (!follows(draft, key)) return initialText(draft, field);
  const interval = draft.texts["interval"] as string;
  if (key === "timeout") return followedTimeout(draft, Number(interval));
  return /^\d+$/.test(interval) ? interval : initialText(draft, field);
}

export function setText(draft: Draft, key: string, value: string): Draft {
  const texts = { ...draft.texts };
  delete texts[key];
  // Typing what the field would show anyway is no change.
  if (value !== text({ ...draft, texts }, key)) texts[key] = value;
  if (draft.type === "domain" && key === "host" && value !== text(draft, key)) {
    delete texts["confirm_registered_domain"];
    if (texts["host"] !== undefined && text({ ...draft, texts }, "confirm_registered_domain") === "true")
      texts["confirm_registered_domain"] = "false";
  }
  return { ...draft, texts, cleared: draft.cleared.filter((other) => other !== key) };
}

export type SecretState = "typed" | "saved" | "cleared" | "empty";

export function secretState(draft: Draft, field: Field): SecretState {
  if (draft.texts[field.key]) return "typed";
  if (!isMarker(valueAt(draft.base, field.path))) return "empty";
  return draft.cleared.includes(field.key) ? "cleared" : "saved";
}

export function clearSecret(draft: Draft, field: Field): Draft {
  const keys = [field.key, ...(field.clearsWith ?? [])];
  const texts = Object.fromEntries(Object.entries(draft.texts).filter(([key]) => !keys.includes(key)));
  return { ...draft, texts, cleared: [...new Set([...draft.cleared, ...keys])] };
}

export function restoreSecret(draft: Draft, field: Field): Draft {
  const keys = [field.key, ...(field.clearsWith ?? [])];
  return { ...draft, cleared: draft.cleared.filter((key) => !keys.includes(key)) };
}

export function savedHeaders(draft: Draft, field: Field): { name: string; removed: boolean }[] {
  const saved = valueAt(draft.base, field.path);
  return isObject(saved) ? Object.keys(saved).map((name) => ({ name, removed: draft.removedHeaders.includes(name) })) : [];
}

export function toggleHeader(draft: Draft, name: string): Draft {
  const removedHeaders = draft.removedHeaders.includes(name) ? draft.removedHeaders.filter((other) => other !== name) : [...draft.removedHeaders, name];
  return { ...draft, removedHeaders };
}

export function changeType(draft: Draft, type: TypeId): Draft {
  const before = typeOf(draft.source);
  const base = structuredClone(draft.source);
  if (type !== before) {
    const kind = newKind(type);
    if (before && HTTP_TYPES.includes(before) && HTTP_TYPES.includes(type)) {
      const request = structuredClone(valueAt(draft.source, before === "http" ? ["kind", "spec"] : ["kind", "spec", "http"]));
      writeAt(kind, type === "http" ? ["spec"] : ["spec", "http"], request);
    }
    base["kind"] = kind;
    if (!monitorType(type).certificate) base["expiry_notification"] = false;
  }
  const carried = HTTP_TYPES.includes(type) && HTTP_TYPES.includes(draft.type);
  const common = new Set(commonFields().map((field) => field.key));
  const own = new Set(specFields(type).map((field) => field.key));
  // What the new type cannot have must not survive as typed text.
  const refused = monitorType(type).certificate ? [] : ["expiry_notification"];
  const kept = (key: string) => (common.has(key) && !refused.includes(key)) || (carried && own.has(key));
  return {
    ...draft,
    type,
    base,
    texts: Object.fromEntries(Object.entries(draft.texts).filter(([key]) => kept(key))),
    cleared: draft.cleared.filter(kept),
    removedHeaders: carried ? draft.removedHeaders : [],
  };
}

export const isDirty = (draft: Draft): boolean =>
  Object.keys(draft.texts).length > 0 || draft.cleared.length > 0 || draft.removedHeaders.length > 0 || draft.type !== typeOf(draft.source);

/* ----------------------------------------------------------------- To the API */

const list = (value: string): string[] => value.split(",").map((item) => item.trim()).filter(Boolean);

export function withScheme(address: string, scheme: string): string {
  const value = address.trim();
  return /^[a-z][a-z0-9+.-]*:\/\//i.test(value) ? value : `${scheme}://${value}`;
}

function parseJson(value: string): unknown {
  try {
    return JSON.parse(value) as unknown;
  } catch {
    return undefined;
  }
}

function conditionLines(value: string): { operator: string; value: string }[] | null {
  const conditions: { operator: string; value: string }[] = [];
  for (const line of value.split("\n").map((entry) => entry.trim()).filter(Boolean)) {
    const match = /^(==|contains) (.*)$/.exec(line);
    if (!match) return null;
    conditions.push({ operator: match[1] as string, value: (match[2] as string).trimStart() });
  }
  return conditions;
}

function headerLines(value: string): [string, string][] | null {
  const headers: [string, string][] = [];
  const seen = new Set<string>();
  for (const line of value.split("\n").filter((entry) => entry.trim())) {
    const colon = line.indexOf(":");
    const name = line.slice(0, colon).trim();
    if (colon < 0 || !/^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/.test(name) || seen.has(name.toLowerCase())) return null;
    seen.add(name.toLowerCase());
    headers.push([name, line.slice(colon + 1).trim()]);
  }
  return headers;
}

/** `undefined` leaves the setting out of the body. */
function parse(field: Field, typed: string): unknown {
  const trimmed = typed.trim();
  switch (field.codec) {
    case "boolean":
      return typed === "true";
    case "integer":
      return trimmed === "" ? undefined : Number(trimmed);
    case "optional-id":
      return trimmed === "" ? null : Number(trimmed);
    case "url":
      return trimmed === "" ? undefined : withScheme(trimmed, "https");
    case "websocket":
      return trimmed === "" ? undefined : withScheme(trimmed, "wss");
    case "json":
    case "scalar":
    case "condition":
    case "statuses":
    case "bootstrap":
    case "files":
      return parseJson(trimmed);
    case "codes":
    case "tags":
      return list(typed);
    case "ids":
      return list(typed).map(Number);
    case "ips":
      return trimmed === "" ? undefined : list(typed).join(", ");
    case "conditions":
      return conditionLines(typed) ?? [];
    case "base64":
      return trimmed === "" ? undefined : typed.replace(/\s/g, "");
    default: {
      const value = field.raw ? typed : trimmed;
      return value === "" ? undefined : value;
    }
  }
}

function writeHeaders(draft: Draft, field: Field, body: Json): void {
  const typed = draft.texts[field.key] ?? "";
  if (!typed.trim() && draft.removedHeaders.length === 0) return;
  const added = headerLines(typed) ?? [];
  const replaced = new Set(added.map(([name]) => name.toLowerCase()));
  const saved = valueAt(body, field.path);
  const kept = Object.entries(isObject(saved) ? saved : {}).filter(([name]) => !draft.removedHeaders.includes(name) && !replaced.has(name.toLowerCase()));
  const headers = Object.fromEntries<unknown>([...kept, ...added]);
  if (Object.keys(headers).length > 0) writeAt(body, field.path, headers);
  else eraseAt(body, field.path);
}

/** The name a monitor takes from its address when none is typed. */
export function addressName(draft: Draft): string {
  for (const key of ["url", "websocket_url", "host", "sip_uri", "container", "target"]) {
    if (!fieldOf(draft.type, key)) continue;
    const address = text(draft, key).trim().replace(/^[a-z][a-z0-9+.-]*:\/\//i, "").replace(/^sips?:/i, "");
    return address.split(/[/?#]/)[0] ?? "";
  }
  return "";
}

export function toRequest(draft: Draft): Json {
  const body = structuredClone(draft.base);
  for (const field of allFields(draft.type)) {
    if (!visible(draft, field)) {
      // Only a change of the deciding setting removes what it hides.
      if (controllerTouched(draft, field)) eraseAt(body, field.path);
      continue;
    }
    if (field.codec === "secret") {
      const typed = draft.texts[field.key];
      if (typed) writeAt(body, field.path, typed);
      else if (draft.cleared.includes(field.key)) eraseAt(body, field.path);
      continue;
    }
    if (field.codec === "headers") {
      writeHeaders(draft, field, body);
      continue;
    }
    if (draft.texts[field.key] !== undefined || follows(draft, field.key)) {
      const value = parse(field, text(draft, field.key));
      if (value === undefined) eraseAt(body, field.path);
      else writeAt(body, field.path, value);
    } else if (field.initial !== undefined && valueAt(body, field.path) === undefined && (draft.creating || controllerTouched(draft, field))) {
      writeAt(body, field.path, structuredClone(field.initial));
    }
  }

  // An address typed with its own query replaces the saved one, which the server would otherwise refuse.
  for (const key of ["url", "websocket_url"]) {
    const field = fieldOf(draft.type, key);
    if (field && draft.texts[key]?.includes("?") && !draft.texts["query"]) eraseAt(body, [...field.path.slice(0, -1), "query"]);
  }
  // A subscription may expect an empty message; without a topic nor a message there is none.
  const payload = ["kind", "spec", "subscription", "payload"];
  const subscribed = valueAt(body, ["kind", "spec", "subscription", "topic"]) !== undefined;
  if (subscribed && valueAt(body, payload) === undefined) writeAt(body, payload, "");
  if (!subscribed && valueAt(body, payload) === "") eraseAt(body, payload);

  if (!String(body["name"] ?? "").trim()) body["name"] = addressName(draft);
  if (!body["location_id"]) delete body["location_id"];
  // Absent, the server keeps them: sending them back would undo a pause or a move made meanwhile.
  if (!draft.creating && draft.texts["active"] === undefined) delete body["active"];
  if (draft.type !== "group" || (!draft.creating && draft.texts["children"] === undefined)) delete body["children"];
  if (draft.type === "domain") {
    for (const field of ["interval", "retry_interval", "max_retries", "timeout", "resend_interval", "parent", "upside_down", "expiry_notification"])
      delete body[field];
  }
  return body;
}

/* ----------------------------------------------------------------- Validation */

const invalidJson = () => t("JSON invalide. Un texte s’écrit entre guillemets droits.", "Invalid JSON. A text goes between straight double quotes.");
const singleValue = () => t("Une seule valeur : texte, nombre, true, false ou null.", "A single value: text, number, true, false or null.");

function webAddress(value: string, scheme: string, protocols: string[]): boolean {
  if (/^[/\\]|\s|#/.test(value)) return false;
  try {
    const url = new URL(withScheme(value, scheme));
    return protocols.includes(url.protocol) && url.hostname !== "" && url.username === "" && url.password === "";
  } catch {
    return false;
  }
}

function isIp(address: string): boolean {
  if (/^((25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)$/.test(address)) return true;
  if (!address.includes(":")) return false;
  try {
    new URL(`http://[${address}]`);
    return true;
  } catch {
    return false;
  }
}

function isStatusRange(code: string): boolean {
  const match = /^([1-5]\d\d)(?:-([1-5]\d\d))?$/.exec(code);
  return match !== null && (match[2] === undefined || Number(match[1]) <= Number(match[2]));
}

function isEndpoint(value: unknown): boolean {
  if (!isObject(value) || Object.keys(value).length !== 2) return false;
  const { host, port } = value;
  return typeof host === "string" && host !== "" && typeof port === "number" && Number.isInteger(port) && port >= 1 && port <= 65535;
}

/** What would make the server unable to read the body, or surely refuse it. */
function check(draft: Draft, field: Field, typed: string): string | undefined {
  const value = typed.trim();
  switch (field.codec) {
    case "host":
      return /[\s/%]/.test(value) ? t(`Une adresse ne contient ni espace ni « / ». Exemple : ${field.example ?? "example.com"}`, `An address has no space and no “/”. Example: ${field.example ?? "example.com"}`) : undefined;
    case "integer": {
      if (!/^\d+$/.test(value)) return t("Un nombre entier.", "A whole number.");
      const number = Number(value);
      const min = field.min ?? 0;
      if (field.max !== undefined) return number < min || number > field.max ? t(`Entre ${min} et ${field.max}.`, `Between ${min} and ${field.max}.`) : undefined;
      return number < min ? t(`Au moins ${min}.`, `At least ${min}.`) : undefined;
    }
    case "url":
      return webAddress(value, "https", ["http:", "https:"]) ? undefined : t("Une adresse comme https://www.example.com, sans identifiant ni « # ».", "An address such as https://www.example.com, without credentials or “#”.");
    case "websocket":
      return webAddress(value, "wss", ["ws:", "wss:"]) ? undefined : t("Une adresse comme wss://live.example.com/ws, sans identifiant ni « # ».", "An address such as wss://live.example.com/ws, without credentials or “#”.");
    case "sip":
      return /^sips?:[^\s?#]+$/i.test(value) ? undefined : t("Une URI comme sip:reception@example.com.", "A URI such as sip:reception@example.com.");
    case "json":
      return parseJson(value) === undefined ? invalidJson() : undefined;
    case "scalar": {
      const parsed = parseJson(value);
      if (parsed === undefined) return invalidJson();
      return typeof parsed === "object" && parsed !== null ? singleValue() : undefined;
    }
    case "condition": {
      const parsed = parseJson(value);
      if (parsed === undefined) return invalidJson();
      const operator = text(draft, "condition_operator");
      if (operator === "contains") return typeof parsed === "string" && parsed !== "" ? undefined : t("Un texte entre guillemets droits.", "A text between straight double quotes.");
      if (operator === "equals") return typeof parsed === "object" && parsed !== null ? singleValue() : undefined;
      return typeof parsed === "number" ? undefined : t("Un nombre.", "A number.");
    }
    case "codes": {
      const codes = list(value);
      return codes.length > 0 && codes.every(isStatusRange) ? undefined : t("Des codes comme 200-299 ou 301, séparés par des virgules.", "Codes such as 200-299 or 301, separated by commas.");
    }
    case "statuses": {
      const parsed = parseJson(value);
      const valid = Array.isArray(parsed) && parsed.length > 0 && parsed.length <= 64 && parsed.every((code) => Number.isInteger(code) && code >= 200 && code <= 699);
      return valid ? undefined : t("Une liste de codes entre 200 et 699, comme [200].", "A list of codes between 200 and 699, such as [200].");
    }
    case "bootstrap": {
      const parsed = parseJson(value);
      const valid = Array.isArray(parsed) && parsed.length > 0 && parsed.length <= 16 && parsed.every(isEndpoint);
      return valid ? undefined : t("De 1 à 16 serveurs, chacun avec « host » et « port ».", "1 to 16 servers, each with “host” and “port”.");
    }
    case "files": {
      const parsed = parseJson(value);
      const entries = isObject(parsed) ? Object.entries(parsed) : [];
      const valid = entries.length > 0 && entries.length <= 32 && entries.every(([name, content]) => name.endsWith(".proto") && typeof content === "string");
      return valid ? undefined : t("Un objet JSON de 1 à 32 fichiers .proto.", "A JSON object of 1 to 32 .proto files.");
    }
    case "ips": {
      const addresses = list(value);
      return addresses.length > 0 && addresses.every(isIp) ? undefined : t("Des adresses IP, séparées par des virgules. Exemple : 192.0.2.53", "IP addresses, separated by commas. Example: 192.0.2.53");
    }
    case "conditions":
      return conditionLines(typed) ? undefined : t("Chaque ligne commence par == ou contains, puis la réponse.", "Each line starts with == or contains, then the answer.");
    case "headers":
      return headerLines(typed) ? undefined : t("Un en-tête par ligne, sous la forme « Nom: valeur », sans doublon.", "One header per line, as “Name: value”, without duplicates.");
    case "base64": {
      const data = typed.replace(/\s/g, "");
      return data.length % 4 === 0 && /^[A-Za-z0-9+/]+={0,2}$/.test(data) ? undefined : t("Du texte en base64.", "Base64 text.");
    }
    case "tags": {
      const tags = list(value);
      return tags.length <= 32 && tags.every((tag) => tag.length <= 100) ? undefined : t("32 étiquettes au plus, de 100 caractères au plus.", "At most 32 tags, of at most 100 characters.");
    }
    case "secret":
      if (field.json && parseJson(value) === undefined) return invalidJson();
      if (field.min !== undefined && typed.length < field.min) return t(`Au moins ${field.min} caractères.`, `At least ${field.min} characters.`);
      if (field.key === "basic_user" && typed.includes(":")) return t("Pas de « : » dans l’identifiant HTTP.", "No “:” in the HTTP user name.");
      return undefined;
    default:
      return undefined;
  }
}

function filled(draft: Draft, field: Field): boolean {
  if (field.codec === "secret") {
    const state = secretState(draft, field);
    return state === "typed" || state === "saved";
  }
  const value = text(draft, field.key);
  return (field.raw ? value : value.trim()) !== "";
}

const requiredMessage = (field: Field) =>
  field.example ? t(`À remplir. Exemple : ${field.example}`, `Required. Example: ${field.example}`) : t("À remplir.", "Required.");

/** Errors by field key. Saved values were accepted by the server: only their presence is checked again. */
export function validate(draft: Draft): Record<string, string> {
  const errors: Record<string, string> = {};
  const fields = allFields(draft.type);
  for (const field of fields) {
    if (!visible(draft, field)) continue;
    const wanted =
      field.required ||
      (field.together ?? []).some((key) => {
        const other = fields.find((candidate) => candidate.key === key);
        return other !== undefined && visible(draft, other) && filled(draft, other);
      });
    if (!filled(draft, field)) {
      if (wanted) errors[field.key] = requiredMessage(field);
      continue;
    }
    // A new operator changes what the SNMP value may be.
    const touched = draft.texts[field.key] !== undefined || (field.codec === "condition" && draft.texts["condition_operator"] !== undefined);
    const problem = touched ? check(draft, field, text(draft, field.key)) : undefined;
    if (problem) errors[field.key] = problem;
  }
  const limit = timeoutLimit(Number(text(draft, "interval")));
  if (!errors["interval"] && !errors["timeout"] && Number(text(draft, "timeout")) > limit)
    errors["timeout"] = t(`Au plus ${limit} s : les quatre cinquièmes de la fréquence.`, `At most ${limit} s: four fifths of the frequency.`);
  // Without an address the name it gives is missing too: one error is enough.
  if (Object.keys(errors).length === 0 && !text(draft, "name").trim() && !addressName(draft))
    errors["name"] = t("Donnez un nom à ce moniteur.", "Give this monitor a name.");
  return errors;
}

/* ------------------------------------------------------------------ Locations */

const usesProxy = (draft: Draft): boolean => fieldOf(draft.type, "proxy_scheme") !== undefined && text(draft, "proxy_scheme") !== "";

/** Why a location cannot run a monitor, by type, as `GET /api/v1/collectors` says it. A type it can run is left out. */
export interface Unavailable {
  direct: Partial<Record<TypeId, string>>;
  proxy: Partial<Record<TypeId, string>>;
}

export const locationBlock = (draft: Draft, unavailable: Unavailable): string | null =>
  unavailable[usesProxy(draft) ? "proxy" : "direct"][draft.type] ?? null;

export function locationReason(code: string): string {
  switch (code) {
    case "location_local_only":
      return t("Les moniteurs Push et les groupes nécessitent le collecteur local.", "Push monitors and groups need the local collector.");
    case "location_policy":
      return t("Cet emplacement n’autorise pas ce type de moniteur ou de transport.", "This location does not allow this monitor type or transport.");
    case "location_suspended":
      return t("Ce collecteur est suspendu.", "This collector is suspended.");
    case "location_unsupported_kind":
      return t("Le collecteur ne prend pas en charge ce type de moniteur.", "The collector does not support this monitor type.");
    case "location_unsupported_transport":
      return t("Le collecteur ne prend pas en charge ce transport.", "The collector does not support this transport.");
    default:
      return t("Le collecteur ne peut pas exécuter cette configuration.", "The collector cannot run this configuration.");
  }
}

/* -------------------------------------------------------------- Server errors */

export function serverMessage(field: string, code: string): string {
  if (code.startsWith("location_")) return locationReason(code);
  const quota = field === "quota" ? quotaRefusal(code) : undefined;
  if (quota) return quota;
  if (code === "below_quota") return t("Plus court que ce que permet cette plateforme.", "Shorter than this platform allows.");
  if (field === "name") return t("Ce nom est déjà pris ou refusé.", "This name is already taken or refused.");
  if (field === "kind") return t("Ce groupe contient encore des moniteurs : videz-le avant de changer de type.", "This group still has monitors: empty it before changing its type.");
  return t("Valeur refusée par le serveur.", "Value refused by the server.");
}

export interface Refusal {
  /** By field key. */
  fields: Record<string, string>;
  /** What no field of the form stands for. */
  other: string[];
}

export function serverErrors(draft: Draft, body: Json, errors: { field: string; code: string }[]): Refusal {
  const refusal: Refusal = { fields: {}, other: [] };
  const shown = allFields(draft.type).filter((field) => visible(draft, field));
  for (const { field, code } of errors) {
    if (draft.type === "domain" && field === "host" && code === "confirm_registered_domain") {
      refusal.fields["confirm_registered_domain"] = t("Vérifiez le nom de domaine, puis confirmez-le.", "Check the domain name, then confirm it.");
      continue;
    }
    const targets = shown.filter((candidate) => (candidate.server ?? candidate.key) === field);
    const first = targets[0];
    if (!first) {
      const message = serverMessage(field, code);
      refusal.other.push(field === "kind" || field === "quota" ? message : t(`${field} : ${message}`, `${field}: ${message}`));
      continue;
    }
    // The server refuses a marker when the secret belongs to another target than the one sent.
    const kept = targets.some((target) => (target.codec === "secret" || target.codec === "headers") && holdsSecret(valueAt(body, target.path)));
    if (draft.type === "domain" && field === "host") refusal.fields[first.key] = t("Saisissez le nom de domaine enregistré.", "Enter the registered domain name.");
    else if (draft.type === "domain" && field === "manual_expiry") refusal.fields[first.key] = t("Saisissez une date valide.", "Enter a valid date.");
    else if (!kept) refusal.fields[first.key] = serverMessage(field, code);
    else if (first.codec === "headers")
      refusal.fields[first.key] = t("Les en-têtes enregistrés ne peuvent pas être conservés, par exemple parce que la cible a changé : retirez-les ou saisissez-les de nouveau.", "The saved headers cannot be kept, for instance because the target changed: remove them or type them again.");
    else
      refusal.fields[first.key] = first.required
        ? t("Le serveur refuse de conserver ce secret, par exemple parce que la cible a changé. Saisissez-le de nouveau.", "The server refuses to keep this secret, for instance because the target changed. Type it again.")
        : t("Le serveur refuse de conserver ce secret, par exemple parce que la cible a changé. Saisissez-le de nouveau ou effacez-le.", "The server refuses to keep this secret, for instance because the target changed. Type it again or erase it.");
  }
  return refusal;
}
