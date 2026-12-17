# Interface audit, December 2026

Audit of the public status pages and of the administration, run on 17 December
2026 against commit `9216e14`. Line numbers refer to that commit. Each finding
in the backlog has its own issue; follow the issue for its current state.

## 1. Scope and method

| Area | Code | Screens |
| --- | --- | --- |
| Public pages | `web/public-status/`, `src/http/public_pages.rs` | overview, history, incident detail, unknown page and incident |
| Administration | `src/admin/`, `templates/admin/`, `assets/admin/` | sign-in, recovery, account, organisations, monitors, status pages, components, incidents, templates, maintenance, announcements, notifications, collectors, members, tokens, settings, audit log |

`web/index.html`, `web/status.js` and `web/style.css` are not embedded in the
binary and were left out.

- A debug build ran on loopback with a disposable data directory and fictitious
  data: 12 monitors, 3 status pages, 7 incidents, 4 maintenance rules, 90 days
  of statistics, one empty organisation and the four roles.
- Headless Chrome 159 opened 66 screen states at 1440 px (light and dark) and 390 px
  (light). A script measured text contrast, target size, labels, accessible
  names, heading order, duplicate identifiers and horizontal overflow.
- Forms were submitted empty, with invalid values, with an expired session and
  without network. Menus, lists and reordering were used with the keyboard only.
- Main screens and error messages were checked in French and in English.

Not checked: Firefox, Safari and screen readers; e-mail delivery, two-factor
sign-in and reauthentication with a code; a paired collector; the external page
shell, the frozen copy and the widgets. Findings marked *code* were read in the
source and not reproduced.

## 2. Summary

| Axis | Mark /5 | Main point |
| --- | --- | --- |
| Core journeys | 2 | Every form on seven screens is refused in Chrome |
| Navigation | 2 | The sidebar changes from screen to screen |
| Feedback and errors | 2 | Raw JSON for expired sessions and missing pages, silent failures |
| Destructive actions | 2.5 | Pages and monitors ask first, members and tokens do not |
| Forms | 3 | Status pages and monitors are good, the access screens lose the input |
| Accessibility | 4.5 | Contrast, labels, names, focus and keyboard are sound |
| Responsive layout | 4.5 | No horizontal overflow on any screen, at 320 px on the public page |
| Public pages | 4 | Clear and robust, with a misleading date and an incomplete history |

## 3. Findings

Effort: XS under an hour, S half a day at most, M one to two days.

### Blocking

**UI-01. Forms on seven screens are always refused.** Maintenance,
notifications, members, tokens, settings, organisations and audit log.
`src/http/admin.rs:866` sends `Referrer-Policy: no-referrer`. With that policy
the browser sends `Origin: null` on a native form submission, and the CSRF
check at `src/http/admin.rs:731` requires the public origin. The answer is a
raw `invalid_csrf` JSON document. Nobody can create a channel, plan maintenance,
invite a member, change a setting, create an organisation or sign out from those
screens. The other screens each carry `<meta name="referrer"
content="same-origin">`, so the same defect was fixed screen by screen.
*Fix:* send `same-origin` from the shared header and remove the copies.
*Effort:* S.

### Major

**UI-02. The sidebar differs between screens.** Monitors, the landing screen,
lists 4 links and has neither "My account" nor "Sign out". Maintenance lists 5,
notifications 9, incidents and status pages 10. The order also changes. From
monitors, members and settings cannot be reached. On notifications, a viewer
gets links to members and settings that answer 403. Five modules build their own
list: `src/admin/monitors/web.rs:103`, `src/admin/maintenance/web.rs:501`,
`src/admin/channels/web.rs:274`, `src/admin/collectors/web.rs:118`,
`src/admin/access/web/ui.rs:136`. *Fix:* use `StatusNavigation::new`
(`src/admin/status_admin.rs:149`), which already filters by permission, on every
organisation screen. *Effort:* M.

