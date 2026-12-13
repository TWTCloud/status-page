# Status pages — administration implementation plan

> **For agentic workers.** Open one pull request per task group. Read the
> Global constraints first. Start E0 before the feature groups and integrate in
> E5. Obtain William's approval of the [administration mockups](../mockups/admin/index.html#pages-de-statut)
> before implementing the screens. Apply the decisions recorded on the design PR.

**Goal.** Let organisation members manage status pages and publish incident
and maintenance communications from the browser. The v1.0.0 management API
remains available to its existing callers.

**Architecture.** axum serves organisation-scoped Askama screens under
`/app/o/{slug}`. Browser adapters accept typed form input and call the
`PageRepo` and `IncidentRepo` already constructed by `Phase3`. Reuse their
validation, SQLite transactions, audit events and public revision or snapshot
behavior. Read models assemble data for the interface in scoped repositories.
The public router and both API contracts keep their current behavior.

**Tech stack.** Rust, axum, Askama, SQLite, the existing embedded admin shell
and English and French catalogues, plus optional small same-origin JavaScript
enhancements. Use the existing browser test pattern with an authorised runner.

**Spec.** [All-in-one design, sections 6, 8.4, 9 and 11](../design/all-in-one.md#9-status-pages),
[Phase 2 administration](2026-12-11-phase-2-administration.md),
[Phase 3 status pages](2026-12-11-phase-3-status-pages.md),
[public status mockups](../mockups/status/index.html), and the contracts in
`src/http/manage_{status,pages,incidents}.rs`,
`src/store/{pages,incidents}/` and `src/admin/maintenance/`.

## Global constraints

- Resolve a live organisation membership from the session and URL via
  `OrgRequest`. Authenticate browser reads and treat signed-in read access as
  independent of write permission. Use `Actor::allows` and `require` with
  `ManagePages` for pages, groups, components and operator overrides, and
  `ManageIncidents` for incidents, templates and announcements. Owner, Admin
  and Editor may write today. Viewer sees the same scoped data in read-only
  views with no mutation controls. A valid same-org Viewer write returns 403.
- Resolve referenced resources in their organisation and parent before
  permission denial, including IDs in parsed form bodies, filters and
  preview requests. Use the same generic 404 for foreign, missing or
  wrong-parent resources. Run `BrowserForm<OrgRequest, …>` and verify session
  CSRF and same-origin proof on every POST before scoped resource reads or
  mutations. Apply the existing recent password-and-TOTP guard wherever the
  equivalent operation requires it. Current page and incident operations
  have no fresh-auth requirement. Confirm publication, withdrawal and
  deletion in the interface. Use the current account reauthentication flow
  if an approved operation requires fresh auth.
- Reuse the repository field types and errors. Revalidate at mutation time,
  including references and lifecycle transitions changed by a parallel API
  client. Render localised form errors with submitted values, focusable
  error summaries and labelled controls. Use full form POST and 303 after
  success. Reuse `IncidentRepo::execute` idempotency with a stable per-form
  key bound to the actor and command. Keep page mutations within the existing
  repository transactions and re-render current data after concurrent edits
  or a rejected stale permutation. Use the same paths for enhanced forms
  and plain forms.
- Use the existing no-store admin shell and same-origin content policy.
  Display Markdown's actual public text projection in the preview. The
  current conversion stores Markdown and separately derives plain text.
  Reuse that converter for an authenticated preview and let Askama escape
  the result. Keep private content and internal IDs inside admin responses.
  Distinguish the admin UI locale from the page locale. Display times in
  the user's zone and keep maintenance occurrence times tied to the
  schedule's zone and UTC key. Announce change feedback and provide visible
  focus, explicit status text and a keyboard path for every action.
- The baseline uses migrations 0005 and 0006 and adds no schema change.
  Read queries and form adapters use the existing schema through 0009.
  Start any approved schema change at the next free number, 0010 on the
  v1.0.0 baseline. A durable private override reason is the only migration
  candidate identified here. Review its design and upgrade path before
  implementing it. A private full-page preview and push subscriptions are
  separate decisions.
- Run Rust checks, integration and browser acceptance on authorised GitHub
  Actions runners. Use fixture organisations, a test clock and fixture
  monitors. Keep the current maintenance calendar, public HTML, JSON,
  feeds, cache behavior and existing API tests in the regression suite.

## Review focus

1. Test the four roles on each operation, with a second organisation and
   wrong-parent resources. Compare foreign and missing 404 responses with
   valid CSRF and verify no writes, audit entries or public revisions follow
   rejected submissions. Test absent, invalid and cross-session CSRF and
   mismatched origins on each POST route, including preview.
2. Check that editing visibility is distinct from publishing. Public and
   unlisted pages both have a working URL once published. Unlisted pages
   retain the public router's indexing policy. Drafts remain private.
   Test duplicate slugs, unpublishing, hidden components and both locales.
3. Reorder groups and components with a keyboard. Preserve hidden components
   in full-order commands and verify the resulting public order. Confirm that
   a component-level operator override outranks an incident override and that
   clearing it returns to the available incident or observed state.
4. Verify incident transitions, template prefill, retry behavior, safe preview,
   opening and resolving, and a published maintenance announcement sourced
   from the scheduler. Resolution clears that incident's overrides and
   leaves the component's independent operator setting in effect.
5. Exercise the real session router and inspect the resulting public page
   and JSON. Verify direct URLs, access after membership changes, keyboard
   focus on errors and movement, narrow layout and complete en/fr catalogues.

## Order and parallel work

| Group (pull request) | Tasks | Start after | Owned files |
|---|---|---|---|
| E0 | E.1 Shared browser contracts and reads | v1.0.0 on `main` | `build.rs`, `src/admin/{mod,status_admin}.rs`, `src/store/incidents/{mod,repo,plain_text,admin_queries}.rs`, `assets/admin/i18n/{en,fr}.json`, `tests/pages_admin_foundation.rs` |
| E1 | E.2 Page list, create, settings and publication | E0 and mockup approval | `src/admin/pages/`, `templates/admin/pages/`, `assets/admin/pages.{css,js}`, `tests/pages_admin_pages.rs` |
| E2 | E.3 Groups, components and operator overrides | E0 and mockup approval | `src/admin/page_layout/`, `templates/admin/page_layout/`, `assets/admin/page_layout.{css,js}`, `tests/pages_admin_layout.rs`. If private reasons are approved in this phase, also `src/store/pages/`, `src/store/mod.rs` and `src/store/migrations/0010_component_override_reasons.sql` |
| E3 | E.4 Incident list, editor, timeline and templates | E0 and mockup approval | `src/admin/incidents/`, `templates/admin/incidents/`, `assets/admin/incidents.{css,js}`, `tests/pages_admin_incidents.rs` |
| E4 | E.5 Maintenance announcement workflow | E0 and mockup approval | `src/admin/maintenance_announcements/`, `src/admin/maintenance/{mod,repo,calendar}.rs`, `templates/admin/maintenance_announcements/`, `tests/pages_admin_announcements.rs` |
| E5 | E.6 Composition, navigation and browser acceptance | E1–E4 | `src/http/mod.rs`, `src/admin/{monitors,maintenance,channels,collectors}/web.rs`, `src/admin/{access,identity}/web/ui.rs`, `templates/admin/maintenance/page.html`, `tests/pages_admin_acceptance.rs`, `tests/pages_admin_acceptance/` |

E1–E4 can merge independently after E0. E0 publishes the URL contracts,
repository inputs, view-model types and fixture setup first. Each feature
registers only its own routes and catalogues through `build.rs`. Tests in
each feature install the real repositories through the E0 state hook and
exercise that feature through session-backed HTTP requests. E5 wires the
production state and links the screens from installed admin routes. Feature
availability checks gate navigation during partial integration.

---

### Task E.1 — shared browser contracts and read models (E0)

**Files.** E0 in the table.

**Interfaces (produces).** Extend `FEATURES` to recognise `pages`,
`page_layout`, `incidents` and `maintenance_announcements` when their
entry files exist. Follow `routes() -> Router<AdminState>` and supply empty
`openapi()` contributions for the browser-only features. Add an optional
status administration dependency bundle to `AdminState` for the two
existing repo handles and the verified public path context. Provide common
shell navigation, scoped resource error mapping, and actor conversion for
`AuditActor::Account` and `incidents::Authority::Session`. Mark CSRF verified
only after successful browser extraction.

Agree on `/app/o/{slug}/pages`, `/pages/{page}/edit`,
`/pages/{page}/components`, `/incidents`, `/incidents/{id}`,
`/incident-templates` and `/maintenances/{id}/announcements` within the
organisation prefix. Define admin-only, bounded `IncidentRepo` reads for:
latest published incident per page in a single scoped query, phase-filtered
incident summaries (optional page, separate drafts/active/resolved), one
template by ID, and announcement summaries by page or maintenance rule.
Use existing record decoding, `OrgScope` and `Authority` checks. Bind signed
admin cursors to scope, screen and filters with `CursorCodec`. Expose the
existing incident Markdown-to-text converter to the admin feature adapters.

**Interfaces (consumes).** `Phase3` repo handles, `AdminState`, `AppShell`,
`OrgRequest`, `BrowserForm`, `Permission`, `Locale`, scoped read pooling and
existing page, incident and maintenance schema.

- [ ] Define fixture setup with two organisations, sessions for each role,
  and a baseline representing pages and incidents created via the API.
- [ ] Test absent adapters, locale keys, actor and CSRF proof conversion,
  query isolation and cursor binding. Verify latest incident selection
  excludes drafts and matches creation order, with a deterministic tie break.
- [ ] Verify routes remain usable with partial feature registration and
  existing management OpenAPI operations are unchanged.

### Task E.2 — page list, settings and publication (E1)

**Files.** E1 in the table.

**Interfaces (produces).** Page list with lifecycle, visibility, public
address and latest published incident. Link to components and filtered
incidents. Render creation, editing and confirmation forms for the existing
`PageFields`: slug, title, description, visibility, page language, logo,
favicon, accent and ordered footer links. A draft can show the future path
as text. A published row links to the live page using the trusted public
base and `/p/{slug}`. The appearance card previews the configured logo,
colour and text. Accept safe same-origin asset paths, as the repository
requires. Use text plus the chosen colour and neutral button contrast in
the preview. Save edits and publish/unpublish as separate mutations.
Offer deletion with the existing repository's cascade consequences visible
before confirmation.

**Interfaces (consumes).** `PageRepo::{list,get,create,update,publish,unpublish,delete}`,
latest published incident summary, `PageFields`, `Lifecycle`, `Visibility`,
`FooterLink` and scoped shell and route contracts.

- [ ] Test empty/populated lists, read-only view, field round trips,
  bad slug/asset paths/links, duplicate published slug, and a valid
  correction that retains values from the failed submission.
- [ ] Test each role and cross-organisation page ID on list, detail and
  mutations. Verify a draft has no live URL and a published unlisted page
  has one. Verify unpublishing returns the same public 404 as a missing page.

### Task E.3 — groups, components and operator overrides (E2)

**Files.** E2 in the table.

**Interfaces (produces).** Forms for group and component create/edit/remove.
List groups and ungrouped components. Choose an existing scoped monitor or
monitor group, display only the label and type, and expose public name,
description, grouping, publication and optional latency threshold in ms.
Use explicit up/down submit buttons for groups and components. Preserve
focus by item and announce the new position. Translate a move into a
complete scoped permutation, keeping hidden rows and other groups in
order. Move between groups through the edit form. Reuse existing group
deletion behavior and explain its effect on components before confirmation.

Show the current override and its source. Select a `ComponentStatus` to force
or explicitly clear the override. The mockup illustrates a private reason
for an operator override. If approved, use a small scoped companion table
for the current reason; update or clear it in the same `PageRepo` transaction
as the override and its audit event. Reuse the existing override update path
so service/API writes clear a superseded reason, including a same-state
replacement. Pre-existing overrides have no saved reason. Keep the reason
out of admin logs and all public payloads. If deferred, ship the override
status and source and omit the free-text input.

**Interfaces (consumes).** Scoped monitor reads, `PageRepo` group and
component CRUD, `reorder_groups`, `reorder_components`, `override_components`,
`ComponentFields`, `GroupFields` and `ComponentOverride`.

- [ ] Test scoped monitor/group selection, validation of a positive
  threshold, state changes, blank clearing, Viewer behavior, and cross-page
  and cross-organisation resources.
- [ ] Test no-JS and keyboard moves, mixed published/hidden rows, stale or
  incomplete ordering, and the final public order. Roll back failures.
- [ ] If the reason is approved, test upgrade from 0009, old overrides
  without reasons, atomic writes/clears, subsequent API replacement and
  absence from management JSON, public JSON and snapshot output.

### Task E.4 — incidents and templates (E3)

**Files.** E3 in the table.

**Interfaces (produces).** A list filtered by page with separate Drafts,
Active, Scheduled and Resolved views. Scheduled shows upcoming maintenance
announcements. The incident create form starts blank or copies a scoped
template's title, impact and Markdown for editing. Choose a page, one of
the four impact values and affected components with optional incident
overrides. Provide a same-origin form preview of the public text. Create
privately with initial state `investigating`. Identify automatic drafts if
present. On the detail page, show the timeline and affected components,
allow editing the fields exposed by `EditIncident`, and offer a distinct
publish action. Publication requires a published page and published
selected components. Append updates under the repository's forward-state
rules. Resolve through the separate resolution command with a final
message. A template list and form support creation and replacement.

**Interfaces (consumes).** E0 admin reads, `IncidentRepo::{get,updates,templates,execute}`,
`Command::{Create,Edit,PostUpdate,Publish,Resolve,CreateTemplate,EditTemplate}`,
`CreateIncident`, `AddUpdate`, `AffectedComponent`, `TemplateFields`, and
scoped page and component reads. E3 links to the E4 announcement URL only
when installed.

- [ ] Test page filter and cursor transitions, empty states, template
  prefill and isolation, manual and automatic drafts, layout and escaped
  Markdown preview in en and fr.
- [ ] Test role matrix, unresolved and resolved state handling, invalid
  transitions, distinct publish/resolve actions, CSRF, repeat submission,
  and rejection of foreign or unpublished affected resources at publication.

### Task E.5 — maintenance announcements (E4)

**Files.** E4 in the table.

**Interfaces (produces).** From an existing maintenance window, choose a
concrete scheduled occurrence, a published page, a title, Markdown and
at least one covered published component. Read dates and zone from the
existing calendar and send its canonical occurrence key. Show the public
text preview and a summary before publication. List, reopen and withdraw
previous announcements using their scoped rule/announcement IDs. Editing
reuses the existing announce upsert for the same rule/page/occurrence.
Show a clear empty state if no applicable published page or future
occurrence exists. Keep scheduling and announcement publication separate.

**Interfaces (consumes).** Scoped maintenance calendar/repo reads,
`page_occurrence`, `AnnounceMaintenance`,
`IncidentRepo::{announcement,execute}`, `Command::{Announce,Withdraw}`,
E0 announcement reads and Markdown preview. Use `ManageIncidents` for
announcement mutations and leave maintenance scheduling under
`ManageMaintenance`.

- [ ] Test direct and ancestor targets, unavailable or changed occurrences,
  recurrent windows, zone conversion, unpublished components and selection
  with no eligible components. Revalidate on POST using the scheduler.
- [ ] Test same-occurrence replacement, withdrawal, public scheduled
  visibility and reuse of the active calendar window. Cover Viewer,
  CSRF and foreign rule, announcement, page and component IDs.

### Task E.6 — integration and browser acceptance (E5)

**Files.** E5 in the table.

**Interfaces (consumes).** E0–E4, the composed server router, current
`Phase3` public projection and existing browser fixture patterns under
`tests/phase2_runtime/` and `tests/phase3_skeleton/`.

- [ ] Install the E0 state bundle from the existing `Phase3` instances in
  the composed router. Wire Pages and Incidents navigation and the
  announcement link on calendar rows. Exercise normal and partial router
  composition. Verify the management API, public, health and collector
  routes remain mounted.
- [ ] In a browser on an authorised runner, sign in as Editor, create a
  French draft page, add and order published components linked to fixture
  monitors, then publish. Open the public HTML and `summary.json` in a
  signed-out browser context. Verify names, order, language and absence
  of unpublished components and internal monitor details.
- [ ] Create an incident draft and check that public reads omit it.
  Publish it, post two updates (Identified, then Monitoring), and resolve
  it with a final message. Verify the timeline in public HTML/history
  and `incidents.json`. Check the active entry and override in
  `summary.json` before resolution, and their removal after it.
- [ ] Publish an announcement from an existing scheduled window and verify
  the public timing before and after withdrawal. Repeat key browser
  reads as Viewer and confirm there are no write controls. Use keyboard
  navigation for movement, form submission and error recovery in en and fr.
  Record viewport captures and verify that the public route is read-only.
- [ ] Run formatting, Clippy, locked tests and the existing public/browser
  and image regression jobs. Verify check results on the PR head.

## Open decisions

| Question for William | Recommendation |
|---|---|
| Should incident publication send subscriber notifications? | Keep v1.0.0 RSS and Atom behavior. Add explicit subscriber notifications later as opt-in delivery with a defined audience, unsubscribe and retry policy. Keep probe alert channels independent of public communications. |
| Which incident drafts should operators see and use? | List manual and existing automatic drafts in a distinct Drafts view. Make creation private and publication a deliberate action with a clear destination. Leave automatic draft generation at its existing setting. |
| How much preview is needed before publishing a page? | Ship the appearance card and public-text incident preview. If a full preview is needed, add a follow-up session-only, no-store route with an explicit draft label and tests for organisation isolation. |
| Should the reason for an operator override be saved? | Save an optional short, private reason if it must remain visible after refresh. The existing override row stores only the state and the audit event stores the action and resource. Approve 0010 only for that durable requirement. |
