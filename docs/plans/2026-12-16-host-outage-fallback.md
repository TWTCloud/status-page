# Host outage fallback: design and implementation plan

> **For agentic workers.** This is a design awaiting William's decisions
> (section 10). Do not start a task before the answers are recorded on the
> design pull request. Then open one pull request per task in section 9,
> tests first.

**Goal.** Cover the loss of the machine that hosts the server (planned
restart, power off, address or network cut, provider-wide outage) in three
levels. **Read:** every published page stays readable, read only, with its
frozen data and capture time, without human action. **Recovery:** the full
service (checks, notifications, administration) restarts on a second host
with a bounded data loss, and two servers are never active together.
**Signal:** the operator learns that the primary stopped answering.

**Architecture.** A second host runs three containers of the existing
image. (1) `status-page snapshot-gateway` in a new database-less mode
resolves pages from a signed *binding document* that the server publishes
in the private snapshot bucket. It serves the embedded skeleton, the frozen
copies, and `503` for live data. The public edge sends public `GET` and
`HEAD` routes to it when the primary does not answer. The server writes a
retraction to the binding document before the database commits it. (2) A
cold standby restores the newest verified backup when an operator decides,
claims the instance through a signed *ownership record* that fences the old
server, then serves everything. (3) A small watchdog instance checks the
primary and the fallback and receives a dead man's switch from the primary.

**Tech stack.** Existing dependencies only: Rust, axum, rusty-s3 with the
shared SigV4 signer, aws-lc-rs (Ed25519 and HKDF are in the crate already),
SQLite. No new crate, no JavaScript build chain, no second process in the
server container.

