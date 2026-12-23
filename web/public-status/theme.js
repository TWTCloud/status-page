// Runs before the first paint, which the page's module cannot do. The CSP
// forbids inline scripts, hence this file.
(() => {
  const themes = ["light", "dark"];
  const meta = document.querySelector('meta[name="status-page"]')?.content;
  // One static host can serve several pages with different settings.
  const page = location.pathname.match(/^\/p\/([a-z0-9][a-z0-9-]{0,62})(?=\/|$)/)?.[1] ?? meta ?? "";
  const key = "status-page:theme:" + page;
  const root = document.documentElement;
  const dark = matchMedia("(prefers-color-scheme: dark)");
  let setting;
  let choice;

  // Storage can be missing, blocked or hold anything. The page works without it.
  try {
    ({ setting, choice } = JSON.parse(localStorage.getItem(key)) ?? {});
  } catch {}

  function paint() {
    const theme = [setting, choice].find((value) => themes.includes(value));
    if (theme) root.dataset.theme = theme;
    else delete root.dataset.theme;
  }

  function save() {
    paint();
    try {
      localStorage.setItem(key, JSON.stringify({ setting, choice }));
    } catch {}
  }

  const shown = () => root.dataset.theme ?? (dark.matches ? "dark" : "light");
  window.statusTheme = {
    shown,
    /** Applies the page's setting: `auto`, or a theme that overrides the visitor's choice. */
    receive(value) {
      if (value === setting) return;
      setting = value;
      save();
    },
    toggle() {
      choice = shown() === "dark" ? "light" : "dark";
      save();
    },
    onBrowserChange: (callback) => dark.addEventListener("change", callback),
  };
  paint();
})();
