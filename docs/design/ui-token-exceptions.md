# UI token exceptions

The administration and public status page load the same spacing and text
values from [ui-tokens.css](../../web/public-status/ui-tokens.css). Use the
spacing roles for gaps, margins, padding and layout insets. Use the text roles
for font sizes. Unitless zero, `auto`, percentages, inherited values and
unitless line heights are valid CSS values in their usual roles.

| Sheet and selector | Value | Reason |
| --- | --- | --- |
| `assets/admin/admin.css` `html` and `.field [aria-invalid="true"]` | `60px` scroll padding and `80px` scroll margin | Clear the sticky header and expose the focused invalid control and its label. |
| `assets/admin/admin.css` `.brand-mark`, `.org-arrow` and `.monitor-link > .dot` | `3px` brand and chevron spacing, `7px` dot offset | Align the strokes of the mark and chevron and align the dot with the first line of a wrapped monitor name. |
| `assets/admin/admin.css` checkbox and radio input rules | `3px` top margin | Align the top of the native controls with a text line. |
| `assets/admin/admin.css` `.monitor-mini` and `.beat-strip` | `2px` bar gap | Fit the fixed number of checks in narrow cards and preserve the visible separation of statuses. |
| `assets/admin/admin.css` `.simple-shell`, `.simple-top`, `.auth-wrap` and `.setup-wizard` | `960px` alignment width and `8vh` vertical position | Align the desktop setup wizard with the authentication header and let the form rise on shorter viewports. The form's fluid margin is bounded by the spacing scale. |
| `assets/admin/admin.css` `.setup-wizard` and `.setup-fields` | `220px` step column and `560px` field width | Fit the step names next to the setup card and limit input width for readability. |
| `assets/admin/admin.css` setup media query | `760px` breakpoint | Keep the step list and two-column review visible when there is room for the card and the step column. |
| `assets/admin/incidents.css` `.status-timeline > li` and its marker | `5px` rail margin and `5px`/`-5px` marker offsets | Center the 9px timeline marker over the 1px rail. |
| `web/public-status/src/status.css` | `36px`, `44px` and `28px` titles, `17px`, `18px` and `21px` to `22px` text, `12.5px` legend and tags | One page is read from a distance during an outage: the state and the messages are larger than in the console, whose Kumo sizes the rest keeps. |
| `web/public-status/src/status.css` `.component-row`, `.event-card`, `.timeline-card` and `.system-panel` | `14px` to `28px` insets and `40px` columns | Align the names, bars and messages of every card on the same two edges. |
| `web/public-status/src/status.css` `.daily-bars` | `2px` gap, `1px` up to `640px` | Keep each of the ninety days, or forty-five on a narrow screen, visibly separate. |
| `web/public-status/src/status.css` `.tooltip` | `130px` anchor and `260px` clamp | Align the tooltip with the selected history cell and keep the tooltip within its chart. |
| `web/public-status/src/status.css` `.timeline-step` and `.timeline-marker` | `27px` marker, `13px` rail and `40px` inset | Center the rail under the marker. |

Border widths, radii, shadows and focus outlines use their stroke dimensions.
Control hit areas, chart and indicator dimensions, media breakpoints and grid
track widths express fit and interaction constraints. The visually hidden
utility needs a one-pixel clipping box. These measurements and icon glyph
geometry have their own dimensions. The vendored uPlot stylesheet is served
as distributed.

## Reference mockups

The mockups use the corresponding production exceptions for their control,
focus, chart and timeline geometry. The `.component-popover` in
`docs/mockups/status/status.css` uses `min(255px, calc(100vw - 83px))` to fit
its label-anchored popup within a narrow viewport. The select chevron in
`docs/mockups/admin/admin.css` uses the 12px × 8px SVG drawing dimensions.

The historical standalone prototype at `web/index.html` has its own bundled
font and `web/style.css`. The [December interface audit](../audit-ui-2026-12.md)
describes the scope of the deployed public shell and administration.