**Spec.** [All-in-one design](../design/all-in-one.md), sections 3, 5,
9.2–9.4 and 12; [frozen public snapshots](../../src/public_snapshot/README.md);
[scheduled backups](../operations/phase3-backups.md);
[Phase 3 plan, task 3.7](2026-12-11-phase-3-status-pages.md#task-37-frozen-public-fallback).
Sources for provider behaviour are listed in section 12 and cited as [S*n*].

## Constraints

- SQLite with one writer. No active-active, no shared database, no
  PostgreSQL backend.
- Snapshot contract unchanged: expiry 24 hours after `generated_at`,
  `no-store` on every snapshot response, generation pinning, limits of
  2,048 documents and 8 MiB per generation and 512 KiB per manifest, one
  empty `404` for missing, expired and revoked data, no secret in the bucket.
  Identities stay prefix-scoped: the gateway reads (object `GET`), the server
  keeps `GET` and `PUT` on its prefix and gains no `DELETE` or `LIST`.
- Revocation contract unchanged: every binding source applies a revocation
  before the management operation acknowledges it, and a gate that cannot
  establish an active binding fails closed.
- Generic: any S3-compatible storage with atomic replacement and
  read-after-write consistency, any CDN or DNS provider. A provider-specific
  piece is an optional adapter, documented as an example.
- Footprint: nothing new runs in the primary container; section 3 targets
  hold.
- Custom domains and bound hosts (section 9.3, phase 6) work in every mode.

## 1. What is covered today

Facts read in the code at release 1.2.0.

- **Publisher.** It refreshes every active page at startup and every 60 s
  (`src/public_snapshot/write.rs:14`, `:67-109`) and wakes after a public
  incident commit (`write.rs:53-64`, `src/store/phase3.rs:131-139`). It
  stages an immutable generation, then replaces the revision's manifest
  (`write.rs:156-179`, `src/public_snapshot/s3.rs:187-204`) under
  `public-snapshots/{instance}/{epoch}/{page}/{revision}/` (`s3.rs:68`,
  `:73-83`). Requests have three attempts, 8 s for `PUT` and 4 s for `GET`
  (`s3.rs:15`, `:107`).
- **Reader and gate.** The reader resolves the gate before reading storage
  and again before returning bytes (`src/public_snapshot/read.rs:93-100`,
  `:148-156`). Only a network failure or a 5xx allows the fallback
  (`read.rs:23-29`). Every snapshot response is `no-store` (`read.rs:230-235`).
  The only `PublicationGate` reads SQLite: published, not suspended pages and
  the `snapshot_epoch` setting (`src/store/public_status.rs:19-21`,
  `:1237-1245`).
- **Revocation.** Page edits, unpublishing, group and component changes,
  suspension, incident and maintenance changes advance
  `status_page.revision` in the same transaction
  (`src/store/migrations/0005_status_pages.sql:70-109`,
  `0006_incidents.sql:150-206`, `src/store/phase3.rs:131-139`). The gate
  reads the database on each request, so the commit itself fences older
  generations.
- **Gateway.** `status-page snapshot-gateway` opens the same database and
  instance key (`src/main.rs:281-291`) and serves the snapshot routes only
  (`src/http/mod.rs:89-96`, `src/http/public_pages.rs:42-46`). It covers a
  crash of the server process. It does not cover the machine.
- **Skeleton.** `readJson` maps a transport error or a status of 500 or more
  to `OriginUnavailable` (`web/public-status/status.js:640-656`). `loadPage`
  then reads `snapshot/manifest.json` under the page scope and shows the
  capture time (`status.js:675-701`). Expiry also applies to an open tab
  (`status.js:722-732`). The server serves the HTML only after a database
  lookup (`public_pages.rs:67-89`), so with the machine down the skeleton
  exists only in a cache or on another host.
- **Edge caching.** JSON has `s-maxage=60` and `CDN-Cache-Control: max-age=60`,
  300 s for history (`src/public_json/http.rs:344-349`); assets 60 s
  (`public_pages.rs:133-137`). Without a cache rule Cloudflare caches neither
  HTML nor JSON [S1].
- **Backups.** Hourly by default, 48 copies, each read back after upload
  ([backups](../operations/phase3-backups.md)). Restore needs an explicit
  object key (`src/main.rs:347-363`), works on an empty data directory
  (`src/backup/restore.rs:120-130`) and rotates the snapshot epoch
  (`src/backup/archive.rs:141-147`).
- **Signals.** `/healthz` answers 200 whenever the database answers, even
  when snapshots or backups fail (`src/http/mod.rs:123-145`). Notifications
  leave from the server itself, so its loss is silent.

## 2. Failures, today and after

Today assumes one machine running the server, the publisher, scheduled
backups, optionally the same-database gateway, and a CDN with the README's
cache rule. **V**: what a visitor sees. **C**: checks and notifications.
**T**: who is told.

| Failure | Today | After |
|---|---|---|
| Server process crash (restarted by the container policy) | **V** cached copy for up to 60 s, then the skeleton falls back to the frozen copy if the local gateway is routed, otherwise "data unavailable" until the restart. **C** stop for the seconds of the restart. **T** nobody. | **V** frozen copy, from the local gateway or from the fallback host. **C** unchanged. **T** watchdog, only if the outage exceeds about 3 minutes. |
| Planned restart for an upgrade | **V** as for a crash, for the restart and migrations. **C** paused; each monitor checks once on start (design 8.1, rule 9). **T** nobody. | **V** frozen copy from the fallback host. **C** unchanged. **T** nobody: the operator puts the watchdog's monitors in maintenance for N minutes. |
| Machine powered off | **V** cached copy for up to 60 s, then a CDN error page; the frozen copies sit in the bucket but nothing can read them. **C** all stop, including alerts about the operator's other services. **T** nobody. | **V** frozen copy with "data delayed since …", within the routing delay (3.3), for up to 24 h. **C** stop until the takeover, then resume on the standby (RTO, 5.2). **T** watchdog within about 3 minutes. |
| Machine address or network cut | As powered off; the process may keep checking and alerting if outbound traffic still flows. | As powered off. If the old server still reaches storage, it fences itself one cycle after the claim (5.3); otherwise the runbook isolates it. |
| Provider-wide outage of the machine | As powered off; the machine usually comes back alone afterwards. | As powered off, provided the second host, bucket and DNS or CDN are elsewhere. On return the old server reads the claim and stays fenced. |
| Snapshot bucket unavailable | **V** unchanged while the server is up; no copy if it also fails. **C** unchanged; `/healthz` stays 200 with an error string. **T** nobody. | **V** unchanged while the server is up. **C** unchanged. Retractions are refused, additive operations accepted (4.4). **T** watchdog (freshness verdict and fallback probe). |
| CDN unavailable | **V** page unreachable. **C** unchanged. **T** only if the operator monitors the public name. | Not covered: the fallback sits behind the same edge. **V** unchanged. **T** watchdog through its public-name check. |

## 3. Level 1: read during the outage

### 3.1 Options

**A. Second host running the gateway with an independent binding source.**
The gateway resolves `(host, slug)` from a signed binding document in the
private bucket (section 4) instead of the database. Variants of the binding
source:

- *Signed document in the private bucket* (chosen). The bucket is already a
  dependency of the fallback and is independent of the machine. One small
  object per instance, written by the only active server.
- *Read-only copy of the database* (rejected). A copy shipped with each
  backup lags by up to the backup interval, so a revocation acknowledged
  after the last copy is ignored. Continuous replication of SQLite is
  refused by section 12 of the design.
- *Writes pushed to the gateway's own store* (rejected). The gateway becomes
  a network write target, and a partition between server and gateway raises
  the same question as storage, with one more component.

The gateway reuses `SnapshotReader`, the storage adapter and the route
contract, so the security-critical checks (digest, size, expiry, second gate
resolution) stay one Rust implementation tested in CI.

**B. Reader at the CDN edge (for example a Worker).** A Worker can read a
private R2 bucket through a binding [S2] and can be uploaded as a plain ES
module through the API, without Wrangler [S3]. It removes the second machine
for level 1 and can route per request. Costs: a second implementation of the
gate, digest and expiry checks in JavaScript, kept in step with the Rust
reader through shared test vectors; one provider's runtime and bindings.
CI could test it with `node --test`, which the `page` job already runs
without a build chain (`.github/workflows/ci.yml:58-71`). Section 5 of the
design refuses a language runtime *in the image* and allows our own small
JavaScript *in the browser*; it does not address hand-written JavaScript
running outside both. That is William's call: question Q1.

**C. Public copies served by the CDN from a public bucket.** Rejected against
the anti-goals of section 3 and the snapshot contract:

- *Expiry.* A public object stays readable until deleted. Lifecycle rules
  count in days and their deletion is asynchronous, "days or even weeks"
  late on Amazon S3 [S4]. The server-side 24-hour limit and its uniform 404
  would rest on the visitor's script only.
- *Revocation.* Without a gate, revocation means deleting objects before
  acknowledging, then purging edge caches through a provider API; R2 notes
  that its custom-domain cache can serve deleted objects [S5]. A generation
  URL seen once stays fetchable until both happen.
- *Integrity.* The script cannot check manifest digests without new code,
  and staged generations are public before their manifest commits.
- *Routing.* Mapping a host and slug to bucket keys needs per-provider rewrite
  rules, including for bound hosts.

### 3.2 Hosting the skeleton during the outage

| Option | Assessment |
|---|---|
| Served by the gateway on the fallback host (recommended) | The assets are embedded in the binary. HTML is served only for a bound `(host, slug)`, like the live route. No release skew between skeleton and JSON. |
| Static deployment on a CDN | Optional. Requests to Workers static assets are free and unlimited on Cloudflare [S6]. It must be redeployed with every release and answers 200 for unknown slugs (the script then shows "unavailable"), as an externally hosted copy does today. |
| Stale edge cache | Not relied upon. The server sends no `stale-if-error`; Cloudflare honours it for 500, 502, 503 and 504 [S7], and it would let stale live JSON outlive the 24-hour limit. Always Online serves a stale copy or an Internet Archive copy when the origin is unreachable [S8]: live JSON served that way would look current, without the delayed-data notice and past 24 hours. Keep Always Online off for status hosts. |

### 3.3 Routing requests to the fallback

The contract for any edge: public `GET` and `HEAD` routes (`/`, `/history`,
`/incidents/*`, `/p/*`, `/public-status/*`, `/snapshot/*`, the JSON and
derivative routes) go to the fallback host when the primary fails to connect,
times out or answers 5xx. Administration, API and agent routes never go to
the gateway. The edge must not cache the gateway's `503` (it sends
`no-store`) and must not turn errors into redirects: the skeleton fetches with
`redirect: "manual"` and treats a redirect as a plain failure, without the
fallback (`status.js:645-651`).

