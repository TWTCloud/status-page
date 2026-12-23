# Public status page appearance: design and implementation plan

William decided the design on 2026-12-23 after comparing variants. Visual reference:
`docs/mockups/console-react/references/batons.html` on the local branch
`design/maquette-status-page`, not published (style A/B/C, layouts 1/2/3, contrasted colours).

## 1. Decisions

Settings are per status page:

| Field | Values | Default | UI names (FR) |
| --- | --- | --- | --- |
| `bar_style` | `solid`, `rounded`, `markers` | `solid` | pleins (A), arrondis (B), avec repères (C) |
| `layout` | `legend`, `list`, `cards` | `legend` | légende dessous (2), liste (1), cartes (3) |
| `theme` | `auto`, `light`, `dark` | `auto` | automatique, clair, sombre |
| `powered_by` | `true`, `false` | `true` | Afficher la mention TWT Cloud |

- Per-state shapes (style "D", today's bars) will become an
  accessibility setting later: drop the shapes now, do not build the setting.
- Bar and state-dot colours:

| State | Dark | Light |
| --- | --- | --- |
| ok | `#34c77b` | `#22a566` |
| degraded | `#f5d04a` | `#e0ac00` |
| partial | `#f2852b` | `#e0700f` |
| major | `#d63a4f` | `#c22b40` |
| maintenance | `#4f8ff0` | `#2f6fd0` |
| no data | `#4a4f4a` | `#d3d7d3` |

  Text keeps readable ink colours: these values are for graphics, not for text.
- Geometry (from the reference): `solid` bars are 34px high, radius 2px, gap 2px (1px up to
  640px wide). `rounded` bars are 30px high and fully rounded. The selected day grows (`scaleY(1.18)`) with a 1px ink outline and the other days
  dim. `markers` bars are 40px high, leave 10px below, and put a 5px ink dot under each day
  with an incident. No motion under `prefers-reduced-motion`. Keep the forced-colours rules.
- Up to 640px wide, show the last 45 days; the availability figure covers the days shown.
- Layouts:
  - `legend`: name and current state (square dot + label); bars; below them
    "90 days — 99.9 % availability — Today" with rules between the three; state legend under the
    panel.
  - `list`: name and "99.9 % availability"; bars.
  - `cards`: one card per component with name, state, a large percentage, "last 90 days", bars.
  - Component groups and component descriptions keep working in all three.
- Hover, keyboard and touch on a day: date, state, downtime duration, incidents. This exists in
  `status.js`; keep it.
- Theme `auto`: follow the browser, and show a visitor button that switches light/dark; remember
  the choice (`localStorage`, failures ignored). `light` and `dark`: forced, no button, any stored
  choice ignored. CSP forbids inline script. Avoid a flash of the wrong theme where possible.
- The public page uses Hanken Grotesk, served by the product (`web/fonts/`), with its licence.
- Footer mention: "Powered by Status Page · TWT Cloud" (FR "Propulsé par Status Page · TWT
  Cloud"), "TWT Cloud" linking to `https://www.twtcloud.com` (`rel="noreferrer"`), **no version
  number**. Hidden when `powered_by` is false; not shown before the page's data is known.
- Everything works in the static shell (`export-shell`). The configuration comes from the public
  JSON; absent fields mean the defaults, so older JSON, frozen copies and already exported
  shells keep working. An unknown value means the default.

## 2. Parity table

| Item | Admin form + reader view | Storage | Admin API | Public JSON | Server page | `export-shell` | Frozen copy | Config export/import |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `bar_style` | select | column | field | `page.bar_style`, omitted if default | CSS/JS | same files | from its JSON | `pages[]` |
| `layout` | select | column | field | `page.layout`, omitted if default | CSS/JS | same files | from its JSON | `pages[]` |
| `theme` | select | column | field | `page.theme`, omitted if default | CSS/JS + button | same files | from its JSON | `pages[]` |
| `powered_by` | checkbox | column | field | `page.powered_by`, omitted if true | footer | same files | from its JSON | `pages[]` |
| Colours, geometry, hover | — | — | — | — | CSS/JS | same files | same | — |
| Font | — | — | — | — | asset + `font-src 'self'` | files written | — | — |

Check also: the admin page preview (`templates/admin/pages/preview.html`), `not-found.html`
(follows the browser), every reader of the public DTOs (they use `deny_unknown_fields`), and
both languages (FR and EN) for each new string.

## 3. Lots

One commit (or more) per lot, tests first where a test can express the behaviour.

1. **Settings**: migration `0020`, `PageFields`, repository, admin form and reader view, API
   defaults and validation.
2. **Public JSON**: DTO and projection; old documents without the fields still parse.
3. **Public page**: colours, the three bar styles, three layouts, 45-day narrow view, font and CSP,
   theme and visitor button, footer mention, `export-shell` files.
4. **Configuration export/import and docs**. The configuration format has no status pages today.
   Add only `pages: [{slug, bar_style, layout, theme, powered_by}]`: export the pages that
   differ from the defaults (default exports stay unchanged), import applies them to existing
   pages of the organisation by slug, creates no page, and reports the unknown ones as skipped.
   Update `web/public-status/README.md` and the README where they describe these files.

## 4. Verification

`cargo fmt --all --check`, `cargo clippy --all-targets --locked -- -D warnings`,
`cargo test --locked`, `node --test`. Headless captures of the real public page with fictitious
data: three layouts, three bar styles, light and dark, 1440px and 390px.

## 5. Exported pages

- An exported page follows the server without re-export; an older exported page ignores settings it
  does not know; an unknown value means the default; each is proven by a test. The last settings
  received are remembered so that a forced theme does not flash on the next visit.
