import type { Source } from "./source.ts";
import { calendarDate, withQuery, type ArchiveFilter, type Route } from "./route.ts";
import { componentTone } from "./states.ts";
import type { Archive, Detail, History, Page, PublicEvent, ResponseTimes, Series, Summary } from "./types.ts";

const snapshotLifetime = 24 * 60 * 60 * 1000;
// Matches the CDN cache of the public JSON: reading sooner returns the same copy.
const refreshInterval = 60_000;

/** The copy published before an outage of the server, and when it was taken. */
export interface Frozen {
  generation: string;
  capturedAt: string;
  deadline: number;
}

/** What the page can show. `frozen` marks a copy that the server published before an outage. */
export type Reading =
  | { screen: "loading" }
  | { screen: "unavailable" }
  | { screen: "summary"; page: Page; summary: Summary; history: Series[] | null; responseTimes: ResponseTimes | null; frozen?: Frozen }
  | { screen: "archive"; page: Page; archive: Archive; ongoing: PublicEvent[]; frozen?: Frozen }
  | { screen: "detail"; page: Page; event: PublicEvent; frozen?: Frozen };

export const pageOf = (reading: Reading): Page | null => ("page" in reading ? reading.page : null);
export const frozenOf = (reading: Reading): Frozen | undefined => ("frozen" in reading ? reading.frozen : undefined);

class OriginUnavailable extends Error {}
class Missing extends Error {}

interface Options {
  route: Route;
  filter: ArchiveFilter;
  /** Null when the page files name an origin that must not be used. */
  source: Source | null;
  hidden: () => boolean;
  /** Keeps a missing or unlisted page out of search engines. */
  hideFromSearch: () => void;
  /** `announce` is false for the first reading, and for one the visitor asked for. */
  show: (reading: Reading, announce: boolean) => void;
}

// The overview draws the daily history. The archive holds closed events only, so
// it takes the ongoing incidents from the summary.
const companions: Partial<Record<Route["screen"], string>> = { summary: "history.json", archive: "summary.json" };

function pageEndpoint(route: Route, { cursor, month }: ArchiveFilter): string | null {
  if (route.screen === "summary") return "summary.json";
  if (route.screen === "detail") return `incidents/${route.id}.json`;
  return route.screen === "archive" ? withQuery("incidents.json", { cursor, month }) : null;
}

function usableHistory(history: History | null, pageId: string): Series[] | null {
  if (history?.page?.id !== pageId || !Array.isArray(history.components)) return null;
  return history.components.filter((series) =>
    Array.isArray(series?.days) && series.days.length === 90 &&
    series.days.every((day) => day && calendarDate(day.date) && Object.hasOwn(componentTone, day.status) && Array.isArray(day.incidents)));
}

