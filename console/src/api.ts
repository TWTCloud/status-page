/** The server's JSON API: the browser session, the CSRF header and identity confirmation. */

export interface FieldError {
  field: string;
  code: string;
}

export class ApiError extends Error {
  readonly status: number;
  readonly code: string;
  readonly fields: FieldError[];
  /** The whole problem document, for the few errors that carry more (role usage). */
  readonly problem: Record<string, unknown>;

  constructor(status: number, code: string, fields: FieldError[] = [], problem: Record<string, unknown> = {}) {
    super(code);
    this.status = status;
    this.code = code;
    this.fields = fields;
    this.problem = problem;
  }
}

type Method = "GET" | "POST" | "PUT" | "PATCH" | "DELETE";

let csrf: string | null = null;
let organisation: string | null = null;
let signedOut: () => void = () => {};
let confirmIdentity: () => Promise<boolean> = async () => false;

export const setOrganisation = (slug: string | null): void => {
  organisation = slug;
};
export const setCsrf = (token: string | null): void => {
  csrf = token;
};
export const onSignedOut = (handler: () => void): void => {
  signedOut = handler;
};
export const onIdentityRequired = (handler: () => Promise<boolean>): void => {
  confirmIdentity = handler;
};

async function sessionCsrf(): Promise<string> {
  const response = await fetch("/api/v1/account", { headers: { Accept: "application/json" } });
  if (!response.ok) return "";
  const account = (await response.json()) as { csrf_token: string };
  csrf = account.csrf_token;
  return csrf;
}

export interface RequestOptions {
  /** Sent instead of the session's CSRF token, for the screens shown before sign-in. */
  csrf?: string;
  headers?: Record<string, string>;
}

export async function request<T = void>(
  method: Method,
  path: string,
  body?: unknown,
  options: RequestOptions = {},
  retried: { csrf?: boolean; identity?: boolean } = {},
): Promise<T> {
  const headers: Record<string, string> = { Accept: "application/json", ...options.headers };
  if (organisation) headers["X-Organisation"] = organisation;
  const init: RequestInit = { method, headers };
  if (method !== "GET") {
    headers["X-CSRF-Token"] = options.csrf ?? csrf ?? (await sessionCsrf());
    // The server expects JSON on every write but a plain removal and a file sent as it is.
    // null: nothing at all, for the writes that refuse even an empty object (422).
    if (body !== null && (body !== undefined || method !== "DELETE")) {
      headers["Content-Type"] = body instanceof Blob ? body.type || "application/octet-stream" : "application/json";
      init.body = body instanceof Blob ? body : JSON.stringify(body ?? {});
    }
  }
  const response = await fetch(path, init);
  if (response.ok) {
    const text = await response.text();
    return (text && response.headers.get("content-type")?.includes("json") ? JSON.parse(text) : undefined) as T;
  }
  const problem = (await response.json().catch(() => ({}))) as { code?: string; errors?: FieldError[] };
  const error = new ApiError(response.status, problem.code ?? "unknown", problem.errors ?? [], problem);
  if (error.code === "invalid_csrf" && !options.csrf && !retried.csrf) {
    csrf = null;
    return request(method, path, body, options, { ...retried, csrf: true });
  }
  if (error.code === "reauthentication_required" && !retried.identity && (await confirmIdentity())) {
    // Confirming may renew the session, and its token with it.
    csrf = null;
    return request(method, path, body, options, { ...retried, identity: true });
  }
  // A 401 without a code comes from a proxy in front of the server: the session is still open.
  if (response.status === 401 && problem.code && problem.code !== "invalid_credentials") signedOut();
  throw error;
}

export const get = <T>(path: string): Promise<T> => request<T>("GET", path);
export const post = <T = void>(path: string, body?: unknown): Promise<T> => request<T>("POST", path, body);
export const put = <T = void>(path: string, body?: unknown): Promise<T> => request<T>("PUT", path, body);
export const patch = <T = void>(path: string, body?: unknown): Promise<T> => request<T>("PATCH", path, body);
export const remove = <T = void>(path: string, body?: unknown): Promise<T> => request<T>("DELETE", path, body);

/** A page of a list: `next_cursor` is absent or null on the last one. */
export interface Paginated<T> {
  items: T[];
  next_cursor?: string | number | null;
}

/** Follows the cursors of a list short enough to be shown whole. */
export async function getAll<T>(path: string, limit = 100, pages = 50): Promise<T[]> {
  const items: T[] = [];
  let cursor: string | number | null | undefined;
  for (let page = 0; page < pages; page += 1) {
    const url = new URL(path, "http://console.invalid");
    url.searchParams.set("limit", String(limit));
    if (cursor != null) url.searchParams.set("cursor", String(cursor));
    const answer: Paginated<T> | T[] = await get(`${url.pathname}${url.search}`);
    if (Array.isArray(answer)) return answer;
    items.push(...answer.items);
    cursor = answer.next_cursor;
    if (cursor == null) break;
  }
  return items;
}
