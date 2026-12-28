export const publicId = /^[a-z0-9][a-z0-9-]{0,62}$/;

const loopback = new Set(["localhost", "127.0.0.1", "[::1]"]);
// URL parsing keeps characters such as `"` and `,` in host names.
const hostName = /^[a-z0-9.-]+$|^\[[0-9a-f:.]+\]$/;

export interface Source {
  origin: string;
  scope: string;
  mode: RequestMode;
}

/**
 * Where the page reads its public data. Without `api` it reads from the
 * origin that served it. A page hosted away from the server names the data
 * origin in `api` and, when it is served at the root, the page in `page`.
 * Returns null for a configuration that must not be used.
 */
export function dataSource(api?: string | null, page?: string | null): Source | null {
  if (api == null) return { origin: "", scope: "", mode: "same-origin" };
  let url;
  try {
    url = new URL(api);
  } catch {
    return null;
  }
  const secure = url.protocol === "https:" || (url.protocol === "http:" && loopback.has(url.hostname));
  if (!secure || !hostName.test(url.hostname) || url.href !== url.origin + "/") return null;
  if (page != null && !publicId.test(page)) return null;
  return { origin: url.origin, scope: page == null ? "" : "/p/" + page, mode: "cors" };
}

// Legacy paths remain relative to the shell. Uploaded images can use the
// public data origin even when the shell is hosted somewhere else.
export function pageAsset(value: unknown, dataOrigin: string): string | null {
  if (typeof value !== "string") return null;
  const path = value.startsWith(dataOrigin + "/") ? value.slice(dataOrigin.length) : value;
  return /^\/(?!\/)[a-zA-Z0-9._/-]+$/.test(path) ? value : null;
}
