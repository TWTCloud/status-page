# Automatic incident messages

Decided on 2026-12-27: write this down now, code it later. Nothing here is
started. Begin after the open console pull requests are merged, because the
settings screen belongs in the new console.

## The gap

When a monitor goes down, the public page turns red by itself, and
`DraftObserver` (`src/store/incidents/observer.rs`) prepares an incident with a
generic message. The incident stays a **draft**: until somebody publishes it,
visitors see a red service and no explanation. At night, that can last hours.

The design kept drafts private on purpose (`docs/design/all-in-one.md`,
sections 9.1 and 14). This plan makes publication an option, not the rule.

## What Atlassian Statuspage does, and what we do

Read in its documentation on 2026-12-27.

| Function | Statuspage | TWT Status |
| --- | --- | --- |
| Monitors services itself | No, relies on other tools | Yes |
| Component state set automatically | Through integrations, API or email | Yes, from the monitor |
| Incident message without a person | Through an integration or the API | Draft only |
| Incident stages, updates, templates | Yes | Yes |
| Announced maintenance | Yes, with reminders | Yes, no reminder |
| Visitor subscriptions | Email, SMS, webhook | RSS and Atom only |
| Subscription to one component | Higher plans | No |
| Report after an incident | Yes | No |
| Incidents entered after the fact | Yes | No |
| Supplier status copied automatically | Yes | No |
| Public charts of measurements | Yes | No |
| Private or per-audience pages | Yes | No: public or unlisted |
| One page in several languages | Yes | No: one language per page |
| Self-hosted, own data | No | Yes |

Atlassian advises against full automation: false alarms, missing context and
bursts of notifications. It suggests a mix of automatic and manual updates. The
rules below answer those three risks.

Sources:
[automation](https://support.atlassian.com/statuspage/docs/know-when-to-automate-your-status-page/),
[user guide](https://support.atlassian.com/statuspage/docs/read-the-statuspage-user-guide/),
[components](https://support.atlassian.com/statuspage/docs/show-service-status-with-components/).

## Behaviour

One setting per page: keep a draft (today's behaviour), or publish
automatically. Existing pages keep drafts. Page creation offers the choice.

1. **Confirmed outage.** Publish after the component has been down for a set
   delay, a few minutes by default, on top of the monitor's own retries.
2. **Two texts,** outage and slowdown, in the page's language, with the service
   name filled in. Both can be edited.
3. **Say only what is true.** The default text states what was detected and that
   news will appear on the page. It does not say a team is working on it:
   nobody may be awake. An organisation can add that sentence.
4. **One incident for a common failure.** Components that go down within the
   same few minutes join the same incident.
5. **No flapping.** A service that drops again shortly after recovering reopens
   the same incident instead of creating another.
6. **Recovery.** The page says the service responds again and moves to
   monitoring. The incident is resolved after a quiet period.
7. **People take over.** Any edit, update or stage change by a person stops
   automation for that incident for good. Later updates (investigating,
   identified, monitoring, resolved) are written by hand, as today.
8. **Marked as automatic** on the page, in the public JSON and in the feeds, and
   recorded in the audit log without an author.
9. **The team knows.** The outage alert says a message was published and links
   to the incident.

Keep a draft, whatever the setting, when:

- the component is under maintenance;
- the check could not run, for example because its collector is offline;
- every monitor of one collector fails at once, which points to the collector's
  own network rather than to the services.

## Tests that must exist

- Nothing is published before the delay, or if the service recovers first.
- Two services down together give one incident; a flapping one gives one too.
- A person's update stops automation, including a recovery at the same moment.
- A restart during the delay neither loses nor repeats the message.
- The three draft-only cases above.
- Existing pages behave exactly as before the migration.

## Order

1. Automatic messages: server first, then the console screen. This includes the
   list of incidents published while nobody was there.
2. Email subscriptions: confirmed address, one-click unsubscribe, one message at
   the start and one at the end by default, deletion of addresses, sending
   limits. It handles personal data, so it needs its own plan.
3. Report after an incident, and reminders before a maintenance.
4. Later, on request: subscription to one component, supplier status, private
   pages, public charts, pages in several languages. SMS costs money per message
   and stays out until somebody needs it.

## To decide before coding

- The default delay, the grouping window and the quiet period before closing.
- Whether a slowdown publishes a message by default, or only an outage.
