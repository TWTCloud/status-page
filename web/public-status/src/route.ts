import { publicId } from "./source.ts";

export type Route =
  | { scope: string; screen: "summary" | "archive" | "missing" }
  | { scope: string; screen: "detail"; id: string };

export function pageRoute(pathname: string): Route {
  const scope = pathname.match(/^\/p\/[a-z0-9][a-z0-9-]{0,62}(?=\/|$)/)?.[0] ?? "";
  const relative = pathname.slice(scope.length).replace(/\/$/, "");
  if (!relative) return { scope, screen: "summary" };
  if (relative === "/history") return { scope, screen: "archive" };
  const id = relative.match(/^\/incidents\/([^/]+)$/)?.[1];
  return id && publicId.test(id) ? { scope, screen: "detail", id } : { scope, screen: "missing" };
}

/** The server filters by month. The days within it are filtered in the page. */
export interface ArchiveFilter {
  month: string;
  from: string;
  to: string;
  cursor: string;
}

export function calendarDate(value: unknown): string {
  if (typeof value !== "string" || !/^\d{4}-\d{2}-\d{2}$/.test(value)) return "";
  const date = new Date(`${value}T00:00:00Z`);
  return Number.isFinite(date.getTime()) && date.toISOString().slice(0, 10) === value ? value : "";
}

const monthOfRange = (from: string, to: string) => (from && to && from.slice(0, 7) === to.slice(0, 7) ? from.slice(0, 7) : "");
export const dateFilter = (from: string, to: string): ArchiveFilter => ({ month: monthOfRange(from, to), from, to, cursor: "" });

export function readArchiveFilter(search: string): ArchiveFilter {
  const params = new URLSearchParams(search);
  const month = params.get("month") ?? "";
  const range = dateFilter(calendarDate(params.get("from")), calendarDate(params.get("to")));
  return { ...range, month: /^\d{4}-(0[1-9]|1[0-2])$/.test(month) ? month : range.month, cursor: params.get("cursor") ?? "" };
}

export function withQuery(address: string, params: Record<string, string>): string {
  const query = new URLSearchParams(Object.entries(params).filter(([, value]) => value));
  return query.size ? `${address}?${query}` : address;
}

export function safeHttpUrl(value: unknown): URL | null {
  if (typeof value !== "string" || !/^https?:\/\//i.test(value)) return null;
  try {
    const url = new URL(value);
    return url.username || url.password ? null : url;
  } catch {
    return null;
  }
}
