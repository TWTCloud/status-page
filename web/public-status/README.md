# Public status page assets

Serve the same `index.html` at the three public HTML routes. A bound status
host uses the corresponding paths without the `/p/example` prefix.

| View | HTML | Public data |
| --- | --- | --- |
| Overview | `/p/example/` | `summary.json` and `history.json` in parallel |
| Archive | `/p/example/history` | `incidents.json` with optional `month` and `cursor`, and `summary.json` for ongoing incidents |
| Event timeline | `/p/example/incidents/example-event` | `incidents/example-event.json` |

Mount `ui-tokens.css`, `status.css`, `status.js`, `i18n.js`, `source.js` and `widget.js` under
`/public-status/`.
Serve the JSON routes and RSS and Atom feeds under the same page prefix.
The router supplies CSP headers and the indexing policy for the selected
page. Serve HTML rewrites only after the public route recognizes the page.
The same routes answer `not-found.html` with status 404 for a missing and an
unpublished address, so that the two cannot be told apart.

On a transport error or a 5xx from the primary document, the shell reads
`snapshot/manifest.json` under that same page prefix. The manifest contains
`generation`, `generated_at` and `expires_at`. Requests for the frozen view are
pinned under `snapshot/{generation}/`. Overview snapshots need both summary
and history from the same generation. Detail and archive fallback depend
on the gateway having exported the exact requested document. A bound host
needs a trusted alias from its root snapshot paths to its bound page's
gateway routes.

## Page files on another origin

The page files can be hosted away from the server, for example on static
hosting, while the server keeps serving the public data. Two `<meta>` tags in
`index.html` configure the page:

~~~html
<meta name="status-api" content="https://api.status.example.com">
<meta name="status-page" content="example">
~~~

- `status-api` is the origin of the public data: `https`, or `http` on a
  loopback address, with no path, query or credentials. Without it the page
  reads from its own origin, as above.
- `status-page` names the page shown at `/`, `/history` and
  `/incidents/{id}`. Paths under `/p/{slug}/` keep naming their own page, so
  one deployment serves every page of an instance.

The page then reads the JSON, feeds and frozen copies from that origin with
CORS and no credentials. The page's CSP must allow it in `connect-src`.
Logo and favicon paths stay on the page's own origin. Serve `index.html` for
every path, since the static host cannot tell which pages exist. The page
adds a `noindex` robots tag when its data carries `X-Robots-Tag: noindex`,
when a document is missing, or when the path names no view. A configuration
the page cannot use shows the unavailable state.

## Open pages

An open page reads its view's documents again every 60 seconds, the CDN
cache lifetime of the public JSON. The overview reads `summary.json` and
`history.json`; the archive and event timeline read their own document.
A hidden tab sends no request. When the tab becomes visible, the page reads
at once if the last read is more than 60 seconds old, or at the end of
that minute otherwise.

Each read follows the loading rules above. A transport error or a 5xx
switches to the pinned frozen copy and its notice. The next live answer
replaces the copy and removes the notice. A 404 or a 429 shows data
unavailable without requesting the copy, and a later read can bring the
page back. The frozen copy still stops at its expiry.

The page rebuilds the view only when the data change. Open or closed
groups and component notes, keyboard focus and the reading position
survive the rebuild. A polite live region announces a change of the global
state once: live, frozen or unavailable data, with the overview status or
the event status.

## Footer widget

Use the page URL as the fallback link and point the widget to the state
document of one public component or group.

~~~html
<a href="https://status.example.com/p/example/"
   data-status-widget="https://status.example.com/p/example/components/example-group.json">
  <span data-widget-label>Service status</span>
</a>
<script src="https://status.example.com/public-status/widget.js" defer></script>
~~~

The script uses the state document's label and a colored dot, and uses the
embedding page's language for its own messages. The state endpoint supports
cross-origin access with omitted credentials. If the embedding site sets a
CSP, its script and connection policies must allow the status origin.

## Browser verification

The existing `cargo test` step on the GitHub Linux runner discovers
`tests/phase3_skeleton/main.rs`. It serves the checked-in JSON examples over
loopback and drives the runner's installed Chrome with ChromeDriver via
HTTP and a few DevTools commands. The suite also runs on authorized Linux
runners with `CHROMEWEBDRIVER` set to the directory containing `chromedriver`.

~~~sh
cargo test --locked --test phase3_skeleton
~~~
