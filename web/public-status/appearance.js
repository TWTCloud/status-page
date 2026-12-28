// The first value of each setting is its default.
const values = {
  bar_style: ["solid", "rounded", "markers"],
  layout: ["legend", "list", "cards"],
  theme: ["auto", "light", "dark"],
};

/**
 * The look the server asks for. A static host can serve page files older than
 * the server, so unknown settings are ignored and unknown values mean the default.
 */
export function appearance(page) {
  const setting = (name) => (values[name].includes(page[name]) ? page[name] : values[name][0]);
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
export function lastDays(series, count) {
  if (series.days.length <= count) return series;
  const days = series.days.slice(-count);
  const measured = days.map((day) => day.uptime_percent).filter((percent) => percent != null);
  const uptime = measured.length ? measured.reduce((sum, percent) => sum + percent, 0) / measured.length : null;
  return { ...series, days, uptime_percent: uptime };
}

export function responseSeries(charts, componentId) {
  if (!charts?.components || !Object.hasOwn(charts.components, componentId)) return null;
  const series = charts.components[componentId];
  const valid = (values, start, step, count) =>
    Number.isSafeInteger(start) && start % step === 0 && Math.abs(start) <= 8.64e12 - count * step &&
    Array.isArray(values) && values.length === count &&
    values.every((value) => value === null || (Number.isSafeInteger(value) && value >= 0));
  if (!valid(series?.hourly, charts.hourly_start, 3600, 168) ||
      !valid(series?.daily, charts.daily_start, 86400, 90)) return null;
  return { ...series, hourlyStart: charts.hourly_start, dailyStart: charts.daily_start };
}

export function responsePlot(series, period) {
  const daily = period === "90d";
  const step = daily ? 86400 : 3600;
  const offset = period === "24h" ? series.hourly.length - 24 : 0;
  const values = daily ? series.daily : series.hourly.slice(offset);
  const start = daily ? series.dailyStart : series.hourlyStart + offset * step;
  const max = Math.max(1, ...values);
  let path = "";
  let previous = false;
  for (const [index, value] of values.entries()) {
    if (value !== null) {
      // Include a short stroke for an isolated measurement.
      const x = (2 + 636 * index / (values.length - 1)).toFixed(2);
      const y = (98 - 96 * value / max).toFixed(2);
      path += previous ? ` L${x} ${y}` : ` M${x} ${y}h.01`;
    }
    previous = value !== null;
  }
  return { start, step, values, max, path };
}
