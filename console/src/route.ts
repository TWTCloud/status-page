/** Hash navigation: `/console/#/monitors/3?tab=checks`. */
import { useSyncExternalStore } from "react";

export interface Route {
  path: string;
  segments: string[];
  params: URLSearchParams;
}

let raw = "";
let current: Route = read();

function read(): Route {
  const hash = typeof window === "undefined" ? "" : window.location.hash;
  raw = hash;
  const [path = "/", query = ""] = hash.replace(/^#/, "").split("?");
  const parts = path.split("/").filter(Boolean);
  return { path: `/${parts.join("/")}`, segments: parts.map(decodeURIComponent), params: new URLSearchParams(query) };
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
