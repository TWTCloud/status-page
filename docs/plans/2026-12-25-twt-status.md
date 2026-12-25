# TWT Status: source button, footer and display name

The product is now called **TWT Status**. The public page follows the mockup
validated on 2026-12-25, with the GitHub button as an icon only.

## Done on `feat/twt-status` (pull request #187)

- Header: a GitHub button after the theme toggle, linking to the repository.
- Footer: "Powered by TWT Status · TWT Cloud".
- Page settings, on by default: `github_link` (new, hides the button) and
  `powered_by` (hides the whole footer line). The public JSON sends each only
  when `false`.
- Display name in the public page, setup assistant, administration messages,
  OpenAPI title, README and operations guides.

## Left to do

1. Read the CI results and the visual comparison, then try the pull request
   ("À essayer" in its description). Nothing was built or tested locally.
2. `0025` is in `main`, right after `0022`. When a branch that adds `0023` and
   `0024` (#177 to #183 and those on top of them) takes `main`, it keeps `0025`
   there and places its own steps after it, as the console branch below does.
3. React console: the `github_link` switch is next to `powered_by` in the page
   settings, on a draft pull request into `feat/console-groupes`. Try it: hide
   the button, save, reload the console and the public page. Nothing was built
   or tested locally.

## Rename left for later

After the open pull requests are merged and before any APT publication: the
repository and the links to it, Debian packages and their descriptions, systemd
units, system user, images and OCI labels, binary, `STATUS_PAGE_*` variables,
paths and file names, crate name, probe identifiers (SIP, RADIUS, Kafka) and the
"Status Page" strings that the open pull requests add, mostly in the console.

Do not rename these without a transition: encryption and signature contexts
(`status-page platform settings …`, `status-page browser CSRF v1`,
`status-page admin cursor v1`, the proxy prefix), the `localStorage` key and
`<meta name="status-page">` of exported pages, and the `status-page-agent-*`
collector headers.