| Mechanism (example) | Switch delay | Cost | Provider tie |
|---|---|---|---|
| Per-request origin failover at the CDN (CloudFront origin group) | Every request tries the primary first; defaults wait up to 30 s (3 attempts × 10 s), configurable down to 1 attempt × 1 s [S9][S10]. Connection failure fails over only if 503 is a failover code, timeout only if 504 is [S9]. `GET`, `HEAD`, `OPTIONS` only [S9]. | No separate origin-group fee found on the pricing page; flat-rate plans include failover only in Premium [S11]. Not verified for pay-as-you-go. | CDN configuration. |
| CDN load balancer with health monitors (Cloudflare Load Balancing) | Monitor interval × consecutive failures; minimum interval 15 s or 60 s on Pro (the two official pages disagree), 10 s on Enterprise [S12][S13]. Zero-downtime failover retries once on 521, 522, 523, 525 or 526 if another healthy endpoint exists [S14]. | Add-on, price shown only in the dashboard [S15]. Not verified. | CDN configuration. |
| Health-checked DNS failover (Route 53) | Checks every 10 s or 30 s, default threshold 3 [S16], then record TTL and resolver and browser caches. End-to-end time not stated by the documentation. | $0.75 a month per non-AWS endpoint, $2.00 more for HTTPS, string matching or the 10 s interval [S17]. | DNS provider. The second host needs valid certificates in advance (3.4). |
| Edge function routing (option B) | Per request. | Workers: 100,000 requests a day free; paid from $5 a month with 10 million requests [S18]. | Provider runtime; policy question Q1. |

### 3.4 Recommendation and operating cost

Adopt **option A**. The fallback host runs `status-page snapshot-gateway` in
binding mode, which serves the skeleton, frozen copies in path and bound-host
forms, `503 no-store` for live JSON and derivatives, and its own `/healthz`
(6.2). Route with what the edge already offers. Behind a CDN use per-request
failover or a health-checked load balancer for public routes. Without a CDN
use health-checked DNS failover; the second host then needs certificates
issued before the outage, through DNS-01 validation, which does not depend on
where the A records point [S19], or copied from the primary. When phase 6 adds
the `ask` endpoint for on-demand certificates (design 9.3), the gateway
answers it from the binding document, so bound hosts can obtain certificates
on the second host too (a 2xx authorises issuance [S20]).

Gateway settings (no database, no instance key, no mail settings):

```json
{
  "listen": "0.0.0.0:8788",
  "public_origin": "https://status.example.com",
  "trusted_proxies": ["192.0.2.0/24"],
  "snapshot": {
    "gate": "bindings",
    "verify_key": "ed25519:<public key printed by status-page snapshot-key>",
    "s3": {
      "endpoint": "https://storage.example.net",
      "bucket": "example-public-snapshots",
      "region": "example-1",
      "instance": "example-instance",
      "credentials_file": "/etc/status-page/snapshot-reader.json"
    }
  }
}
```

Operating cost: one small virtual machine at another provider or region
(about 1 vCPU and 1 GiB of memory, shared with levels 2 and 3); storage
`GET` requests, six per frozen document during an outage plus the gateway's
health probe (about 260,000 a month at one probe a minute); the routing
mechanism's price above. No new subscription if the CDN in use already
offers failover.

## 4. Independent binding source and revocation

### 4.1 Objects in the private bucket

```text
public-snapshots/{instance}/owner.json                 ownership record (5.3)
public-snapshots/{instance}/{epoch}/bindings.json      binding document of one epoch
public-snapshots/{instance}/{epoch}/{page}/{revision}/ existing manifests and generations
```

Page IDs and epochs match `[a-z0-9-]`
(`src/public_snapshot/projection.rs:112-118`) and the new names contain a
dot, so they cannot collide. Each new object, and each manifest once signed,
is an envelope `{"payload": "<base64url JSON>", "signature": "<base64url>"}`,
which avoids JSON canonicalisation. The binding payload:

```json
{
  "format": 1,
  "epoch": "<snapshot_epoch>",
  "sequence": 1042,
  "written_at": 1765900000,
  "bindings": [
    {"host": "status.example.com", "slug": "main", "page_id": "example-page",
     "revision": 17, "unlisted": false}
  ],
  "retracted": {"example-page": 15}
}
```

