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

Not started: waiting for William to confirm the default and who sets it.

Today `require_recent_reauthentication` asks for a confirmation younger than five minutes, which
needs the password **and** a TOTP or recovery code (or a linked OpenID Connect provider). An
account without two-factor authentication cannot create a token, pair a collector or change
rights.

Proposal, not approved yet:

- Choices: automatic (default), none, password, TOTP code, password and TOTP code. Automatic asks
  for the password, plus the code for accounts that enabled it.
- Set by the platform administrator, one value for the instance, in the platform settings.
- Confirming through a linked OpenID Connect provider keeps counting in every mode.
- Linking an identity provider and changing two-factor authentication keep asking for
  credentials, whatever the setting.
- What "none" exposes: anyone holding an open session (unlocked computer, stolen cookie) can
  create a token, pair a collector, change rights or delete an organisation without proving
  anything.

## Done

- [x] 1. Setup code line: `src/http/setup/session.rs`, the setup guides, and an assertion in
  `.github/scripts/test-image-onboarding.py`.
- [x] 2. Update failure reason: `src/update_docker.rs` (`FailureReason`), the updates page and its
  translations, unit tests against a fake Engine, and an assertion on a real Engine in
  `tools/docker-update-test.sh`.
- [ ] 3. Confirmation setting.

Rebased on `origin/main` 38f2b36, which includes pull request 160 (Test versions 1.4.0).

Checked on 2026-12-23: `cargo clippy --all-targets --locked -- -D warnings`, and
`cargo test --locked` (553 passed, 26 ignored). Points 1 and 2 were also checked on a local
server whose default paths were patched for the run: the plain line matched `setup.code` and
finished the setup assistant; a hand-written `progress.json` showed the cause on the updates page,
and an unknown cause showed only the general message. No real Docker replacement was run locally;
the `docker-update` workflow does that.

## To resume

- Get William's answer on point 3 before writing any of it.

## Not covered

- An update that fails before the current container is stopped (image pull, helper creation,
  unsupported configuration) keeps its general message.
