/** The name of what a detail screen shows, for the breadcrumbs and the tab title. */
import { useEffect, useSyncExternalStore } from "react";

export interface Crumb {
  title: string;
  to?: string;
}

interface Leaf {
  name: string;
  /** The tab the screen was opened from, when it is not the first of its section. */
  parent?: Crumb | undefined;
}

let leaf: Leaf | undefined;
const listeners = new Set<() => void>();

function set(next: Leaf | undefined) {
  leaf = next;
  listeners.forEach((listener) => listener());
}

const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => void listeners.delete(listener);
};

export const useLeaf = (): Leaf | undefined => useSyncExternalStore(subscribe, () => leaf);

export function useCrumb(name: string | undefined, parent?: Required<Crumb>): void {
  const { title, to } = parent ?? {};
  // Publishes to the shell and to the browser tab, both outside this screen's tree.
  useEffect(() => {
    set(name === undefined ? undefined : { name, ...(title && to ? { parent: { title, to } } : {}) });
    if (name) document.title = `${name} · Status Page`;
    return () => {
      set(undefined);
      document.title = "Status Page";
    };
  }, [name, title, to]);
}
