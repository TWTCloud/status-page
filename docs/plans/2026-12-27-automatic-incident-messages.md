# Automatic incident messages

Decided on 2026-12-27, built on 2026-12-28. Next: [visitor notifications and
page functions](2026-12-27-visitor-notifications.md).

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
| Incident message without a person | Through an integration or the API | Yes, chosen per page and per service |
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

No single rule fits every service: one probe failure can mean a real outage for
one service and nothing serious for another. The mode is therefore set on the
page and can be changed on each service.

| Mode | What happens once the monitor confirms the outage |
| --- | --- |
| Manual | A draft is prepared and the team's alert links to it. Nothing is published. |
| After a delay | The team is alerted and can publish now, edit or cancel. Without an answer, the message is published at the end of the delay. |
| Immediate | The message is published at once and the team is alerted. |

- Each service follows its page unless it has its own mode or delay.
- Outage and slowdown have separate modes. A new page starts with drafts for
  slowdowns.
- Existing pages stay exactly as before: a draft for an outage, nothing for a
  slowdown. A new page suggests "after a delay", 5 minutes, for outages.
- The alert links to the console, where the choice needs a signed-in person with
  the right to manage incidents. Opening the link changes nothing, because chat
  tools open links to build previews.

1. **Confirmed outage.** The monitor's own retries confirm the outage. The delay,
   when there is one, starts after that. A service that recovers first cancels
   the publication and leaves the draft.
2. **Two texts,** outage and slowdown, in the page's language, with the service
   name filled in. Both can be edited.
3. **Say only what is true.** The default text states what was detected and that
   news will appear on the page. It does not say a team is working on it:
   nobody may be awake. An organisation can add that sentence.
4. **One incident for a common failure.** Components of a page that go down
   within the same few minutes join the same incident. A service in manual mode
   never joins a published incident by itself: the console suggests adding it.
5. **No flapping.** A service that drops again shortly after recovering reopens
   the same incident instead of creating another. If it never settles, the page
   says that the situation is unstable, then waits for the end to speak again.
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

- Each mode, on the page and on a service that differs from its page.
- Nothing is published before the delay, after a cancellation, or if the service
  recovers first.
- Opening the alert link without choosing changes nothing.
- A service in manual mode is never published with the others.
- Two services down together give one incident; a flapping one gives one too.
- A person's update stops automation, including a recovery at the same moment.
- A restart during the delay neither loses nor repeats the message.
- The three draft-only cases above.
- Existing pages behave exactly as before the migration.

## Values chosen

Only the delay is editable: no real case needs the others yet.

| Value | Choice | Why |
| --- | --- | --- |
| Common failure | 5 minutes | Services checked every minute, with a few retries, confirm the same failure within that time. |
| Quiet period before closing | 10 minutes, or two intervals of the monitor when longer | Ten checks at the usual interval, and at least two for a slower monitor, confirm the recovery. |
| Location in doubt | At least two monitors of the location, all failing; wait up to 90 seconds for one that answers | One monitor alone proves nothing about its network. |
| Slowdown | 3 checks in a row above the threshold | One slow answer is not a slowdown. |
| Delay | 1 minute to 24 hours, 5 minutes by default | Enough for somebody awake to answer, short for visitors. A new delay also applies to the messages still waiting. |
| Messages of one incident | 9, then the closing one | Nobody reads a longer list about an unstable service. |