`bindings` lists only what may be served. Path-mode pages use the authority
of `public_origin`; a bound host uses its own name and its page's slug.
`retracted` maps a page to the first revision that contains its latest
retraction; it is the revocation journal used after a restore (5.5) and
keeps entries for the backup retention horizon (interval × copies). The
document is limited to 1 MiB, about 5,000 bindings; a hosted instance beyond
that shards by host hash, outside this plan.

**Signatures.** The server derives an Ed25519 key pair from the instance key
with HKDF-SHA256 and a fixed label, and signs each binding document,
ownership record and snapshot manifest, with a domain-separation prefix per
object type. The gateway holds only the public key, printed by a new
`status-page snapshot-key` command. A storage write identity alone can then
neither alter what the fallback serves nor forge a takeover.

### 4.2 Gate contract

`BindingGate` implements `PublicationGate`. For each `resolve_page(host, slug)`:

1. `GET owner.json`, verify its signature, read epoch `E`.
2. `GET {E}/bindings.json`, verify signature, `epoch == E`, size, and a
   `sequence` not lower than the highest this process has seen for `E`.
3. Look up the lower-case host and the slug exactly.
4. Found: return `Publication::new(page_id, revision, unlisted)` with storage
   epoch `E`. Absent: `Ok(None)`, hence 404. Any storage, parse or signature
   error: `Err`, which the reader turns into 404 (`read.rs:79-83`).

No internal cache: the reader calls the gate twice per request
(`read.rs:93`, `:149`), which makes six `GET` requests per frozen document.
The path is used only during outages. A cache would delay revocations by its
lifetime and the fence would then have to wait that long before
acknowledging; not proposed.

### 4.3 Writes, the fence and the allow-list

One async *binding lock* in the server serialises every write of
`bindings.json`.

- **Refresh** (publisher, each cycle and after commits). Under the lock,
  after committing the manifest of `(page, revision)`, re-read the page's
  publication in SQLite. If the revision still matches, bind it. Drop
  bindings of pages no longer published. `PUT` only when something changed.
- **Fence** (retraction). Before the write transaction, under the lock:
  remove the bindings of every page of the organisation, set
  `retracted[page]` to its current revision + 1, `PUT bindings.json`. Then
  run the transaction, release the lock and acknowledge. The publisher
  rebinds after the next generation: seconds after an incident commit, at
  most 60 s otherwise. Pages the operation did not touch are dark for that
  time, which fails closed by design.
- **Additive operations** skip the fence. They cannot withdraw a published
  byte, so the fallback may keep the previous, timestamped generation until
  the refresh. The allow-list: incident `Create`, `PostUpdate`, `Publish`,
  `Resolve` and `Announce` (`src/store/incidents/mod.rs:223-233`); incident
  templates; maintenance start and end (`src/admin/maintenance/repo.rs:479-487`);
  page publish (`src/store/pages/repo.rs:72-92`).
- **Everything else that can advance a revision fences:** page update,
  unpublish and delete; group, component and override changes; incident
  `Edit` and `Withdraw`; maintenance edit, delete and target changes;
  deleting a monitor or changing its parent; the organisation time zone;
  organisation suspension and deletion; removing a custom domain (phase 6).
- Engine, retention, scheduler and agent writes never fence: component
  state is not part of the revision and they withdraw no published text.

The fence covers the whole organisation because the exact set of affected
pages is known only inside the transaction, through triggers, and the single
writer thread must not wait on the network (`src/store/mod.rs:158-190`).
Conditional writes are not required: the lock is in-process and section 5.3
guarantees one active writer.

### 4.4 Storage unreachable during a retraction

**Decision: refuse the operation; nothing is written.** The fence has a
deadline of 10 s and two attempts. On failure the API answers `503` with the
RFC 9457 problem `fallback_revocation_unavailable` and `Retry-After: 60`.
The interface says: "The fallback copy could not be withdrawn, so this change
was not saved. The live page is unchanged. Try again in a minute." The live
page is unchanged and so is the fallback. Additive operations still succeed,
so incident communication continues during a storage outage. `/healthz` and
the watchdog report the storage problem.

Committing anyway and fencing later would leave a window in which the
fallback serves withdrawn content if the server dies, which the contract
forbids. Waiting without a deadline would block the administrator
indefinitely.

**Break-glass** for a retraction that cannot wait (text published by
mistake): the operator first removes the fallback from the edge routing, then
sets `snapshot.independent_gate` to `"detached"` and restarts. The server
then skips fences and `/healthz` reports the detached state. To re-attach,
set `"on"`, restart, wait until `/healthz` shows the binding document
rewritten after the restart, then restore the routing. Question Q2.

## 5. Level 2: recovery on a second host

### 5.1 Modes

| Mode | What happens | Assessment |
|---|---|---|
| Manual | The operator follows a runbook with raw commands. | Slow and error-prone at night. |
| **Assisted (recommended)** | The watchdog alerts; the operator decides; two commands restore, claim and fence; the routing switches. | A human weighs the data loss and makes sure the old server is isolated; the tool enforces single ownership. |
| Automatic | The watchdog promotes the standby after N minutes. | Two sites cannot tell a dead primary from a partition without a third vote; a false positive gives two active servers and diverging databases. Level 1 keeps pages readable for 24 hours, which leaves time for a human. |

Active-active or a shared database is not needed: assisted recovery meets
the targets below, and a quorum would need a third site and a replicated
store that the design excludes.

### 5.2 Targets

