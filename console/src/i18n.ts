export type Locale = "fr" | "en";

const fromBrowser = (): Locale => (globalThis.navigator?.language?.toLowerCase().startsWith("fr") ? "fr" : "en");

let current: Locale = fromBrowser();

export const locale = (): Locale => current;

/** Set once the account is known, before the screens are drawn. */
export function setLocale(next: Locale): void {
  current = next;
  if (typeof document !== "undefined") document.documentElement.lang = next;
}

/** Both languages side by side, where the text is used. */
export const t = (fr: string, en: string): string => (current === "fr" ? fr : en);

const tabScrollLabels = {
  en: { scrollStart: "Scroll tabs left", scrollEnd: "Scroll tabs right" },
  fr: { scrollStart: "Faites défiler les onglets vers la gauche", scrollEnd: "Faites défiler les onglets vers la droite" },
};

export const tabsLabels = () => tabScrollLabels[current];
