# TWT Status: source button, footer and display name

The product is now called **TWT Status**. The public page follows the mockup
validated on 2026-12-25, with the GitHub button as an icon only.

## Display name and public page

- Header: a GitHub button after the theme toggle, linking to the repository.
- Footer: "TWT Status · Powered by TWT Cloud", as updated in
  [#214](https://github.com/TWTCloud/twt-status/pull/214).
- Page settings, on by default: `github_link` (new, hides the button) and
  `powered_by` (hides the whole footer line). The public JSON sends each only
  when `false`.
- Display name in the public page, setup assistant, administration messages,
  OpenAPI title, README and operations guides.
- The React console exposes the `github_link` switch next to `powered_by` in
  the page settings.

[#187](https://github.com/TWTCloud/twt-status/pull/187) merged on 2026-12-25.
Its [ARM64 validation](https://github.com/TWTCloud/twt-status/pull/187#issuecomment-8061017509)
covers the public layout, the two settings, the SQLite upgrade and export/import.

`MIGRATION_STEPS` follows the order in which the steps reached `main`.
`0025` and `0026` come right after `0022`, followed by `0023` and `0024`.

## Program rename and upgrades

The repository is `TWTCloud/twt-status`. [#209](https://github.com/TWTCloud/twt-status/pull/209)
merged on 2026-12-27 and renamed the program, images, packages, directories and
configuration variables. Follow the [1.3.0 upgrade guide](../operations/upgrade-from-1.3.en.md)
for the legacy names and rollback procedure.

Do not rename these without a transition: encryption and signature contexts
(`status-page platform settings …`, `status-page browser CSRF v1`,
`status-page admin cursor v1`, the proxy prefix), the `localStorage` key and
`<meta name="status-page">` of exported pages, and the `status-page-agent-*`
collector headers.