- **RPO** equals the backup interval: 1 hour by default. For a professional
  service set `interval_seconds: 900` with `retain: 192` (two days), an RPO
  of 15 minutes. Each run uploads and reads back the compressed copy, so
  transfer is twice the compressed size per interval; check the database
  size first. Lost in the window: heartbeats, incidents and administrative
  changes after the last verified copy, and agent results acknowledged by the
  old server. Retractions in the window are handled in 5.5.
- **RTO** from the operator's decision: 15 minutes (restore, an estimate to
  measure in drills; a 120 s claim delay; routing in 1 to 5 minutes). From
  the failure: detection in about 3 minutes, plus the operator's response
  time, plus 15 minutes; target 1 hour in staffed hours. Hard limit: 24 hours,
  after which the frozen copies expire and pages show "data unavailable".

### 5.3 One active server

`owner.json` holds `{instance, epoch, claimed_at}`, signed (4.1). Rules, all
active when `snapshot.independent_gate` is `"on"`:

1. `status-page restore` marks the restored database *claim pending*, where
   it already rotates the epoch (`src/backup/archive.rs:141-147`).
2. At startup the server reads `owner.json` before starting the engine, the
   notification outbox, the publisher and the backup job:
   - claim pending: write `owner.json` for its epoch, clear the mark, wait
     120 s (two publish cycles), then start. A claim needs storage; if
     storage is unreachable the server stays fenced and retries each minute;
   - owner epoch equals its own: start;
   - another valid owner and no claim pending: fenced mode. A standby
     started by mistake on an empty volume is in this case, because
     migrations create a new random epoch
     (`src/store/migrations/0006_incidents.sql:186`);
   - no `owner.json`: first use of the feature; write it and start;
   - storage unreachable: start. A storage outage must not stop monitoring.
3. Every publish cycle re-reads `owner.json`. A valid record for another
   epoch switches to fenced mode at once.
4. **Fenced mode:** engine, outbox, publisher, backup job and agent routes
   stop; administration, API and every public route, frozen copies included,
   answer `503` with the problem `instance_fenced`, because the fenced
   database may still hold content retracted on the new owner. `/healthz`
   answers `503` with `"owner": "other"`. Only an operator leaves this mode,
   by restoring or by removing the server.

Anything the old server writes before it fences itself lands under its own
epoch, which the gateway ignores once the owner record names the new one.
The operator enables the feature on the primary before installing the
standby, so the record exists before any standby can start.

**Residual risk.** An old server that reaches notification targets but not
storage keeps checking and alerting until someone isolates it. The runbook
therefore isolates first, and automatic takeover is not recommended.

### 5.4 Takeover (assisted)

Prepared beforehand by the operator's deployment: the standby container
(stopped), its settings, the instance key, a backup restore identity (`GET`
and `LIST` on the backup prefix), the server's snapshot identity,
certificates for the public names and the routing.

1. Confirm: watchdog alert, frozen page served, primary unreachable from two
   vantage points.
2. Isolate the old server if its provider answers (power off, detach the
   network or stop the container). If it does not answer, continue: rule 5.3
   fences the old server when it returns and reaches storage.
3. On the standby: `status-page restore --latest` (new, task H3) restores the
   newest verified copy and prints its time, the data-loss boundary.
4. Start the server. It claims, reconciles retractions (5.5), waits 120 s,
   then checks and notifies.
5. Send all routes to the standby. The gateway stays the fallback for
   public routes.
6. Verify `/healthz`, `owner: self`, a test notification and agent
   reconnection. Optionally publish an incident that names the monitoring gap
   and the lost period.

### 5.5 Retractions made after the backup

A restored copy can contain content retracted after it was taken, and the
restored server would serve it live. This gap exists today. When claiming,
the server reads the previous owner's signed `bindings.json`. Every page whose
`retracted[page]` exceeds the restored revision returns to draft. The audit
log and `/healthz` (`held_pages`) record it, and an administrator reviews and
publishes it again. Revisions are comparable because the old server continued
from the restored revision. Pages with only additive changes since the backup
stay published. The new owner's first binding document carries the previous
`retracted` entries forward.

### 5.6 Failback

1. Repair the primary machine. Its server stays fenced (5.3) or stopped.
2. Choose a window; the fallback serves frozen copies throughout.
3. Stop the standby server, run `status-page backup PATH` on its database,
   record the SHA-256 and copy the file to the primary over a private channel.
4. On the primary: `status-page restore PATH --sha256 HEX`, then start. It
   claims and waits 120 s.
5. Route everything back. The standby stays stopped and, if started, fenced.

Failback loses no data. Checks and administration pause for the window.

## 6. Level 3: signal

### 6.1 What the tool already does

- **Agents** queue results on disk and only log when the server is
  unreachable (`src/agent/mod.rs:278`). They have no channel of their own.
- **Notifications and webhooks** leave from the server, so they fall silent
  with it.
- **Collector offline alerts** after 90 s (`src/collector_contract.rs:33`):
  the server watches agents, not the reverse.
- **Push monitors** turn DOWN when no push arrives within the interval
  (`src/engine/push.rs:32-75`). An HTTP monitor can `POST` with headers and a
  body (`src/monitor/mod.rs:123-133`). Two instances can therefore run a dead
  man's switch with no new code.
- **`/healthz`** gives timestamps but no verdict and stays 200
  (`src/http/mod.rs:123-145`), so an external check cannot alert on stale
  snapshots or backups.

### 6.2 Recommendation

A watchdog instance on the second host: the same image, its own volume, key
and notification channels, its administration not exposed publicly. It
needs no snapshot or backup storage.

1. HTTP monitor on the primary's `/healthz` every 60 s, 2 retries.
2. Push monitor fed by an HTTP monitor on the primary that posts every 60 s
   with a bearer token. It proves the primary's engine and outbound path,
   which a healthy `/healthz` alone does not.
