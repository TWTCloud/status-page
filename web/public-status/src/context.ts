import { createContext } from "preact";
import { useContext, useState } from "preact/hooks";
import type { Formatters } from "./format.ts";
import type { Language, Strings } from "./i18n.ts";
import type { ArchiveFilter } from "./route.ts";

export interface PageContext {
  language: Language;
  copy: Strings;
  format: Formatters;
  /** What the address asks for, while its content is missing. */
  screenTitle: string;
  /** When the page was last read, or null on a frozen copy: "12 minutes ago" would be wrong there. */
  now: number | null;
  /** Up to 640px wide: the last 45 days instead of 90. */
  narrow: boolean;
  theme: { dark: boolean; offered: boolean; toggle: () => void };
  link: {
    home: string;
    history: string;
    subscribe: string;
    archive: (filter: ArchiveFilter) => string;
    /** Null for an identifier that cannot be part of an address. */
    event: (id: string) => string | null;
    feed: (format: "rss" | "atom") => string | undefined;
  };
  filterArchive: (from: string, to: string) => void;
  send: (endpoint: "subscriptions" | "subscriptions/confirm", body: object) => Promise<number>;
  retry: () => void;
  /** What the visitor opened or chose. Outlives a view that leaves the page, such as during an outage. */
  kept: Map<string, unknown>;
}

const Context = createContext<PageContext | null>(null);
export const ProvidePage = Context.Provider;
export const usePage = (): PageContext => useContext(Context)!;

/** A state that comes back as the visitor left it when its element returns to the page. */
export function useKept<Value>(key: string, initial: Value): [Value, (value: Value) => void] {
  const { kept } = usePage();
  const [value, set] = useState(() => (kept.has(key) ? (kept.get(key) as Value) : initial));
  return [value, (next) => { kept.set(key, next); set(() => next); }];
}
