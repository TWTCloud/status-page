import { readFileSync } from "node:fs";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import { resolve } from "node:path";
import type { Archive, History, PublicEvent, ResponseTimes, Summary } from "../src/types.ts";

/** Serves the built page as `src/http` does, with the policy of the program and invented data. */
const root = resolve(import.meta.dirname, "../../..");
const file = (path: string) => readFileSync(resolve(root, path));
const policy = /CSP: &str = "([^"]+)"/.exec(file("src/page_files.rs").toString())![1]!;

export const now = Date.parse("2026-12-11T09:44:00Z");
interface Documents { summary: Summary; history: History; incidents: Archive; charts?: ResponseTimes }
interface Situation extends Documents {
  /** The server fails: only its published copy is left, if it has one. */
  failing?: "copy" | "all";
}
const example = JSON.parse(file("docs/mockups/status/data/example.json").toString()) as Documents;
const logo = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8"><path d="M0 0h8v8H0z"/></svg>';

function situation(change: (documents: Situation) => void): Situation {
  const documents = structuredClone(example);
  Object.assign(documents.summary.page, { email_subscriptions: true, footer_links: [{ label: "Assistance", url: "https://help.example.com/" }] });
  change(documents);
  return documents;
}
const long = (text: string) => `${text} et suivi des demandes de raccordement ${"insécable".repeat(8)}`;

export const situations: Record<string, Situation> = {
  incident: situation((documents) => {
    documents.summary.page.response_times = true;
    const measures = (length: number) => Array.from({ length }, (_, index) => (index === length - 3 ? null : 120 + (index % 7) * 10));
    documents.charts = {
      page_id: documents.summary.page.id, hourly_start: (now - (now % 3_600_000)) / 1000 - 167 * 3600, daily_start: (now - (now % 86_400_000)) / 1000 - 89 * 86400,
      components: { api: { hourly: measures(168), daily: measures(90) } },
    };
  }),
  operational: situation(({ summary }) => {
    Object.assign(summary.page, { accent_color: "#ffcc33", layout: "list", bar_style: "rounded" });
    summary.status = { indicator: "none", description: "Tous les systèmes sont opérationnels" };
    summary.incidents = [];
    for (const component of summary.components) component.status = "operational";
  }),
  outage: situation(({ summary }) => {
    Object.assign(summary.page, { accent_color: "#0b6b75", logo_url: "/logo.svg", layout: "cards", bar_style: "markers", locale: "en" });
    summary.status = { indicator: "critical", description: "Major outage" };
    for (const component of summary.components) Object.assign(component, component.group ? { status: "partial_outage" } : { status: "major_outage", data_delayed: true });
    summary.components.push({ ...summary.components[1]!, id: "cards", name: "Card payments", group_id: null, position: 9, status: "unknown", data_delayed: false, supplier: { name: "Payments Example", read_at: null } });
  }),
  long: situation(({ summary, history }) => {
    summary.page.name = long(summary.page.name);
    for (const named of [...summary.components, ...summary.incidents]) named.name = long(named.name);
    for (const { days } of history.components) for (const incident of days.flatMap((day) => day.incidents)) incident.name = long(incident.name);
  }),
  empty: situation(({ summary, history, incidents }) => {
    summary.status = { indicator: "unknown", description: "Données manquantes" };
    summary.components = summary.incidents = summary.scheduled_maintenances = [];
    history.components = [];
    incidents.incidents = incidents.scheduled_maintenances = [];
  }),
  broken: situation(({ summary }) => { summary.components = null as never; }),
  copy: situation((documents) => { documents.failing = "copy"; }),
  down: situation((documents) => { documents.failing = "all"; }),
};
for (const { incidents } of Object.values(situations)) for (const incident of incidents.incidents) {
  incident.report = { what_happened: "Une limite a été réduite.\nDes demandes ont été refusées.", impact: "Une connexion sur cinq a échoué.", cause: "La limite n’avait pas été essayée.", follow_up: "Une alerte part avant la limite.", duration_seconds: 5520 };
}

/** What the visitors sent. */
export const received: { path: string; body: unknown }[] = [];

