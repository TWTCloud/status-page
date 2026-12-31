# Administration console in React: plan and parity list

Branch `feat/console-admin`, started from `origin/main` 1a8ae74 (2026-12-24). Design reference:
`docs/mockups/console-react/` on the local branch `design/maquette-status-page` (67b86a3), not
published. Screen texts are French first, English second.

## Decisions

- The console follows the mockup: React, Tailwind, Kumo, neutral palette, Hanken Grotesk, 8 px
  corners, one menu. No menu entry beyond the mockup's, except **Platform → Organisations**: the
  mockup is older than the limits, open sign-up and allowed targets, which the maintainer asked to
  add to the console on 2026-12-25.
- It runs **beside** the server-rendered administration, at `/console/`, and only when the server
  starts with `STATUS_PAGE_CONSOLE=1`. Nothing is removed, so no function can be lost by merging.
  Moving `/app` to the console is a later decision, taken once the parity list below is complete.
  Since 2026-12-27 the console is on by default: `/`, the first start and account emails lead to it.
  `TWT_STATUS_CONSOLE=0` turns it off. `/app` keeps the previous administration.
- The image still ships no JavaScript runtime: the console is built by Node in the Docker build and
  CI, then embedded in the binary. This replaces "no JavaScript build chain" in
  `docs/design/all-in-one.md`.
- Sensitive actions: the password is enough (platform rule `password`, the default). The console
  asks for what the platform rule requires, in a window, then resumes the action.
- Where the server has no JSON route for a function, the console links to the existing screen
  instead of dropping the function.
- Footer on every administration screen, old and new: "TWT Status <version> · Propulsé par TWT Cloud
  · Code source" linking to `https://www.twtcloud.com` and to the source of the installed version. The public status page already has its own mention
  ("TWT Status · Propulsé par TWT Cloud", without version, per page switch), coded with the page
  appearance; it is left as is.

## Order

1. Server: `GET /api/v1/me`, extra monitor fields, console serving, footer on the old screens.
2. Console base: theme, shell, menu, session, confirmation window, API client, both languages.
3. Screens wired to the API: home, monitors, incidents, maintenances, status pages,
   collectors, notifications, members and roles, tokens, audit, settings, organisations,
   account, platform users, shared collectors, sign-in.
4. Server routes still missing, then the screens that need them.
5. Switch `/app` to the console, after the user's approval.

`feat/console-admin` delivers steps 1 to 3; `feat/console-screens`, stacked on it, step 4.
`feat/console-organisations` adds the screens of the hosted mode, stacked on `feat/politique-cibles`.
`feat/console-groupes`, stacked on it, adds the user groups: the platform's, and those with access to an
organisation.
A last branch, stacked on it, adds two warnings: before an invitation when the server cannot send
email, and before an organisation is deleted.

## Parity list

State on this branch: **console** = in the new console; **old screen** = the console links to the
existing screen; the existing screen keeps working in every case.

