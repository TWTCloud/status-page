# Interface components

New and changed administration screens use the shared [Askama catalog](../../templates/admin/components.html) and extend the common [document](../../templates/admin/document.html) through the workspace or authentication layout. The workspace layout supplies the navigation, account links and sign-out controls. The document supplies the page title, locale, styles, skip link and shared client scripts.

## Components

| Component | Rule |
| --- | --- |
| `page_header` | Use one page title at `h1`. Place supporting text and the page-level action in this header. |
| `section` | Group related content under a heading. Use its heading ID as `aria-labelledby` where the region needs a name. |
| `field` | Bind the visible or screen-reader label to the control ID. Use `field_help` and `field_error` for help and validation messages. Point `aria-describedby` to the applicable message IDs. Render the submitted non-secret value when returning an invalid form and focus the field or linked error summary. |
| `button` | Use one primary action per page header or independent form section. Keep secondary actions available within the same section. Use `link_button` for navigation styled as a button. Isolate destructive actions in a separate section or confirmation disclosure and preserve their server-side authorization. Use `button_class` when an existing control needs custom form, ARIA, or HTMX attributes. |
| `table` | Use a caption, headings and column scopes. Give a scrolling table region an accessible label and keyboard focus. Preserve explicit table roles on responsive table layouts that use them. |
| `badge` | Give the state a visible, translated label and use its tone as a second cue. |
| `empty_state` | Describe the missing content and expose the existing next action when the current role may take it. |
| `date` | Pass the machine-readable ISO instant and the label already formatted in the account or organisation time zone required by that screen. The public renderer uses its shared `<time>` helper and formats its dates in UTC. |

Feature partials can compose these components for specialised controls. Bind IDs, form names, CSRF fields, role checks and translations at the call site. Use Askama to escape user-supplied values. The static export injects validated metadata into the shared public shell in Rust to configure that file for its data origin.

## Spacing and text

Load the [shared CSS variables](../../web/public-status/ui-tokens.css) for screen and component styles. Use the role that matches the layout or text. The pixel equivalents below use a 16px root font size.

| Spacing role | px | Text role | px |
| --- | ---: | --- | ---: |
| `--space-compact` | 4 | `--text-caption` | 12 |
| `--space-inline` | 8 | `--text-label` | 14 |
| `--space-control` | 12 | `--text-body` | 16 |
| `--space-stack` | 16 | `--text-subheading` | 20 |
| `--space-panel` | 24 | `--text-heading` | 24 |
| `--space-section` | 32 | `--text-title` | 32 |
| `--space-layout` | 48 | | |

Use the shared variables for every margin, gap, padding and font size covered by the scales. Record any geometry that needs a specific measurement in the [exception list](ui-token-exceptions.md). The [administration](../mockups/admin/index.html) and [public status](../mockups/status/index.html) mockups import the same scales and provide the visual reference for each screen.

## Review a change

Use the [UI audit](../../tools/ui-audit/README.md) to review both widths and both color schemes. Declare the affected screens and reasons in the PR and check the before, after and difference images in the job artifact. Check keyboard navigation, focus and narrow viewports through the affected forms with the disposable fixture.
