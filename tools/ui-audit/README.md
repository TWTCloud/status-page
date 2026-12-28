# UI audit captures

Run the audit from the repository root with Node.js 26 and the Rust toolchain,
after building the [public page](../../web/public-status/README.md).
The installer verifies the archive for the pinned Chromium Headless Shell.

```sh
chrome=$(tools/ui-audit/install-chrome.sh)
node tools/ui-audit/capture.mjs --chrome "$chrome" --output target/ui-audit
node tools/ui-audit/check.mjs --chrome "$chrome"
```

Choose a new output directory for each run. Keep captures under `target/` or
outside the worktree. The tool writes full-page PNGs and a `manifest.json` that
identifies each screen, viewport, color scheme and HTTP status. It captures the
same screen at 1440 × 900 and 390 × 844 in light and dark modes. The server and
the browser use the same fixed clock. Chromium requests reduced motion.

The ignored `serve_ui_audit` integration test runs the application on a random
loopback port. It seeds the admin roles, probes, status pages and incidents
with fictitious data. It leaves external providers and background workers
disabled. Each viewport and color scheme starts with a fresh SQLite database
and temporary browser profile so it has its own request quota. Each full-page
capture gets a new browser target and measures the current document at the
configured viewport. The browser can only send requests to its fixture origin.
Closing stdin shuts down the fixture.
The tools clean up the database and browser profile after each run.

`capture.mjs` and `check.mjs` build the fixture by default. Pass `--fixture PATH`
to reuse the `ui_audit` test executable from a locked build of the revision to
capture. The keyboard check signs in, validates platform settings, creates a
push monitor and an incident draft, creates a status page draft and navigates
to the public history. It checks focus visibility and horizontal overflow at
both widths.

The setup captures render the wizard forms with fictitious data, including
Review over direct HTTPS and through a proxy. The setup keyboard check opens
a fresh HTTPS fixture at each width, simulates a TLS-terminating proxy, and
follows the forms through sign-in in French. Chromium trusts the public key
of the temporary fixture certificate for the run. The setup test keeps
background workers stopped and uses no external services.

The platform updates captures use the real admin page with fixture-only release
and Docker state. They show terminal instructions, Docker access, confirmation
of an available update, a manual check in progress, all three manual check
results, and recovery after a failed health check. The keyboard check verifies
the update result announcement, the named container command and confirmation.

The Appearance captures show the empty form, its response to a file with an
invalid format, and the previews after importing a generated PNG for the logo
and favicon.

The platform users captures cover active, disabled and invited accounts and the
manual invitation response with a placeholder code. The organisation captures
cover the chooser with and without creation rights and the creation form. The
keyboard check issues an invitation and creates an organisation from a session
with an explicit grant.

The group captures show the group list and one group holding a member and an
Editor role.

The fixture setup and screen inventory follow the approach used in the
[pxe-tools UI audit](https://github.com/TWTCloud/pxe-tools/pull/313).

## Visual comparison in pull requests

The `visual-diff` job checks out the PR's base and head commits and runs each
revision's fixture with the same browser pin. A fresh capture of the head must
match the first capture pixel for pixel. The job summary links to an artifact
named with the head SHA. Download it and open `report.md` for the before,
after and difference images. `determinism.md` records the repeated-head check.

Declare an intentional visual change in the PR description. Use the screen
IDs from the manifest or the report and give each screen a reason. Several
IDs may share a line when the same explanation applies to all of them.

````markdown
```ui-diff
monitor-create, monitor-edit | The probe form now uses shared field spacing.
```
````

A PR with no intended visible changes can leave out the block. The check fails
when a changed screen is absent from the declaration. An existing declaration
also applies to added or removed screen IDs and covers all four variants.
Editing the PR description runs the visual check again. The PR's checked-out
base and head SHAs are recorded in the report.

To compare two local capture directories, save the same declaration in a
text file and run the comparator. Omit `--pr-body` to require zero differences.

```sh
node tools/ui-audit/compare.mjs \
  --base target/ui-before --head target/ui-after --output target/ui-report \
  --base-sha "$base_sha" --head-sha "$head_sha" --pr-body target/ui-pr-body.md
```