3. JSON query on the gateway's `/healthz` (task H6): owner and binding
   signatures valid, binding document age, and the age of a canary page's
   manifest read through the gate. It proves the fallback end to end.
4. JSON query on the primary's `/healthz` freshness verdicts (task H2):
   `snapshot.state` and `backup.state`.
5. Mutual check: the primary monitors the watchdog's `/healthz`.

Optional third opinion outside both hosts: an external uptime service or the
routing provider's health-check notifications. The watchdog's channels must
not depend on the primary (their own mail relay credentials or a push
service). Expected alert delay: 2 to 3 minutes. Cost: one more small
container on the second host.

## 7. Security analysis

**Exposed surfaces.**

| Surface | Exposure | Contents |
|---|---|---|
| Gateway (fallback host) | Public `GET` and `HEAD`, per-client rate limit (`src/public_json/http.rs:87-92`, `:139-150`), uniform 404 | No database, no instance key, no notification secret. |
| Watchdog | Its push endpoint only, reachable by the primary | Its own database and channel secrets. |
| Standby | Not exposed until promotion | Instance key, restore identity, snapshot identity. |
| Private bucket | Signed requests only | Published bytes, binding document, ownership record. |

**Identities.**

| Identity | Holder | Rights |
|---|---|---|
| Server snapshot identity | Primary; standby (stored, used after its claim) | `GET` and `PUT` on `public-snapshots/{instance}/*`, unchanged |
| Gateway reader | Fallback host | `GET` on the same prefix |
| Backup service | Primary | Unchanged ([backups](../operations/phase3-backups.md)) |
| Backup restore | Standby | `GET` and `LIST` on the backup prefix |
| Instance key | Primary, standby | File with mode `0600`; never mounted in the gateway or watchdog containers |
| Snapshot verify key | Gateway | Public key, not a secret |
| Watchdog push token | Primary, sealed in its database as a monitor header | Push to one monitor |

**Someone who reads the bucket** sees the published bytes of every retained
generation, including revoked and expired ones until lifecycle removal,
which can lag "days or even weeks" on Amazon S3 [S4]: the snapshot
README's two days are a lower bound. They also see the binding document
(host names, slugs including those of unlisted pages, public page IDs, revisions, the
retraction journal) and the ownership record. No secret, monitor target or
internal name. The slugs of unlisted pages are new exposure: today the object
keys reveal page IDs only.

**Someone who can write to the bucket** can today forge a manifest and a
generation, whose digests are self-declared, and so publish anything on the
fallback during an outage. Signed manifests, binding documents and ownership
records remove forgery. What remains is replaying an older signed object of
the current epoch, which can re-bind a retracted page during an outage. The
gateway's in-memory sequence guard limits it; the write identity lives only on
the primary and the standby.

**Someone who reaches the gateway** gets what the live router gives: the
existence of published pages and their public data. Compromising the fallback
host yields the reader identity, hence what a bucket reader sees.

**Takeover forgery.** The ownership record is signed with a key derived from
the instance key, so a storage identity cannot fence the primary.

**Compromising the standby** equals compromising the primary (instance key,
restore identity). Harden it the same way.

## 8. Test plan

**In CI** (each test written first, in the task that owns it):

- `bound_host_snapshot_routes` (H1): root `/snapshot/*` on a bound host
  equals `/p/{slug}/snapshot/*`; the skeleton test covers the bound-host
  fallback.
- `healthz_reports_freshness` (H2): `stale` after three missed publish
  cycles or two missed backup intervals; the HTTP status stays 200, so the
  image's health check (`src/http/mod.rs:149-167`) still measures the
  database only.
- `restore_latest_picks_newest_verified` (H3), against the loopback storage
  used by `tests/phase3_backup.rs`.
- `signed_objects_round_trip`, `tampered_manifest_is_not_served`,
  `binding_gate_matches_database_gate` (H4): for a fixture of pages, hosts,
  unlisted and suspended organisations, both gates resolve the same way.
- `retraction_fences_before_commit`, `fence_failure_refuses_and_keeps_database`,
  `additive_change_keeps_previous_binding`, `stale_refresh_cannot_rebind`,
  `every_management_write_is_classified` (H5). The last one walks the route
  inventory used by the section 9.4 test and fails on a mutating route that
  is neither fenced nor allow-listed.
- `gateway_without_database_serves_frozen_page`, `gateway_fails_closed`
  (storage error, missing owner, bad signature, older sequence) and
  `live_routes_answer_503_no_store` (H6).
- `restore_claim_fences_previous_owner`, `foreign_owner_fences_running_server`,
  `storage_outage_does_not_stop_engine`, `fresh_volume_starts_fenced`,
  `retraction_after_backup_holds_page` (H7).

**On real machines** (a staging pair; repeat each quarter and after any
routing change; record the measured times in the runbook):

1. Power off the primary: measure the time to the frozen page through the
   chosen routing, and the alert delay.
2. Drop the primary's traffic with a firewall rule while the process runs:
   after the takeover, check it fences itself within two cycles once storage
   is reachable again.
3. Full takeover and failback: measure the restore time for the real database
   size and the total RTO.
4. Block egress to the bucket: retraction refused with the documented
   message, incident update accepted, watchdog alert.
5. Break-glass detach and re-attach.
6. Leave a frozen page open across a real expiry once (the CI already covers
   expiry with a fake clock).

## 9. Implementation tasks

