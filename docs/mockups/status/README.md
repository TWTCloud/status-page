# Public status page mockups

From the repository root, start a loopback server so the mockups can load the
fixtures and shared UI stylesheet.

```sh
python3 -m http.server 8768 --bind 127.0.0.1
```

Open the [public mockup index](http://127.0.0.1:8768/docs/mockups/status/). It
links to the public page, archive, incident timeline, five banner variants,
loading, failure, frozen copy and embeds. The pages follow the system color
scheme. The history bars accept pointer movement, touch and keyboard input.
Focus a chart and use the arrow keys or Home and End to inspect individual
days. Escape dismisses the tooltip.

Open the [administration mockup index](http://127.0.0.1:8768/docs/mockups/admin/)
from the same server.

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