**UI-03. Errors reach people as raw JSON.** An expired session (401), a missing
monitor or organisation (404), a forbidden screen (403) and an invalid filter
(400) show `{"type":"about:blank",...}` on a blank page, with no way back.
`/app` is an empty 404. `ApiProblem::into_response` (`src/http/admin.rs:117`)
has one representation for browsers and API clients. *Fix:* answer page requests
under `/app` with an HTML page in the reader's language, with a link to sign in
or to go back, and redirect `/app` to the organisations. *Effort:* M.

**UI-04. Failed background requests are silent.** On a monitor, "Test now" and
the preview list do nothing visible when the session has expired or the network
is down. `assets/admin/base.js` has no `htmx:responseError` or
`htmx:sendError` handler. *Fix:* show one shared, announced message. *Effort:* S.

**UI-05. Drop-down lists look like text fields.** The arrow is a `data:` image
(`assets/admin/admin.css:36`), and the administration's policy
`default-src 'self'` (`src/http/admin.rs:863`) blocks it. Every `.field select`
also has `appearance: none`, so nothing shows that it opens. *Fix:* serve the
arrow as an embedded asset instead of relaxing the policy. *Effort:* S.

**UI-06. Some destructive actions run on one click.** Removing a member
(`templates/admin/access/members.html:33`), revoking an invitation (line 56) or
a token (`templates/admin/access/tokens.html:33`), and deleting a maintenance
rule (`templates/admin/maintenance/form.html:104`). Monitors, pages and channels
first open a confirmation. UI-01 hides this defect today; fixing UI-01 exposes
it. *Fix:* reuse the same confirmation. *Effort:* S.

**UI-07. The access screens lose what was typed.** An invalid invitation or
setting replaces the whole screen with "Check the submitted values and try
again" and a "Back" link: the form, the values and the field at fault are gone
(`src/admin/access/web/ui.rs:237`). Success gives no message either. *Fix:* show
the form again with its values and the field at fault, and confirm success as
status pages do. *Effort:* M.

**UI-08. An unknown public page shows raw JSON.** `/p/unknown/`, an unknown
incident address and `/` answer `{"error":"not found"}`
(`src/public_json/http.rs:364`). Visitors follow these links from old e-mails
and feeds. *Fix:* a plain HTML 404 for page routes, the same for missing and
unpublished pages. *Effort:* S.

**UI-09. The history leaves out ongoing incidents.** The archive query selects
resolved incidents only (`src/store/public_status.rs:715`), and the screen does
not say so. During an outage, "History" can answer "No incidents in this
period". *Fix:* list ongoing incidents first or state that the list covers
resolved events. *Effort:* S.

**UI-10. "Updated" is not the time of the last check.** The overview shows the
date of the last edit of the page, moved to midnight UTC each day
(`src/store/public_status.rs:360`, `web/public-status/status.js:542`). Checks ran
every minute and the date stayed still, which makes a live page look stale.
*Fix:* show the latest component time, which the summary already holds.
*Effort:* S.

### Minor

