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

- [ ] 1. Setup code line
- [ ] 2. Update failure reason
- [ ] 3. Confirmation setting

## To resume

- Get William's answer on point 3 before writing any of it.
- Check that pull request 160 (Test versions numbered 1.4.0) is in the branch base; rebase on
  `origin/main` once it is merged.
