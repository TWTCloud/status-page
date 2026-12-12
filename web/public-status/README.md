# Public status page assets

Serve the same `index.html` at the three public HTML routes. A bound status
host uses the corresponding paths without the `/p/example` prefix.

| View | HTML | Public data |
| --- | --- | --- |
| Overview | `/p/example/` | `summary.json` and `history.json` in parallel |
| Archive | `/p/example/history` | `incidents.json` with optional `month` and `cursor` |
| Event timeline | `/p/example/incidents/example-event` | `incidents/example-event.json` |

Mount `status.css`, `status.js`, `i18n.js` and `widget.js` under `/public-status/`.
Serve the JSON routes and RSS and Atom feeds under the same page prefix.
The router supplies CSP headers and the indexing policy for the selected
page. Serve HTML rewrites only after the public route recognizes the page.

On a transport error or a 5xx from the primary document, the shell reads
`snapshot/manifest.json` under that same page prefix. The manifest contains
`generation`, `generated_at` and `expires_at`. Requests for the frozen view are
pinned under `snapshot/{generation}/`. Overview snapshots need both summary
and history from the same generation. Detail and archive fallback depend
on the gateway having exported the exact requested document. A bound host
needs a trusted alias from its root snapshot paths to its bound page's
gateway routes.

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
