# Server choices of 2026-12-23: plan and handoff

Branch `feat/choix-serveur-1.4`, started from `origin/main` 5f3c4d8. Decisions recorded on
2026-12-23 by William. The administration console redesign, the home page, the place of
maintenance announcements, the "Édité par TWT Cloud" mention and any stable promotion are out of
this lot.

## Planned

### 1. Setup code in clear text

The first setup code is one field of a JSON log line. Add the plain line `Code de démarrage : …`
on the same stream and under the same log level, without writing the code anywhere else. Keep the
`setup_code` JSON event: the image tests and existing instructions read it.

### 2. Reason of a failed update

When the previous version is restored, the update program records why in
`.docker-update/progress.json` and the updates page shows it in English or French. The reason is a
stable code, never a Docker or SQLite message. It is added to the file as an optional field, so
older servers ignore it and unknown codes are not shown.

The update program comes from the target image and the page from the restored server: the reason
appears from the first installed version that knows the field.

### 3. Configurable confirmation of sensitive actions

Decided by William on 2026-12-23:

- One value for the instance, set by a platform administrator in the platform settings: none,
  password, verification code, or both. There is no automatic value.
- The default is the password alone, even for an account with two-factor authentication.
- Two-factor authentication at sign-in does not change. The five-minute validity does not change.

Before this lot, a confirmation took the password and a TOTP or recovery code, so an account
without two-factor authentication could not create a token or pair a collector unless it had a
linked OpenID Connect provider.

Rules that follow from it:

- A linked OpenID Connect provider still confirms, in every mode.
- Changing or disabling one's own two-factor authentication keeps asking for the password and the
  code, and linking a provider keeps asking for every factor of the account. Only an account with
  neither a password it signs in with nor a second factor may rely on a confirmation from the last
  five minutes.
- The rule is changed under the rule itself, is recorded in `platform_audit_event`, and ends every
  confirmation given under the previous one. The session is read again in the transaction that
  writes it.
- The choice is a `setting` row, not a column of `platform_settings`: no migration, so backups and
  a return to the previous version keep working.
- An account with no password and no provider able to confirm (trusted proxy or Cloudflare Access
  only) is neither locked out more than before nor excused: it sets a password with “Forgot
  password”, which needs mail and local sign-in, or an administrator chooses “none” for everyone.

### 4. Update collectors from the server (separate pull request)

Added by William on 2026-12-23, after points 1 to 3: an **Update** button per collector and an
**Update all** button on **Platform → Updates**, behind the confirmation of sensitive actions.

- No port to open: the order leaves in the answer to the collector's next contact (25 s).
- The order carries a version number only, never an image address or a command. The collector
  resolves the official image itself and replaces its container with the same program as the
  server, with its health check and rollback. It refuses a version that is not newer than its own.
- The result, with the reason of a failure (the codes of point 2), comes back to the page.
- Allowed per collector at installation by mounting the Docker socket, off by default. A collector
  with the socket controls its whole machine. Without it, or on Kubernetes, Swarm or Podman, the
  page keeps the command to copy.

Design: a collector that can replace itself adds the `self-update` protocol option. Compatibility
with what already runs:

- Collectors up to 1.3.0 send no such option: they get the command to copy, as today. They ignore
  the order header if it ever reaches them.
- Older servers accept unknown protocol options and never send an order.
- The first version with this lot still has to be installed by hand, with the socket mount.
- Migration 0021 adds a table. As after any migration, going back to the previous version takes the
  `before-0021.sqlite3` snapshot that the server writes before applying it.

How it travels:

- `status-page-agent-update` (answer) names the release; `status-page-agent-update-failed`
  (request) carries the release that could not be installed and the reason code.
- The order is a `collector_update` row (migration 0021), sent until the collector runs that
  release or reports a failure. A replacement that reaches the server and is then rolled back
  recreates the row with its failure.
- The collector keeps the order in `.docker-update/collector-order.json`, so that the previous
  container, once restored, still reports why.

## Done

- [x] 1. Setup code line: `src/http/setup/session.rs`, the setup guides, and an assertion in
  `.github/scripts/test-image-onboarding.py`.
- [x] 2. Update failure reason: `src/update_docker.rs` (`FailureReason`), the updates page and its
  translations, unit tests against a fake Engine, and an assertion on a real Engine in
  `tools/docker-update-test.sh`.
- [x] 3. Confirmation setting: `Confirmation` in `src/admin/contract.rs`, the platform settings
  page, the account confirmation page and the tests of the identity, provider and platform users
  areas.
- [x] 4. Collector updates from the server: `src/collector_update.rs` (collector side),
  `src/update_docker.rs` (`release_image`, dedicated collectors), the two headers and the order
  table, **Platform → Updates**, the pairing page, the guides, and a collector case in
  `tools/docker-update-test.sh`.

Points 1 to 3 started from `origin/main` 38f2b36, which includes pull request 160 (Test versions
1.4.0), and were merged on 2026-12-23 as pull request 161. Point 4 is rebased on f4df8c1.

Checked on 2026-12-23: `cargo clippy --all-targets --locked -- -D warnings`, and
`cargo test --locked` (561 passed, 26 ignored). A security review of point 3 found a weaker
provider linking for some accounts and a session read too early when saving the rule; both are
fixed with a test. The three points were also checked on a local server whose default paths were
patched for the run: the plain line matched `setup.code` and
finished the setup assistant; a hand-written `progress.json` showed the cause on the updates page,
and an unknown cause showed only the general message; the confirmation setting was read, refused
without a confirmation, saved after the password, and the password alone was then refused in the
verification code mode. No real Docker replacement was run locally; the `docker-update` workflow
does that.

Point 4, on a branch started from the merged pull request 161: format and lint checks, and
`cargo test --locked` (575 passed, 26 ignored). On a local server, a collector played over HTTP
with its real pairing key received no order before it was asked, was refused without a
confirmation, received it at its next contact and only with `self-update`, and its reported failure
showed with its cause; both pages were looked at in a browser. The `docker-update` workflow
exercised replacement of a containerized collector. A security review found nothing
exploitable and two reliability faults, both fixed: a rollback stayed silent when the replacement
had already reached the server, and a launch cut by a restart had a test that did not match the
Engine.

On 2026-12-29, a server running `1.6.0-test.716` updated a paired Docker collector running
`1.5.0-test.698` on a Debian 13 AMD64 Hyper-V test guest. The request used the console API after
reauthentication. The replacement reached the server after 63.66 seconds and was healthy, still
paired and using the same volume and mounts. The new image matched the server's published digest.

On 2026-12-31, the same procedure ran on a Debian 13 ARM64 guest on a Mac mini. The server
running `1.6.0-test.723` updated a paired Docker collector from `1.5.0-test.698`. The replacement
was healthy and online after 40.22 seconds. It used the published ARM64 image and kept its
pairing, volume and mounts.

[Pull request 164](https://github.com/TWTCloud/twt-status/pull/164) fixed the promotion checks for
earlier Test builds by using the scripts of the promoted revision.

## To resume

- Point 3 left open for William: the account with neither a password nor a confirming provider,
  described above.

## Not covered

- A test server does not offer its release to a stable collector of the same number: the collector
  reports the release number only, not the test build it was promoted from.
- An update that fails before the current container is stopped (image pull, helper creation,
  unsupported configuration) keeps its general message.
