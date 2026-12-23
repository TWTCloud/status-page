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
  code, and linking a provider keeps asking for every factor of the account. An account that does
  not sign in with a password confirms at its provider instead.
- The rule is changed under the rule itself, is recorded in `platform_audit_event`, and ends every
  confirmation given under the previous one.
- The choice is a `setting` row, not a column of `platform_settings`: no migration, so backups and
  a return to the previous version keep working.
- An account with no password and no provider able to confirm (trusted proxy or Cloudflare Access
  only) is neither locked out more than before nor excused: it sets a password with “Forgot
  password”, which needs mail and local sign-in, or an administrator chooses “none” for everyone.

## Done

- [x] 1. Setup code line: `src/http/setup/session.rs`, the setup guides, and an assertion in
  `.github/scripts/test-image-onboarding.py`.
- [x] 2. Update failure reason: `src/update_docker.rs` (`FailureReason`), the updates page and its
  translations, unit tests against a fake Engine, and an assertion on a real Engine in
  `tools/docker-update-test.sh`.
- [x] 3. Confirmation setting: `Confirmation` in `src/admin/contract.rs`, the platform settings
  page, the account confirmation page and the tests of the identity, provider and platform users
  areas.

Rebased on `origin/main` 38f2b36, which includes pull request 160 (Test versions 1.4.0).

Checked on 2026-12-23: `cargo clippy --all-targets --locked -- -D warnings`, and
`cargo test --locked` (553 passed, 26 ignored). Points 1 and 2 were also checked on a local
server whose default paths were patched for the run: the plain line matched `setup.code` and
finished the setup assistant; a hand-written `progress.json` showed the cause on the updates page,
and an unknown cause showed only the general message. No real Docker replacement was run locally;
the `docker-update` workflow does that.

## To resume

- Point 3 left open for William: the account with neither a password nor a confirming provider,
  described above.

## Not covered

- An update that fails before the current container is stopped (image pull, helper creation,
  unsupported configuration) keeps its general message.
