# Status page hosted elsewhere: design and implementation plan

> **For agentic workers.** William accepted the recommended answers in
> section 6 on 2026-12-16. Open one pull request per task in section 5,
> tests first.

**Goal.** Offer a second delivery mode next to the existing one.
**Mode 1** (default, unchanged): the server serves the complete page.
**Mode 2**: the server serves only the public JSON. The static page is
hosted elsewhere, for example as Cloudflare static assets, from a directory
that a CI job produces with one command of the release image.

**Architecture.** Two host names. `status.example.com` serves the static
page. `api.status.example.com`, the existing `public_origin`, serves the
public JSON and the frozen copies. The page reads the API origin from a
`<meta>` tag and fetches the JSON across origins. A new `shell_origin`
setting makes the server publish page links on the static host. A new
`status-page export-shell` subcommand writes the page, its configuration
and its security headers to a directory.

**Tech stack.** Existing dependencies only. No JavaScript build step and no
code running at the edge.

## 1. What blocks mode 2 today

- The page can only read JSON from its own origin: the CSP in
  `web/public-status/index.html:5` sets `connect-src 'self'`, and
  `web/public-status/status.js:645-646` fetches with `mode: "same-origin"`.
- `status.js:12` derives every JSON, feed and snapshot URL from the current
  path. No setting gives the API origin.
- Requests must arrive on `public_origin`, and the canonical page URL
  (`page.url` in the JSON, feed links, widget fallback) is built from that
  same origin (`src/store/public_status.rs:117-163`). In mode 2 those links
  would point to the API host instead of the page.
- Nothing produces the page as files. The binary embeds it to serve it
  (`src/http/public_pages.rs:22,113-125`). The `export` subcommand exports
  monitors only, and the image is the only release artifact.
- The server marks unlisted pages with `X-Robots-Tag: noindex, nofollow`
  (`src/public_json/http.rs:353-355`). A static host cannot know which
  pages are unlisted.

Already in place: every public JSON, error and snapshot response sends
`Access-Control-Allow-Origin: *` (`src/public_json/http.rs:351,376`,
`src/public_snapshot/read.rs:234`). The page's requests are simple
cross-origin requests (`GET`, no credentials, no custom header), so the
browser sends no preflight.

## 2. Spec

### 2.1 Page

- Optional `<meta name="status-api" content="https://api.status.example.com">`.
  Absent: mode 1, behaviour unchanged. Present: it must be an `https`
  origin (`http` only on loopback), otherwise the page shows its existing
  error state.
- Optional `<meta name="status-page" content="example">` names the page
  shown at `/`, `/history` and `/incidents/{id}`. Paths under `/p/{slug}/`
  keep working, so one deployment can serve every page of an instance.
- JSON, feed and snapshot URLs become the API origin, then `/p/{slug}/`,
  then the endpoint. Navigation links stay on the static host. Logo and
  favicon paths stay on the static host too: the server never serves them,
  it only publishes the path entered in the administration.
- With `status-api` set, fetch with `mode: "cors"`. Keep
  `credentials: "omit"`, `redirect: "manual"`, the 8 s timeout and the
  snapshot fallback.
- When a JSON response carries `X-Robots-Tag` with `noindex`, or the page
  does not exist, insert `<meta name="robots" content="noindex, nofollow">`.

### 2.2 Server

- New optional setting `shell_origin`, validated like `public_origin`.
  When set:
  - the canonical page URL becomes `shell_origin` + `/p/{slug}/`;
  - the HTML routes on `public_origin` answer `308` to that URL, so search
    engines see one copy and old links keep working;
  - bound hosts (custom domains) are unchanged.
- Public JSON responses add `Access-Control-Expose-Headers: X-Robots-Tag`.
  Browsers hide that header from cross-origin scripts otherwise.

### 2.3 `status-page export-shell`

```
status-page export-shell --api https://api.status.example.com [--page example] --out DIR
```