/** Reads the public JSON, then again every minute while the page is visible. */
export function follow({ route, filter, source, hidden, hideFromSearch, show }: Options) {
  const base = source && `${source.origin}${route.scope || source.scope}/`;
  const endpoint = source && pageEndpoint(route, filter);
  const companion = companions[route.screen];
  let shown: Reading = { screen: "loading" };
  let expiryTimer: ReturnType<typeof setTimeout> | undefined;
  let refreshTimer: ReturnType<typeof setTimeout> | undefined;
  let lastRead = 0;
  let readCount = 0;

  async function readJson<Document>(address: string, cache: RequestCache = "default"): Promise<Document> {
    const signal = AbortSignal.timeout(8000);
    let response: Response;
    try {
      response = await fetch(address, { cache, credentials: "omit", mode: source!.mode, redirect: "manual", signal });
    } catch {
      throw new OriginUnavailable();
    }
    if (/\bnoindex\b/i.test(response.headers.get("x-robots-tag") ?? "")) hideFromSearch();
    if (response.status >= 500) throw new OriginUnavailable();
    if (response.status === 404) throw new Missing();
    if (!response.ok) throw new Error("Public data request failed");
    try {
      return await response.json();
    } catch (error) {
      if (signal.aborted || error instanceof TypeError) throw new OriginUnavailable();
      throw error;
    }
  }

  // What the announcement reads, before the page is drawn.
  const incomplete = new Error("Incomplete public data");
  function reading(data: unknown, beside: unknown, frozen?: Frozen): Reading {
    const kept = frozen && { frozen };
    if (route.screen === "summary") {
      const summary = data as Summary;
      if (!summary.status.description) throw incomplete;
      const history = usableHistory(beside as History | null, summary.page.id);
      if (frozen && !history) throw new Error("Missing frozen history");
      return { screen: "summary", page: summary.page, summary, history, responseTimes: null, ...kept };
    }
    if (route.screen === "archive") {
      const archive = data as Archive;
      const summary = beside as Summary | null;
      return { screen: "archive", page: archive.page, archive, ongoing: summary?.page?.id === archive.page.id ? summary.incidents : [], ...kept };
    }
    const { page, incident } = data as Detail;
    if (!page.id || !incident.status) throw incomplete;
    return { screen: "detail", page, event: incident, ...kept };
  }

  async function live(): Promise<Reading> {
    const beside = companion ? readJson(base + companion).catch(() => null) : null;
    const data = await readJson(`${base}${endpoint}`).catch((error) => {
      if (error instanceof Missing) hideFromSearch();
      throw error;
    });
    return reading(data, await beside);
  }

  async function load(): Promise<Reading> {
    try {
      return await live();
    } catch (error) {
      if (!(error instanceof OriginUnavailable)) throw error;
    }

    // The gateway serves immutable documents behind a revocable manifest.
    const manifest = await readJson<{ generation: string; generated_at: string; expires_at: string }>(`${base}snapshot/manifest.json`, "no-store");
    const captured = Date.parse(manifest.generated_at);
    const deadline = Math.min(captured + snapshotLifetime, Date.parse(manifest.expires_at));
    if (typeof manifest.generation !== "string" || !/^[a-zA-Z0-9_-]{1,128}$/.test(manifest.generation) ||
        !Number.isFinite(deadline) || Date.now() < captured || Date.now() >= deadline) {
      throw new Error("Frozen public data is unavailable");
    }
    const copy = `${base}snapshot/${manifest.generation}/`;
    const [data, beside] = await Promise.all([
      readJson<{ page: Page }>(`${copy}${endpoint}`, "no-store"),
      companion ? readJson<{ page: Page }>(copy + companion, "no-store") : null,
    ]);
    if (Date.now() >= deadline || (beside && beside.page.id !== data.page.id)) throw new Error("Frozen public data is unavailable");
    return reading(data, beside, { generation: manifest.generation, capturedAt: manifest.generated_at, deadline });
  }

  function present(next: Reading, announce: boolean): void {
    shown = next;
    show(next, announce);
    checkExpiry();
  }

  function checkExpiry(): void {
    clearTimeout(expiryTimer);
    const deadline = frozenOf(shown)?.deadline;
    if (!deadline) return;
    const remaining = deadline - Date.now();
    if (remaining <= 0) present({ screen: "unavailable" }, true);
    else expiryTimer = setTimeout(checkExpiry, Math.min(remaining, 60_000));
  }

  /** Charts stay on screen only while the data still come from the same publication of the same page. */
  function sameSource(next: Reading): boolean {
    const [before, after] = [pageOf(shown), pageOf(next)];
    return before !== null && before.id === after?.id && before.updated_at === after.updated_at &&
      frozenOf(shown)?.generation === frozenOf(next)?.generation;
  }

  async function read(announce: boolean): Promise<void> {
    const current = ++readCount;
    clearTimeout(refreshTimer);
    lastRead = Date.now();
    const next: Reading = endpoint ? await load().catch(() => ({ screen: "unavailable" })) : { screen: "unavailable" };
    if (current !== readCount) return;
    if (next.screen === "summary" && shown.screen === "summary" && sameSource(next)) next.responseTimes = shown.responseTimes;
    present(next, announce);
    scheduleRefresh();
    if (next.screen !== "summary" || shown !== next || !next.page.response_times) return;

    // Charts are optional. A late or unavailable chart must leave the overview usable.
    const generation = next.frozen?.generation;
    const charts = await readJson<ResponseTimes>(
      `${base}${generation ? `snapshot/${generation}/` : ""}response-times.json`, generation ? "no-store" : "default",
    ).catch(() => null);
    if (current !== readCount || shown !== next || (next.frozen && Date.now() >= next.frozen.deadline)) return;
    present({ ...next, responseTimes: charts?.page_id === next.page.id ? charts : null }, false);
  }

  function scheduleRefresh(): void {
    clearTimeout(refreshTimer);
    if (!endpoint || hidden()) return;
    refreshTimer = setTimeout(() => read(true), Math.max(0, lastRead + refreshInterval - Date.now()));
  }

  return {
    start(): Promise<void> {
      present({ screen: "loading" }, false);
      return read(false);
    },
    /** The page is visible again: the copy may have expired, and a reading may be due. */
    resume(): void {
      checkExpiry();
      scheduleRefresh();
    },
    stop(): void {
      readCount++;
      clearTimeout(refreshTimer);
      clearTimeout(expiryTimer);
    },
  };
}

export async function send(source: Source, scope: string, endpoint: string, body: object, referrerPolicy?: ReferrerPolicy): Promise<Response> {
  return fetch(`${source.origin}${scope || source.scope}/${endpoint}`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
    credentials: "omit", mode: source.mode, redirect: "error", signal: AbortSignal.timeout(8000), referrerPolicy,
  });
}
