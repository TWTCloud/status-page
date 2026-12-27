import { strict as assert } from "node:assert";
import { test } from "node:test";
import { settingsOf } from "./page-settings.ts";
import type { StatusPage } from "./status-pages.tsx";

const page: StatusPage = {
  id: 1,
  public_id: "example",
  lifecycle: "published",
  revision: 3,
  updated_at: 0,
  public_url: "https://status.example.com/status/atelier",
  slug: "atelier",
  title: "Atelier",
  description: "",
  visibility: "public",
  locale: "fr",
  logo_url: null,
  favicon_url: null,
  accent_color: null,
  footer_links: [],
  bar_style: "solid",
  layout: "legend",
  theme: "auto",
  powered_by: true,
  github_link: true,
};

test("the GitHub button and the footer mention start from the page's own values", () => {
  for (const powered_by of [true, false])
    for (const github_link of [true, false])
      assert.deepEqual(settingsOf({ ...page, powered_by, github_link }), {
        title: "Atelier", slug: "atelier", description: "", locale: "fr", visibility: "public", powered_by, github_link,
      });
});
