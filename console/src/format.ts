/** Dates and numbers, in the account's language and time zone. */
import { locale, t } from "./i18n.ts";

let timeZone = "UTC";
export const setTimeZone = (zone: string): void => {
  timeZone = zone;
};
export const accountTimeZone = (): string => timeZone;

const tag = () => (locale() === "fr" ? "fr-FR" : "en-GB");

const format = (seconds: number, options: Intl.DateTimeFormatOptions) =>
  new Intl.DateTimeFormat(tag(), { timeZone, ...options }).format(new Date(seconds * 1000));

export const dateTime = (seconds: number): string => format(seconds, { dateStyle: "medium", timeStyle: "short" });
export const date = (seconds: number): string => format(seconds, { dateStyle: "long" });
export const time = (seconds: number): string => format(seconds, { hour: "2-digit", minute: "2-digit" });
export const timeSeconds = (seconds: number): string => format(seconds, { hour: "2-digit", minute: "2-digit", second: "2-digit" });
export const dayMonth = (seconds: number): string => format(seconds, { day: "numeric", month: "short" });

export const number = (value: number, digits = 0): string => value.toLocaleString(tag(), { maximumFractionDigits: digits });
export const percent = (value: number | null | undefined): string =>
  value === null || value === undefined ? t("Aucune mesure", "No measurement") : `${number(value, 2)}${locale() === "fr" ? " " : ""}%`;
export const milliseconds = (value: number | null | undefined): string =>
  value === null || value === undefined ? t("Aucune mesure", "No measurement") : `${number(value)} ms`;

/** A length of time in its largest unit: "3 j", "5 min". */
export function duration(seconds: number): string {
  if (seconds < 60) return `${Math.max(0, Math.floor(seconds))} s`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)} min`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)} h`;
  return `${Math.floor(seconds / 86400)} ${t("j", "d")}`;
}

export const ago = (seconds: number, now = Date.now() / 1000): string =>
  t(`il y a ${duration(now - seconds)}`, `${duration(now - seconds)} ago`);
export const since = (seconds: number, now = Date.now() / 1000): string =>
  t(`depuis ${duration(now - seconds)}`, `for ${duration(now - seconds)}`);

/** "3 moniteurs", "1 moniteur". */
export const count = (value: number, one: string, many: string): string => `${number(value)} ${value > 1 ? many : one}`;