| PR | Task | After | Files | Tests first |
|---|---|---|---|---|
| H1 | Bound-host snapshot routes: `/snapshot/*` resolves the bound page | — | `src/public_snapshot/read.rs`, `src/http/public_pages.rs`, `tests/phase3_snapshot.rs`, `web/public-status/README.md` | `bound_host_snapshot_routes` |
| H2 | Freshness verdicts in `/healthz` | — | `src/http/mod.rs`, `src/public_snapshot/mod.rs`, `src/backup/mod.rs`, `tests/service.rs`, README | `healthz_reports_freshness` |
| H3 | `status-page restore --latest` | — | `src/backup/{restore,s3}.rs`, `src/main.rs`, `tests/phase3_backup.rs`, `docs/operations/phase3-backups.md` | `restore_latest_picks_newest_verified` |
| H4 | Signing key, signed envelopes, binding document refresh, `snapshot-key` command, setting `snapshot.independent_gate` (`off` by default) | — | `src/crypto.rs`, `src/public_snapshot/{bindings.rs (new),mod.rs,write.rs,read.rs,s3.rs}`, `src/settings.rs`, `src/main.rs`, `tests/host_fallback_bindings.rs` (new) | H4 tests in section 8 |
| H5 | Fence before commit and the allow-list | H4 | `src/store/{pages/repo.rs,incidents/repo.rs,phase3.rs}`, `src/admin/maintenance/repo.rs`, monitor and organisation write paths, `src/http/manage_*.rs` (problem mapping), interface messages and catalogues, `tests/host_fallback_fence.rs` (new) | H5 tests |
| H6 | Database-less gateway (`snapshot.gate = "bindings"`): `BindingGate`, skeleton, `503` live routes, `/healthz`, settings without data directory or key | H4, H1 | `src/public_snapshot/bindings.rs`, `src/http/{mod.rs,public_pages.rs}`, `src/main.rs`, `src/settings.rs`, `tests/host_fallback_gateway.rs` (new) | H6 tests |
| H7 | Ownership record, claim, fenced mode, restore reconciliation | H4, H3 | `src/backup/archive.rs`, `src/main.rs`, `src/public_snapshot/write.rs`, engine and outbox start gate, `src/http/mod.rs`, `tests/host_fallback_owner.rs` (new) | H7 tests |
| H8 | Documentation: `docs/operations/host-failover.md` runbook, README sections, the snapshot README's gateway contract, `examples/` settings | H5, H6, H7 | documentation only | — |

H1, H2 and H3 are independent of everything else. H5, H6 and H7 can proceed
in parallel after H4; H6 and H7 both edit `src/main.rs` and H2 and H7 both
edit `src/http/mod.rs`, so the later pull request rebases. No migration is
needed: the claim mark is a row in the
existing `setting` table.

**Operator deployment (outside this repository), described generically:**

- A second host at another provider or region, with a clock synchronised by
  NTP (expiry depends on it), running the gateway and the watchdog, with the
  standby container installed but stopped.
- Storage: the gateway's `GET`-only identity on the snapshot prefix; the
  standby's restore identity; the lifecycle rule of the snapshot README.
- Secrets on the standby: instance key, restore identity, server snapshot
  identity. Secrets on the watchdog: its own key and channel credentials.
  The gateway gets the public verify key only.
- Settings: `snapshot.independent_gate: "on"` on the primary; backup
  `interval_seconds: 900` and `retain: 192`; the gateway file of section 3.4.
- Routing: the failover rule of section 3.3 for public routes; certificates
  for the public names on the second host when DNS failover is used; Always
  Online off; no redirect on errors.
- Monitoring: the watchdog monitors of section 6.2, the primary's push
  monitor and its check of the watchdog, maintenance windows around planned
  upgrades.
- The drills of section 8 and the runbook of H8.

## 10. Open questions for William

**Q1. Is a hand-written JavaScript module deployed outside the image (an edge
Worker, option B) compatible with the dependency policy of section 5?**
Recommended answer: not for now. Option A covers the need on any provider
with one Rust implementation of the gate. If the second machine becomes the
main cost, revisit B as an optional adapter. It would be tested with
`node --test` against shared vectors, live in its own directory and stay out
of the image.

**Q2. While storage is unreachable, should a retraction be refused, with
break-glass by detaching the fallback?** Recommended answer: yes, as in
section 4.4. Incident creation and updates stay possible, and the contract
is not weakened.

**Q3. Is the allow-list of additive operations acceptable (incident create,
update, publish, resolve, maintenance announce, start and end, page
publish)?** Recommended answer: yes. Keep it short and let the
classification test reject any new unclassified write.

**Q4. Should takeover be assisted rather than automatic?** Recommended
answer: assisted, for the reasons of section 5.1. Revisit automatic takeover
only with a third independent vote.

**Q5. Which RPO for a professional service: 15 minutes or the 1-hour
default?** Recommended answer: keep 1 hour as the product default and set
`interval_seconds: 900` in the operator's deployment after checking the
database size.

**Q6. Should manifests, binding documents and ownership records be signed
with a key derived from the instance key?** Recommended answer: yes. Without
it a storage write identity could fence the primary or deface the fallback.
The cost is one small module and no new dependency.

**Q7. May the standby keep the instance key at rest on the second host?**
Recommended answer: yes, with the same protection as the primary. Fetching
it from an offline store at takeover lengthens the RTO when it matters most.

**Q8. Is exposing the slugs of unlisted pages to a bucket reader
acceptable?** Recommended answer: yes. The bucket is private and holds the
published bytes of those pages already; hashing slugs would add a secret to
the gateway for little gain.

**Q9. Should a CDN outage be covered (DNS records that bypass the CDN)?**
Recommended answer: no, not in this plan. It doubles the certificate and
routing work for a rarer failure.

