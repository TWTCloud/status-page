/** Hash navigation: `/console/#/monitors/3?tab=checks`. */
import { useSyncExternalStore } from "react";

export interface Route {
  path: string;
  segments: string[];
  params: URLSearchParams;
  malformed?: true;
}

let raw = "";
let current: Route = read();

function read(): Route {
  raw = typeof window === "undefined" ? "" : window.location.hash;
  return parseRoute(raw);
}

export function parseRoute(hash: string): Route {
  const fragment = hash.replace(/^#/, "");
  const separator = fragment.indexOf("?");
  const pathname = separator === -1 ? fragment : fragment.slice(0, separator);
  const params = new URLSearchParams(separator === -1 ? "" : fragment.slice(separator + 1));
  const parts = pathname.split("/").filter(Boolean);
  const path = `/${parts.join("/")}`;
  try {
    return { path, segments: parts.map(decodeURIComponent), params };
  } catch (error) {
    if (!(error instanceof URIError)) throw error;
    return { path, segments: [], params, malformed: true };
  }
}

function subscribe(notify: () => void) {
  window.addEventListener("hashchange", notify);
  return () => window.removeEventListener("hashchange", notify);
}

function snapshot(): Route {
  if (window.location.hash !== raw) current = read();
  return current;
}

export const useRoute = (): Route => useSyncExternalStore(subscribe, snapshot);

export const href = (path: string): string => `#${path}`;

export const go = (path: string): void => {
  window.location.hash = path;
};

export const replace = (path: string): void => {
  window.history.replaceState(null, "", `#${path}`);
  window.dispatchEvent(new HashChangeEvent("hashchange"));
};