function find({ summary, incidents }: Documents, id: string): PublicEvent | undefined {
  return [...summary.incidents, ...summary.scheduled_maintenances, ...incidents.incidents, ...incidents.scheduled_maintenances].find((event) => event.id === id);
}

function document(shown: Situation, name: string): unknown {
  const copied = name.startsWith("snapshot/");
  if (shown.failing && !(copied && shown.failing === "copy")) return 503;
  if (name === "snapshot/manifest.json") return { generation: "g1", generated_at: new Date(now - 60_000), expires_at: new Date(now + 3_600_000) };
  const file = copied ? name.split("/").slice(2).join("/") : name;
  const event = find(shown, /^incidents\/(.+)\.json$/.exec(file)?.[1] ?? "");
  return { "summary.json": shown.summary, "history.json": shown.history, "incidents.json": shown.incidents, "response-times.json": shown.charts }[file]
    ?? (event && { page: shown.summary.page, incident: event }) ?? 404;
}

async function answer(request: IncomingMessage, response: ServerResponse): Promise<void> {
  const { pathname, port } = new URL(request.url!, `http://${request.headers.host}`);
  const send = (status: number, type: string, body: string | Buffer, csp = policy) => {
    response.writeHead(status, { "content-type": type, "content-security-policy": csp, "x-content-type-options": "nosniff", "access-control-allow-origin": "*" });
    response.end(body);
  };
  const html = (path: string, status = 200) => send(status, "text/html; charset=utf-8", file(path));
  if (pathname.startsWith("/public-status/")) {
    const name = pathname.slice(15);
    if (name.endsWith(".woff2")) return send(200, "font/woff2", file(`web/fonts/${name}`));
    return send(200, name.endsWith(".css") ? "text/css" : "text/javascript", file(`web/public-status/${/^status\./.test(name) ? "dist/" : ""}${name}`));
  }
  if (pathname === "/logo.svg") return send(200, "image/svg+xml", logo);
  if (pathname === "/") {
    // What `export-shell` writes for a static host: the names of the data and a policy opened to them.
    const data = `http://127.0.0.1:${port}`;
    const opened = (text: string) => text.replace("connect-src 'self'", `connect-src ${data}`).replace("img-src 'self'", `img-src 'self' ${data}`);
    const page = file("web/public-status/dist/index.html").toString();
    return send(200, "text/html; charset=utf-8", opened(page).replace('<meta charset="utf-8">', `$&<meta name="status-api" content="${data}"><meta name="status-page" content="incident">`), opened(policy));
  }
  const [, name = "", rest = ""] = /^\/p\/([a-z]+)\/(.*)$/.exec(pathname) ?? [];
  const shown = situations[name];
  if (!shown) return html("web/public-status/not-found.html", 404);
  if (request.method === "POST") {
    const parts: Buffer[] = [];
    for await (const part of request) parts.push(part as Buffer);
    received.push({ path: rest, body: JSON.parse(Buffer.concat(parts).toString()) });
    return send(rest === "subscriptions" ? 202 : 204, "text/plain", "");
  }
  if (rest === "unsubscribe") {
    const page = file("templates/public/unsubscribe.html").toString().replace(/{% if done %}[^]*{% else %}|{% endif %}/g, "");
    return send(200, "text/html; charset=utf-8", page.replaceAll("{{ language }}", "fr").replaceAll("{{ title }}", "Se désabonner").replaceAll("{{ text }}", "Ne plus recevoir ces messages ?"));
  }
  if (!rest.endsWith(".json")) return html("web/public-status/dist/index.html");
  const found = document(shown, rest);
  if (typeof found === "number") return send(found, "application/json", "{}");
  send(200, "application/json", JSON.stringify(found));
}

export async function start() {
  const server = createServer((request, response) => void answer(request, response));
  await new Promise<void>((ready) => server.listen(0, ready));
  const { port } = server.address() as AddressInfo;
  return {
    page: (path: string) => `http://127.0.0.1:${port}/p/${path}`,
    exported: `http://localhost:${port}/`,
    stop() { server.closeAllConnections(); server.close(); },
  };
}
