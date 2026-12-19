# UI audit captures

Run the audit from the repository root with Node.js 26 and the Rust toolchain.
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
and temporary browser profile so it has its own request quota. The browser can
only send requests to its fixture origin. Closing stdin shuts down the fixture.
The tools clean up the database and browser profile after each run.

`capture.mjs` and `check.mjs` build the fixture by default. Pass `--fixture PATH`
to reuse the `ui_audit` test executable from a locked build of the revision to
capture. The keyboard check signs in, creates a push monitor and an incident
draft, creates a status page draft and navigates to the public history. It
checks focus visibility and horizontal overflow at both widths.

The fixture setup and screen inventory follow the approach used in the
[pxe-tools UI audit](https://github.com/TWTCloud/pxe-tools/pull/313).
