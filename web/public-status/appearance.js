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