| # | Screen and code | Problem and effect | Fix | Effort |
| --- | --- | --- | --- | --- |
| UI-11 | Audit log, `src/admin/access/web/ui.rs:868` | Every action on a page or an incident reads "Unknown": the labels lack `incident.create`, `page.publish` and the like. No column says who acted | Add the labels and the author | S |
| UI-12 | Incident text, `src/store/incidents/plain_text.rs:216` | `[report](https://...)` is published as "report": the address is lost for readers and feeds | Publish `report (https://...)` | S |
| UI-13 | Daily bars, `web/public-status/status.js:386` | Days at 100 % read "Outage · Unknown duration" once raw results have expired | Leave the line out when there was no outage | XS |
| UI-14 | History and incident, `web/public-status/status.js:903` | "Subscribe" opens the overview at the top: the target appears after the browser has looked for it | Scroll to the section once it is shown | XS |
| UI-15 | Monitors, `templates/admin/monitors/dashboard.html:64` | A new organisation reads "No monitors match the filters" | Separate first use from an empty search, with a button | XS |
| UI-16 | Incidents, `templates/admin/incidents/list.html:8` | Without a status page the "Create" button is missing and nothing says why | Explain it and link to status pages | XS |
| UI-17 | Maintenance, `src/admin/maintenance/web.rs:402` | The calendar is titled "Organisation time zone · UTC", its rows use the account's zone and the announcement uses UTC | Use the organisation's zone on both screens | S |
| UI-18 | Sign-in, monitors, maintenance, notifications | Errors are grey boxes, while pages, incidents and components use red | One error style | S |
| UI-19 | Reauthentication, `src/admin/identity/web/mod.rs:621` (*code*) | After confirming, people land on their account and not on the token or collector form | Return to the screen that asked | S |
| UI-20 | Automatic drafts, `src/store/incidents/observer.rs:120` | Title and message are in English on a French page | Use the page's language | S |
| UI-21 | New status page | An address already in use is accepted at creation and refused only at publication | Check it when the draft is saved | S |
| UI-22 | History filter, `web/public-status/status.js:629` (*code*) | A range over several months is filtered after paging, so a result page can be empty | Filter on the server | M |
| UI-23 | Sign-in, `templates/admin/identity/auth.html:22` | The e-mail address is cleared after a failed attempt | Keep it | XS |
| UI-24 | Incident forms, `assets/admin/i18n/fr.json:40` | "1 to 200 bytes" is not a limit people can count | Say "characters" and count them | XS |
| UI-25 | Sign-in links, breadcrumbs, disclosure titles | 17 to 21 px high, under the 24 px of WCAG 2.5.8 unless the spacing exception applies | Add block padding | S |

### Cosmetic

- No default favicon: each public page logs a 404 for `/favicon.ico`.
- "Group · 5 Monitors in group": capital letter in the middle of the sentence.
- A group shows an empty response-time chart with "Peak 0 ms".
- At 390 px, "Availability · 30 d" wraps and leaves one letter on its own line.

## 4. Strengths to keep

- Lowest text contrast measured: 4.93 in light and 6.85 in dark on working
  screens, 5.64 and 7.93 on public pages. No unlabelled field and no unnamed
  button on any screen.
- A visible 2 px focus ring everywhere, a skip link, a mobile menu that closes
  with Escape and gives the focus back, focus kept on the moved component.
- Monitor, page, component and maintenance errors name the problem and move the
  focus. Page errors link to the field.
- The public page stays readable when the history cannot be loaded, offers a
  retry when nothing can be loaded and says so without JavaScript.
- Viewers see the same screens without write actions, and pages and templates
  have useful first-use messages.

## 5. Backlog

Ordered by impact, then effort. UI-06 ships with or right after UI-01.

| Order | Finding | Effort |
| --- | --- | --- |
| 1 | UI-01 Forms refused on seven screens | S |
| 2 | UI-06 Confirm member, invitation, token and maintenance removal | S |
| 3 | UI-02 One sidebar | M |
| 4 | UI-05 Arrow on drop-down lists | S |
| 5 | UI-03 Readable errors in the administration | M |
| 6 | UI-04 Message when a background request fails | S |
| 7 | UI-08 Readable 404 on public pages | S |
| 8 | UI-10 Time of the last check | S |
| 9 | UI-09 Ongoing incidents in the history | S |
| 10 | UI-07 Access forms that keep the input | M |
| 11 | UI-11 Audit log labels and author | S |
| 12 | UI-13 Outage duration on days without an outage | XS |
| 13 | UI-14 "Subscribe" link | XS |
| 14 | UI-15 and UI-16 First-use messages | XS |
| 15 | UI-12 Links in public messages | S |
| 16 | UI-17 One time zone for maintenance | S |
| 17 | UI-20 Language of automatic drafts | S |
| 18 | UI-18 One error style | S |
| 19 | UI-19 Return after reauthentication | S |

UI-21 to UI-25 and the cosmetic points stay in this document until someone picks
them up.
