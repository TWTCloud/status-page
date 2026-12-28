import { renderToString } from "preact-render-to-string";
import { App } from "./app.tsx";
import { dateFilter } from "./route.ts";

/** The page as it is served: its frame, waiting for the script and the data. */
export const shell = () => renderToString(
  <App
    start={{
      route: { scope: "", screen: "summary" },
      filter: dateFilter("", ""),
      source: null,
      language: "en",
      token: null,
      narrow: null,
      theme: { shown: () => "light", receive() {}, toggle() {}, onBrowserChange() {} },
    }}
  />,
);
