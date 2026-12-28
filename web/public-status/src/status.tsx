import "./status.css";
import { render } from "preact";
import { App, type Theme } from "./app.tsx";
import { pageRoute, readArchiveFilter } from "./route.ts";
import { dataSource } from "./source.ts";
import { confirmationToken } from "./subscribe.ts";

declare global {
  interface Window { statusTheme: Theme }
}

const meta = (name: string) => document.querySelector<HTMLMetaElement>(`meta[name="${name}"]`)?.content;
const route = pageRoute(location.pathname);

// The page as it is served is already there: this adopts its elements.
render(
  <App
    start={{
      route,
      filter: readArchiveFilter(location.search),
      source: dataSource(meta("status-api"), meta("status-page")),
      language: navigator.language.toLowerCase().startsWith("fr") ? "fr" : "en",
      token: route.screen === "summary" ? confirmationToken(location.hash) : null,
      narrow: matchMedia("(max-width: 640px)"),
      theme: window.statusTheme,
    }}
  />,
  document.getElementById("page")!,
);
