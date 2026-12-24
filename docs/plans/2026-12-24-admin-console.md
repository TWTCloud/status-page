# Administration console in React: plan and parity list

Branch `feat/console-admin`, started from `origin/main` 1a8ae74 (2026-12-24). Design reference:
`docs/mockups/console-react/` on the local branch `design/maquette-status-page` (67b86a3), not
published. Screen texts are French first, English second.

## Decisions

- The console follows the mockup: React, Tailwind, Kumo, neutral palette, Hanken Grotesk, 8 px
  corners, one menu. No menu entry beyond the mockup's.
- It runs **beside** the server-rendered administration, at `/console/`, and only when the server
  starts with `STATUS_PAGE_CONSOLE=1`. Nothing is removed, so no function can be lost by merging.
  Moving `/app` to the console is a later decision, taken once the parity list below is complete.
- The image still ships no JavaScript runtime: the console is built by Node in the Docker build and
  CI, then embedded in the binary. This replaces "no JavaScript build chain" in
  `docs/design/all-in-one.md`.
- Sensitive actions: the password is enough (platform rule `password`, the default). The console
  asks for what the platform rule requires, in a window, then resumes the action.
- Where the server has no JSON route for a function, the console links to the existing screen
  instead of dropping the function.
- Footer on every administration screen, old and new: "Status Page <version> · Édité par TWT Cloud"
  linking to `https://www.twtcloud.com`. The public status page already has its own mention
  ("Propulsé par Status Page · TWT Cloud", without version, per page switch), coded with the page
  appearance; it is left as is.

## Order

1. Server: `GET /api/v1/me`, extra monitor fields, console serving, footer on the old screens.
2. Console base: theme, shell, menu, session, confirmation window, API client, both languages.
3. Screens wired to the API: home, monitors, incidents, maintenances, status pages,
   collectors, notifications, members and roles, tokens, audit, settings, organisations,
   account, platform users, shared collectors, sign-in.
4. Server routes still missing, then the screens that need them (see "Left to do").
5. Switch `/app` to the console, after the user's approval.

This branch delivers steps 1 to 3.

## Parity list

State on this branch: **console** = in the new console; **old screen** = the console links to the
existing screen; the existing screen keeps working in every case.

| Area | Functions of the current administration | State |
| --- | --- | --- |
| Shell | menu by permission, organisation switcher, breadcrumbs, account link, sign out, French and English, error messages | console |
| Home | getting-started checklist (server, mail, Telegram, OIDC items, dismiss) | old screen; the console home shows what needs action |
| Monitors, list | counts per state, search, state, type and tag filters, bulk pause and resume, live refresh, 24 h uptime, recent checks | console |
| Monitors, detail | status, test now, pause and resume, clone, delete, uptime 24 h, 30 d and 1 y, response chart by period, certificate, important events, recent checks | console |
| Monitors, form | 22 types with their fields, location, group, tags, channels, timing, secrets kept unless changed, clone, group members | console |
| Status pages | list, create, settings, appearance, footer links, publish, unpublish, delete | console |
| Status pages, content | components, groups, visibility with confirmation, forced status, reorder | console |
| Status pages, images | logo and favicon upload and removal | old screen (no API route) |
| Incidents | list by view, create with template, preview, publish, updates, edit, resolve | console |
| Incidents, templates | list, create, edit, use | console |
| Maintenance | week, rules, create, edit, delete, start, end, immediate maintenance | console |
| Maintenance, announcements | compose, preview, publish, withdraw, history | old screen (no API route for occurrences, preview, history) |
| Notifications | list, create, edit, assigned monitors, test, delete | console |
| Collectors | list, states, detail, assigned monitors, create, revoke, delete | console |
| Collectors, pairing | one-time command, first contact, replace a container, recent events | old screen (no API route) |
| Members | members, invitations, roles, resend, revoke | console |
| Roles | built-in and custom roles, create, edit, duplicate, delete | console |
| API tokens | list, issue (shown once), revoke | console |
| Organisation settings | name, slug, time zone, default channel, audit retention, delete | console |
| Audit log | entries, role changes before and after | console |
| Organisations | list, choose, create, accept an invitation | console |
| Account | language, time zone, address verification, two-factor setup, replace, disable | console |
| Account, linked providers | link and unlink OpenID Connect or proxy identities | old screen (no API route) |
| Platform users | list, rights, disable, reactivate, invite | console |
| Shared collectors | list, create, revoke, delete | console; pairing on the old screen |
| Platform settings | address, proxies, Telegram, SMTP, OIDC, confirmation rule | old screen (no API route) |
| Updates | check, apply, progress, command, collectors | old screen (no API route) |
| Sign in | email and password, second factor, recovery, email code, invitation | console for password and second factor; other methods on the old screens |
| Setup assistant | first configuration | old screen (no API route) |

## Left to do

Server routes, then their screens: platform settings, updates, collector pairing and events,
branding images, maintenance announcements (occurrences, preview, history), linked providers,
getting-started state, setup assistant, failure cause of a check (`heartbeat.msg` as a code that
can be translated), object names in the audit log. Then: switching `/app`, removing the old
templates, and the decision on the home page as first screen.

## Verification

Deferred at the maintainer's request on 2026-12-24: code first, checks at the end. The pull
request description lists what remains to be verified.

- CI: format, clippy, Rust tests, console type check, unit tests and build, image build, visual
  comparison of the old screens (every screen changes by the footer).
- On the development Mac: the console against a real server with invented data, captures at
  1440 and 390 px. No Docker there.
