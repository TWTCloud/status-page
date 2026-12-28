import type { Page, ResponseTimes, Series } from "./types.ts";

// The first value of each setting is its default.
const values = {
  bar_style: ["solid", "rounded", "markers"],
  layout: ["legend", "list", "cards"],
  theme: ["auto", "light", "dark"],
} as const;

/**
 * The look the server asks for. A static host can serve page files older than
 * the server, so unknown settings are ignored and unknown values mean the default.
 */
export function appearance(page: Partial<Page>) {
  const setting = <Name extends keyof typeof values>(name: Name): (typeof values)[Name][number] =>
    values[name].find((value) => value === page[name]) ?? values[name][0];
  return {
    barStyle: setting("bar_style"),
    layout: setting("layout"),
    theme: setting("theme"),
    poweredBy: page.powered_by !== false,
    githubLink: page.github_link !== false,
  };
}

/**
 * The last `count` days of a component's history. The public JSON gives the
 * availability of the full period and of each day, so a shorter period is the
 * mean of its measured days.
 */
export function lastDays(series: Series, count: number): Series {
  if (series.days.length <= count) return series;
  const days = series.days.slice(-count);
  const measured = days.map((day) => day.uptime_percent).filter((percent) => percent != null);
  const uptime = measured.length ? measured.reduce((sum, percent) => sum + percent, 0) / measured.length : null;
  return { ...series, days, uptime_percent: uptime };
}

export interface ResponseSeries {
  hourly: (number | null)[];
  daily: (number | null)[];
  hourlyStart: number;
  dailyStart: number;
}

export function responseSeries(charts: ResponseTimes | null, componentId: string): ResponseSeries | null {
  if (!charts?.components || !Object.hasOwn(charts.components, componentId)) return null;
  const series = charts.components[componentId];
  const valid = (values: unknown, start: number, step: number, count: number) =>
    Number.isSafeInteger(start) && start % step === 0 && Math.abs(start) <= 8.64e12 - count * step &&
    Array.isArray(values) && values.length === count &&
    values.every((value) => value === null || (Number.isSafeInteger(value) && value >= 0));
  if (!series || !valid(series.hourly, charts.hourly_start, 3600, 168) ||
      !valid(series.daily, charts.daily_start, 86400, 90)) return null;
  return { ...series, hourlyStart: charts.hourly_start, dailyStart: charts.daily_start };
}

export type Period = "24h" | "7d" | "90d";

/** The measurements of a period, `step` seconds apart from `start`. */
export function responseValues(series: ResponseSeries, period: Period) {
  const daily = period === "90d";
  const step = daily ? 86400 : 3600;
  const offset = period === "24h" ? series.hourly.length - 24 : 0;
  return {
    step,
    start: daily ? series.dailyStart : series.hourlyStart + offset * step,
    values: daily ? series.daily : series.hourly.slice(offset),
  };
}

/** The line through measurements placed by `x` and `y`: a missing one breaks it. */
export function responseLine(values: (number | null)[], x: (index: number) => number, y: (value: number) => number): string {
  return values.map((value, index) => {
    if (value === null) return "";
    const point = `${x(index).toFixed(1)} ${y(value).toFixed(1)}`;
    // A short stroke keeps an isolated measurement visible.
    return index > 0 && values[index - 1] !== null ? `L${point}` : `M${point}h.01`;
  }).join("");
}
