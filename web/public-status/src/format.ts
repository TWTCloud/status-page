import type { Language, Strings } from "./i18n.ts";

/** UTC, 24 hours and the day before the month in both languages, as in the console. */
export function formatters(language: Language) {
  const region = language === "fr" ? "fr-FR" : "en-GB";
  const date = (options: Intl.DateTimeFormatOptions) => {
    const format = new Intl.DateTimeFormat(region, { ...options, timeZone: "UTC" });
    return (value: string | number) => format.format(new Date(value));
  };
  const percent = new Intl.NumberFormat(language, { style: "percent", maximumFractionDigits: 2 });
  const milliseconds = new Intl.NumberFormat(language, { style: "unit", unit: "millisecond" });
  const relative = new Intl.RelativeTimeFormat(language, { numeric: "always" });
  return {
    dateTime: date({ dateStyle: "medium", timeStyle: "short" }),
    fullDate: date({ dateStyle: "long" }),
    shortDate: date({ day: "numeric", month: "short" }),
    yearDate: date({ day: "numeric", month: "short", year: "numeric" }),
    clock: date({ timeStyle: "short" }),
    percent: (value: number) => percent.format(value / 100),
    milliseconds: (value: number) => milliseconds.format(value),
    ago(value: string, now: number): string {
      const minutes = Math.max(1, Math.round((now - Date.parse(value)) / 60_000));
      if (minutes < 60) return relative.format(-minutes, "minute");
      return minutes < 1440 ? relative.format(-Math.round(minutes / 60), "hour") : relative.format(-Math.round(minutes / 1440), "day");
    },
  };
}
export type Formatters = ReturnType<typeof formatters>;

export function elapsed(seconds: number, copy: Strings): string {
  const parts: [number, string][] = [
    [Math.floor(seconds / 86_400), copy.report.day],
    [Math.floor(seconds / 3_600) % 24, "h"],
    [Math.floor(seconds / 60) % 60, "min"],
  ];
  return parts.filter(([value]) => value).map((part) => part.join(" ")).join(" ") || `${seconds} s`;
}