| Area | Functions of the current administration | State |
| --- | --- | --- |
| Shell | menu by permission, organisation switcher, breadcrumbs, account link, sign out, French and English, error messages | console |
| Home | getting-started checklist (server, mail, Telegram, OIDC items, dismiss) | console |
| Monitors, list | counts per state, search by name, state, type and tag filters, bulk pause and resume, live refresh, 24 h uptime, recent checks | console; groups and ordering by state apply to the rows loaded |
| Monitors, detail | status, test now, pause and resume, clone, delete, uptime 24 h, 30 d and 1 y, response chart by period, certificate, important events, recent checks | console; the chart and tables use the periods available in the monitor's history and show the check count when it is too short for a full period; the cause of a failure, computed from `heartbeat.msg` when read, is given only to those who manage monitors |
| Monitors, form | 22 types with their fields, location, group, tags, channels, timing, secrets kept unless changed, clone, group members | console; a location that cannot run the monitor stays in the list, greyed, with the reason `GET /api/v1/collectors` gives; snmp, sqlserver, mongodb, rabbitmq, radius and grpc-keyword are cloned as a new paused monitor, secrets to type again |
| Status pages | list, create, settings, appearance, footer links, publish, unpublish, delete | console |
| Status pages, content | components, groups, visibility with confirmation, forced status and its private reason, reorder | console |
| Status pages, images | logo and favicon upload and removal | console |
| Status pages, custom domains | add, DNS records, check, remove | console only |
| Incidents | list by view, create with template, preview, publish, updates, edit, resolve | console; the preview shows the text as typed, not as published |
| Incidents, templates | list, create, edit, use | console, without preview |
| Incidents, scheduled announcements | list and follow | console |
| Maintenance | week, rules, create, edit, delete, start, end, immediate maintenance | console; the week shows current and coming windows only |
| Maintenance, announcements | compose, preview, publish, withdraw, history | console; the publish route, unlike the form, does not require a review token nor a future occurrence |
| Notifications | list, create, edit, assigned monitors, test, delete | console |
| Collectors | list, states, detail, assigned monitors, create, revoke, delete | console |
| Collectors, pairing | one-time command, first contact, replace a container, recent events | console |
| Members | members, invitations, roles, resend, revoke | console; says beforehand when the server cannot send email, without a link to copy: the code of an invitation exists only in its email |
| Members, groups with access | list with role and members, withdraw a group from the organisation | console |
| Roles | built-in and custom roles, create, edit, duplicate, delete | console |
| API tokens | list, issue (shown once), revoke | console |
| Organisation settings | name, slug, time zone, default channel, audit retention, delete | console; the delete confirmation counts the monitors, pages, incidents and members |
| Audit log | entries, role changes before and after | console; authors are named only if the role can list members or tokens, objects show their number |
| Organisations | list, choose, create, accept an invitation | console |
| Account | language, time zone, address verification, two-factor setup, replace, disable, password | console; the password is changed through recovery, as in the current screens |
| Account, linked providers | link and unlink OpenID Connect or proxy identities | console |
| Platform users | list, rights, groups, disable, reactivate, invite | console |
| Platform organisations | usage and limits, suspension, open sign-up, allowed targets | console; the list is read whole, without pages |
| Platform groups | list, create, rename, delete, members, role per organisation | console, second tab of **Users** |
| Shared collectors | list, create, pair, revoke, delete | console |
| Platform settings | address, proxies, Telegram, SMTP, OIDC, confirmation rule | console |
| Updates | check, apply, progress, command, collectors | console |
| Sign in | email and password, second factor, providers and proxy, recovery, email code, invitation | console |
| Open sign-up | code by email, then account and organisation | old screen; the console links to it while sign-up is open |
| Setup assistant | first configuration | console; `/setup` keeps the previous pages |
| Collector status page | server, last contact, assigned monitors, error | console; `/collector` keeps the previous page |

The maintenance calendar returns day marks for each rule. The console reads
rules in pages of 50, up to 200 rules.

`GET /api/v1/incidents` lists incidents from the active organisation and accepts
`phase=active`, `phase=drafts` or `phase=resolved`. The `page` filter remains
available. Incident errors include a stable `code`. [Pull request 243](https://github.com/TWTCloud/twt-status/pull/243)

`GET /api/v1/audit` accepts `include_actor_names=true`. The caller must have
permission to list members or tokens to see the corresponding author names.
The legacy audit screen applies the same permissions. [Pull request 244](https://github.com/TWTCloud/twt-status/pull/244)

## Left to do

Additions to existing routes:

- Object names in audit entries.
- A paused clone without credentials for the types that require them.

Then: switching `/app`, removing the old templates, and the decision on the home page as first
screen.

## Verification

Deferred at the maintainer's request on 2026-12-24: code first, checks at the end. The pull
request description lists what remains to be verified.

- CI: format, clippy, Rust tests, console type check, unit tests and build, image build, visual
  comparison of the old screens (every screen changes by the footer).
- On the development Mac: the console against a real server with invented data, captures at
  1440 and 390 px. No Docker there.
