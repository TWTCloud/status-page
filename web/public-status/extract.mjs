/**
 * Reads the look of the page from the real Kumo components: their classes, their icons and their
 * theme. The page sends none of their code to the browser, so an update of Kumo reaches it here.
 */
import { mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import * as Kumo from "@cloudflare/kumo";
import * as Phosphor from "@phosphor-icons/react";
import { createElement as h } from "react";
import { renderToStaticMarkup } from "react-dom/server";

const here = import.meta.dirname;
const generated = resolve(here, "src/generated");
const package_ = resolve(here, "node_modules/@cloudflare/kumo/dist");
const required = (value, name) => {
  if (!value) throw new Error(`Kumo no longer has ${name}: check src/kit.tsx against its new version`);
  return value;
};

const entities = { "&amp;": "&", "&gt;": ">", "&lt;": "<", "&#x27;": "'", "&quot;": '"' };
const markup = (element) => renderToStaticMarkup(element);
/** The classes of each element, in document order. Icons are left out: they are drawn from `icons.json`. */
const classes = (element) => [...markup(element).replace(/<svg.*?<\/svg>/gs, "").matchAll(/ class="([^"]*)"/g)]
  .map(([, value]) => value.replace(/&(?:amp|gt|lt|#x27|quot);/g, (entity) => entities[entity]));

const empty = { className: "border-0 bg-transparent px-6 py-12" };
const radios = ["a", "b"].map((value) => h(Kumo.Radio.Item, { key: value, value, label: value }));
const kumo = {
  badge: classes(h(Kumo.Badge, { variant: "outline", className: "tag" }, "x")),
  surface: classes(h(Kumo.LayerCard, { className: "surface" }, "x")),
  segments: classes(h(Kumo.Radio.Group, { legend: "x", appearance: "segmented", value: "a" }, radios)),
  radios: classes(h(Kumo.Radio.Group, { legend: "x", value: "a" }, radios)),
  checkbox: classes(h(Kumo.Checkbox, { label: "x", checked: true })),
  field: classes(h(Kumo.Input, { label: "x", className: "w-full field" })),
  empty: classes(h(Kumo.Empty, { title: "x", description: "x", ...empty })),
  emptyTitle: classes(h(Kumo.Empty, { title: "x", ...empty })),
};
for (const variant of ["primary", "secondary"]) {
  const look = variant === "primary" ? { variant, className: "accent" } : { variant };
  const square = { ...look, icon: Phosphor.BellIcon, shape: "square", "aria-label": "x" };
  kumo[`button-${variant}`] = classes(h(Kumo.Button, look, "x"));
  kumo[`link-${variant}`] = classes(h(Kumo.LinkButton, { ...look, href: "/" }, "x"));
  kumo[`button-${variant}-square`] = classes(h(Kumo.Button, square));
  kumo[`link-${variant}-square`] = classes(h(Kumo.LinkButton, { ...square, href: "/" }));
}
// The panel of a popover is not part of a server rendering: its class comes from the module that defines it.
const chunks = resolve(package_, "chunks");
const popover = readdirSync(chunks).filter((name) => /^popover-[\w-]+\.js$/.test(name))
  .map((name) => readFileSync(resolve(chunks, name), "utf8").match(/popupBaseClassName = "([^"]+)"/)?.[1]).find(Boolean);
kumo.popover = [required(popover, "the class of a popover")];

const names = {
  ok: "CheckCircle", warn: "Warning", partial: "MinusCircle", outage: "XCircle", info: "Wrench", unknown: "Question",
  search: "MagnifyingGlass", target: "Crosshair", pulse: "Pulse", clock: "Clock",
  sun: "Sun", moon: "Moon", rss: "RssSimple", details: "Info", offline: "CloudSlash",
};
const drawing = (name, weight) => required(markup(h(Phosphor[`${name}Icon`], { weight })).match(/ d="([^"]+)"/)?.[1], `the icon ${name}`);
const icons = Object.fromEntries(Object.entries(names).map(([key, name]) => [key, drawing(name, "regular")]));
for (const tone of ["ok", "warn", "partial", "outage", "info", "unknown"]) icons[`${tone}-fill`] = drawing(names[tone], "fill");
icons["check-bold"] = drawing("Check", "bold");

/*
 * Kumo defines its theme twice: with `light-dark()`, then with fixed values chosen by `data-mode`.
 * The first form follows `color-scheme` without a script, and the second would hide it.
 */
const theme = readFileSync(resolve(package_, "styles/theme-kumo.css"), "utf8");
const binding = readFileSync(resolve(package_, "styles/kumo-binding.css"), "utf8")
  .replace(/@import[^;]+;\n?/g, "")
  .replace(/@layer base \{\s*:root \{\s*color-scheme[\s\S]*?\n\}\n/, "");
const fixed = theme.indexOf("@layer base {");
required(fixed > 0 && theme.slice(0, fixed).includes("light-dark("), "a theme based on light-dark()");

mkdirSync(generated, { recursive: true });
writeFileSync(resolve(generated, "kumo.json"), JSON.stringify(kumo, null, 1));
writeFileSync(resolve(generated, "icons.json"), JSON.stringify(icons, null, 1));
writeFileSync(resolve(generated, "kumo.css"), `${theme.slice(0, fixed)}\n${binding}`);