## 11. Gaps between code and documentation found while reading

1. **Bound-host fallback has no route.** On a bound host the skeleton uses an
   empty scope (`status.js:61-69`) and requests `/snapshot/manifest.json`
   (`status.js:685`), but the reader mounts only `/p/{slug}/snapshot/*`
   (`read.rs:64-70`). `web/public-status/README.md:22-24` asks the operator
   for an edge alias. Latent until phase 6, because no `HostBindings`
   implementation exists yet. Task H1.
2. **A restore can serve retracted content again** (5.5): no record of
   post-backup retractions survives the loss of the database. Task H7.
3. **`/healthz` stays 200** when snapshot publication or backups fail
   (`src/http/mod.rs:123-145`). Task H2.
4. **Restore needs an explicit object key**, with no way to select the newest
   verified copy (`src/main.rs:347-363`). Task H3.
5. **Lifecycle timing.** The snapshot README calls two days enough headroom
   for lifecycle processing (`src/public_snapshot/README.md:84-89`); Amazon
   S3 documents deletions that lag days or weeks [S4]. Serving is unaffected
   (the gate enforces 24 hours); only a bucket reader sees older bytes. H8
   corrects the wording.
6. **The footer widget has no frozen fallback**
   (`web/public-status/widget.js:21-26`, `:46-48`). Out of scope; noted for a
   later task.
7. **An open tab never refreshes live data** (`status.js:743-788`, run once
   at `status.js:799`), so a visitor who opened the page before the outage
   keeps the last live data without the delayed-data notice until reloading.
   Out of scope; noted.

## 12. Sources

Official documentation read on 2026-12-16.

- [S1] Cloudflare, [default cache behavior](https://developers.cloudflare.com/cache/concepts/default-cache-behavior/)
- [S2] Cloudflare, [R2 Workers API reference](https://developers.cloudflare.com/r2/api/workers/workers-api-reference/)
- [S3] Cloudflare, [multipart upload metadata](https://developers.cloudflare.com/workers/configuration/multipart-upload-metadata/)
- [S4] AWS, [lifecycle expiration considerations](https://docs.aws.amazon.com/AmazonS3/latest/userguide/lifecycle-expire-general-considerations.html) and [transition or expiration delay](https://docs.aws.amazon.com/AmazonS3/latest/userguide/how-to-set-lifecycle-configuration-intro.html)
- [S5] Cloudflare, [R2 consistency](https://developers.cloudflare.com/r2/reference/consistency/)
- [S6] Cloudflare, [static assets billing and limitations](https://developers.cloudflare.com/workers/static-assets/billing-and-limitations/)
- [S7] Cloudflare, [origin Cache-Control](https://developers.cloudflare.com/cache/concepts/cache-control/)
- [S8] Cloudflare, [Always Online](https://developers.cloudflare.com/cache/how-to/always-online/)
- [S9] AWS, [CloudFront origin failover](https://docs.aws.amazon.com/AmazonCloudFront/latest/DeveloperGuide/high_availability_origin_failover.html)
- [S10] AWS, [CloudFront origin settings](https://docs.aws.amazon.com/AmazonCloudFront/latest/DeveloperGuide/DownloadDistValuesOrigin.html)
- [S11] AWS, [CloudFront pricing](https://aws.amazon.com/cloudfront/pricing/)
- [S12] Cloudflare, [Load Balancing limitations](https://developers.cloudflare.com/load-balancing/reference/limitations/)
- [S13] Cloudflare, [create a monitor](https://developers.cloudflare.com/load-balancing/monitors/create-monitor/)
- [S14] Cloudflare, [adaptive routing](https://developers.cloudflare.com/load-balancing/understand-basics/adaptive-routing/)
- [S15] Cloudflare, [Load Balancing overview](https://developers.cloudflare.com/load-balancing/)
- [S16] AWS, [Route 53 health of endpoints](https://docs.aws.amazon.com/Route53/latest/DeveloperGuide/dns-failover-determining-health-of-endpoints.html) and [health check values](https://docs.aws.amazon.com/Route53/latest/DeveloperGuide/health-checks-creating-values.html)
- [S17] AWS, [Route 53 pricing](https://aws.amazon.com/route53/pricing/)
- [S18] Cloudflare, [Workers pricing](https://developers.cloudflare.com/workers/platform/pricing/)
- [S19] Let's Encrypt, [challenge types](https://letsencrypt.org/docs/challenge-types/)
- [S20] Caddy, [on-demand TLS](https://caddyserver.com/docs/caddyfile/options#on-demand-tls)
- Also read: AWS, [S3 consistency model](https://docs.aws.amazon.com/AmazonS3/latest/userguide/Welcome.html)
  and [conditional writes](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html);
  Cloudflare, [CDN-Cache-Control](https://developers.cloudflare.com/cache/concepts/cdn-cache-control/)
  and [R2 S3 API](https://developers.cloudflare.com/r2/api/s3/api/);
  [RFC 9111](https://www.rfc-editor.org/rfc/rfc9111) (no-store, serving
  stale); [RFC 5861](https://www.rfc-editor.org/rfc/rfc5861);
  [RFC 9213](https://www.rfc-editor.org/rfc/rfc9213).

**Not verified:** the price of Cloudflare Load Balancing (dashboard only);
any CloudFront origin-group fee on pay-as-you-go pricing; the minimum monitor
interval on the Cloudflare Pro plan (two official pages disagree); whether a
load balancer can be the fallback origin of Cloudflare for SaaS; conditional
write support on other S3-compatible stores (not required by this design);
Route 53's end-to-end failover time; restore duration for a given database
size (to be measured); virtual machine prices.
