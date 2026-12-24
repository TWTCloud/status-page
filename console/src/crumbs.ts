/** The name of what a detail screen shows, for the breadcrumbs and the tab title. */
import { useEffect, useSyncExternalStore } from "react";

let leaf: string | undefined;
const listeners = new Set<() => void>();

function set(next: string | undefined) {
  if (next === leaf) return;
  leaf = next;
  listeners.forEach((listener) => listener());
}

const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => void listeners.delete(listener);
};

export const useLeaf = (): string | undefined => useSyncExternalStore(subscribe, () => leaf);

export function useCrumb(name: string | undefined): void {
  // Publishes to the shell and to the browser tab, both outside this screen's tree.
  useEffect(() => {
    set(name);
    if (name) document.title = `${name} · Status Page`;
    return () => {
      set(undefined);
      document.title = "Status Page";
    };
  }, [name]);
}
