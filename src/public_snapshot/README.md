# Frozen public snapshots

## Same-origin reads

After a transport failure or HTTP 5xx from the live origin, fetch
`GET /p/{slug}/snapshot/manifest.json`. Pass through other live responses,
including 404 and 429. The manifest contains three public fields.

```json
{
  "generation": "3f5b0366-c17c-4c62-a6bc-a8d5dce28616",
  "generated_at": "2026-12-11T09:42:00Z",
  "expires_at": "2026-12-12T09:42:00Z"
}
```

Read `summary.json`, `history.json` and `incidents.json` under
`/p/{slug}/snapshot/{generation}/`. Captured `incidents/{id}.json`,
`components/{id}.json` and archive pages with `month` or `cursor` use the
same prefix. Each response body matches its live JSON endpoint. A query
outside the captured archive returns 404. Treat a generation change during
loading as a reason to reload the manifest and fetch the set together.
Show data unavailable if there is no complete usable copy.

Show `generated_at` as the delayed-data timestamp. Stop displaying the
copy at `expires_at`, including in an open tab and when a suspended tab
resumes. GET and HEAD have the same headers, including
`X-Snapshot-Generated-At` and `X-Snapshot-Expires-At` on success. All
responses use `Cache-Control: no-store` and `CDN-Cache-Control: no-store`.
Missing, expired and revoked data share an empty 404 response.

## Configure the publisher and gateway

Set `public_origin` to the canonical status-page origin. Existing settings
use the origin of `public_url`. The latter also configures administration
links and browser session checks. The browser requests live and frozen JSON
from the same origin as the shell.

Add this optional block to the server's settings to publish frozen copies.

```json
{
  "public_origin": "https://status.example.com",
  "snapshot": {
    "s3": {
      "endpoint": "https://storage.example.net",
      "bucket": "example-public-snapshots",
      "region": "example-1",
      "instance": "example-instance",
      "credentials_file": "/etc/status-page/snapshot-publisher.json"
    }
  }
}
```

The server refreshes active pages at startup and once a minute. Changes to
published incidents also wake the publisher after commit. The `snapshot`
field in `/healthz` reports redacted publication and read diagnostics.
A frozen generation includes the overview, history, the first two pages of
the default and current-month incident archives, and detail JSON for
components and events in those documents.

To keep the frozen endpoint reachable during a live server process outage,
run `status-page snapshot-gateway --settings PATH` on a separate listener.
Give that process the same authoritative database, public origin, bucket
and instance label, and use an S3 identity with object GET only. Route
`/p/{slug}/snapshot/*` to that listener at the public edge and forward the
original Host. The ordinary server also serves the same routes for a
single-process installation.

An externally hosted copy of the shell uses the same URLs and assets.
Serve the checked-in HTML and scripts at the documented paths and use the
same host and route bindings for live JSON and gateway requests. A gateway
sharing a database with the server covers a process outage. A deployment
that must cover database or host outages needs an independently available
authoritative binding source, as described below.

## Private storage

Use a private bucket dedicated to snapshots. `S3SnapshotStorage` uses the
same signing crate and TLS stack as the backup job and rejects the backup
bucket name. Supply separate prefix-scoped credentials from operator
configuration. The reader needs object GET and the publisher needs object
PUT. Configure bucket lifecycle expiration for objects in
`public-snapshots/{instance}/`, including abandoned uploads and previous
object versions if versioning is enabled. Two days gives headroom for the
24-hour serving limit and storage lifecycle processing. Restores rotate a
database-specific storage namespace so that a restored revision cannot
reactivate an older generation.

For a page and revision, the publisher uploads an immutable object to
`{prefix}/{public_page_id}/{revision}/generations/{generation}` (where
`prefix` includes the instance path and database-specific namespace). It then atomically
replaces `{prefix}/{public_page_id}/{revision}/manifest.json`. The private
manifest stores the public page ID, revision, generation and capture time
as UTC Unix seconds. Its document index describes byte ranges and SHA-256
digests for the concatenated response bodies. A failed stage leaves the
previous manifest intact. If a manifest PUT reaches storage and its response
is lost, the pointer can advance to that complete generation.

The limits are 2,048 documents and 8 MiB of payload per generation,
512 KiB per private manifest and three attempts per S3 request. A successful
storage adapter requires atomic object replacement and read-after-write
consistency. The reader verifies each selected range and digest and checks
the active binding and deadline again before returning bytes.

## Gateway contract

An independent reader can implement `PublicationGate` and use the same
private storage and route contract. Its binding source must stay available
independently of the live origin and apply revocations before the management
operation acknowledges them. Resolve a fresh active revision for the trusted
host and slug even on cache hits. Fail closed if that lookup is unavailable,
and cap any internal cache lifetime at the remaining snapshot lifetime.
