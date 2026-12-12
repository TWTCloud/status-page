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

## Server integration

- Adapt P3-D's `resolve_page(host, Some(slug))` and `PagePublication` to
  `PublicationGate`. A missing binding maps to `Ok(None)`. Carry its
  globally unique public page ID, publication revision and visibility into
  `Publication`. The same-origin router expects `TrustedHost` from the
  public router's trusted authority middleware. Mount it behind the same
  client rate limiting as the other public routes.
- Enumerate scoped keys for active pages and implement
  `SnapshotProjection::capture` as one committed read. Serialize the
  `snapshot_documents` fields separately for the three required routes.
  Capture any additional archive pages, incident details and embed states
  using the same scoped transaction and live DTOs. This includes the route
  keys accompanying the serialized bodies. A set of independent live HTTP
  reads cannot supply a consistent capture.
- Advance the revision in the authorizing transaction for public changes
  that invalidate the copy. Include membership, publication and visibility
  changes, organisation suspension and reactivation, and any host binding
  changes that could reactivate older bytes. An old revision must never
  become current again. Adapt the incident `SnapshotSink` so
  `mark_dirty_in` fences the revision there, and `refresh_after_commit`
  calls `SnapshotJob::refresh_after_commit` with the scoped key and
  committed revision. Startup and the next minute tick recover missed
  wakeups. Refreshes coalesce by page.
- Construct one `SnapshotJob` per instance namespace, run `run_scheduled`
  with the service shutdown receiver and mount `job.reader().router()` when
  snapshots are configured. Feed `job.report()` into operator health.
  Success and failure timestamps are independent so one healthy page
  does not hide a different page's last publication failure.

## Private storage

Use a private bucket dedicated to snapshots. `S3SnapshotStorage` uses the
same signing crate and TLS stack as the backup job and rejects the backup
bucket name. Supply separate prefix-scoped credentials from operator
configuration. The reader needs object GET and the publisher needs object
PUT. Configure bucket lifecycle expiration for objects in
`public-snapshots/{instance}/`, including abandoned uploads and previous
object versions if versioning is enabled. Two days gives headroom for the
24-hour serving limit and storage lifecycle processing. Change the instance
namespace if restoring an older database could reuse publication revisions.

For a page and revision, the publisher uploads an immutable object to
`{prefix}/{public_page_id}/{revision}/generations/{generation}` (where
`prefix` is the instance path without a trailing slash). It then atomically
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