- Needs no settings file, database or network access.
- Writes `index.html` with the two `<meta>` tags and a CSP whose
  `connect-src` names the API origin, the files under
  `public-status/`, and a `_headers` file with the same CSP plus
  `frame-ancestors 'none'`, `Referrer-Policy: no-referrer` and
  `X-Content-Type-Options: nosniff`.
- Validates `--api` (an `https` origin; `http` only on loopback) and
  `--page` (public identifier syntax). Refuses a non-empty `DIR`.
- The files come from the binary, so the page always matches the server
  version.

CI example for the README:

```bash
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD/dist:/out" \
  "$image" export-shell --api https://api.status.example.com \
  --page example --out /out
```

On Cloudflare, deploy `dist` as Workers static assets with
`not_found_handling = "single-page-application"`, so that `/history` and
`/incidents/{id}` serve `index.html`. Cloudflare recommends Workers static
assets for new static sites and applies `_headers` there.

## 3. Outages with one server

| Situation | Mode 1 | Mode 2 |
| --- | --- | --- |
| Server process stopped, snapshot gateway running | Frozen copy | Frozen copy, read from the API host |
| Whole machine down | CDN error page | The page loads and shows "data unavailable" |

Cloudflare cannot be relied on to keep serving the last JSON when the
machine is down. `stale-if-error` applies only to origin `500`, `502`,
`503` and `504`, not to connection failures. Always Online, which handles
those failures, ignores `stale-if-error`, may fall back to Internet Archive
copies, and does not serve dynamic content while the origin is offline.

## 4. Tests

- Node tests in `web/`: URLs with and without the `<meta>` tags, an
  invalid `status-api` leading to the error state, the fetch mode.
- Browser test in `tests/phase3_skeleton/`: export to a temporary
  directory, serve it on one loopback origin and the JSON fixtures on
  another. Overview, archive, detail, logo, feeds and the snapshot
  fallback render, and no data request reaches the static origin. Mode 1
  still passes unchanged.
- Rust tests: the files and CSP `export-shell` writes, the inputs it
  refuses; `shell_origin` validation, the canonical URL, the `308`, the
  exposed header; bound hosts unchanged.

## 5. Tasks

| Task | Files | Depends on |
| --- | --- | --- |
| S1. The page reads the API origin | `web/public-status/status.js`, `index.html`, `README.md` there, `web/` tests, `tests/phase3_skeleton/` | — |
| S2. `shell_origin` on the server | `src/settings.rs`, `src/store/public_status.rs`, `src/http/public_pages.rs`, `src/public_json/http.rs`, `examples/settings.example.json`, tests | — |
| S3. `export-shell` and documentation | `src/main.rs`, new `src/shell_export.rs`, `README.md`, tests | S1 (the `<meta>` names) |

**Operator deployment, outside this repository:** a static site for the
page host, a proxied API host for the server with the README's cache rule,
`public_origin` set to the API host and `shell_origin` to the page host,
and a CI job that runs `export-shell` and deploys on each release.

## 6. Decisions

1. **Two host names rather than one host split at the edge?**
   Decided: two. Nothing runs at the edge, and static asset requests
   are free on Cloudflare.
2. **Redirect the HTML on the API host to the static page?**
   Decided: yes, with `308`.
3. **Unlisted pages: let the page insert `noindex` from the JSON header?**
   Decided: yes. Crawlers that do not run JavaScript only see the
   generic empty page.
4. **Whole machine down: accept a page without data and with a clear
   message?** Decided: yes for now. Showing the last data needs a copy
   readable without the server (a public bucket or edge code), which
   brings back the revocation and expiry problems.

## 7. Sources

- Workers static assets for new static sites:
  <https://developers.cloudflare.com/pages/>
- Single-page-application fallback:
  <https://developers.cloudflare.com/workers/static-assets/>
- `_headers` file: <https://developers.cloudflare.com/workers/static-assets/headers/>
- Free static asset requests:
  <https://developers.cloudflare.com/workers/platform/pricing/>
- `stale-if-error` conditions:
  <https://developers.cloudflare.com/cache/concepts/cache-control/>
- Always Online: <https://developers.cloudflare.com/cache/how-to/always-online/>
