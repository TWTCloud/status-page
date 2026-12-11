# Public status page mockups

Serve this directory over HTTP so the browser can fetch the fixtures:

```sh
python3 -m http.server 8768 --bind localhost --directory docs/mockups/status
```

Open `http://localhost:8768/`. The index links to the public page, archive,
incident timeline, five banner variants, loading, failure, frozen copy and
embeds. The pages follow the system color scheme. The history bars accept
pointer movement, touch and keyboard input. Focus a chart and use the
arrow keys or Home and End to inspect individual days. Escape dismisses the
tooltip.

[status.schema.json](data/status.schema.json) defines the HTTP responses.
[example.json](data/example.json) wraps the summary, daily history and archive
responses together for a portable preview. The banner gallery is fixture-only.
The preview resolves detail links from those same events; production uses the
`incident_detail` definition. The archive filter and daily charts use UTC.
The loading, error and snapshot links simulate delivery conditions with
query parameters. The snapshot preview simulates a recent copy; supply an
ISO timestamp in the `heure` parameter to preview expiry at 24 hours.

The SVG files illustrate generated badges. The widget loads only
[group.json](data/group.json), an actual `embed_state` example; the API
component example is [component.json](data/component.json). The RSS and Atom
links open static feed samples describing the same fictional events.
