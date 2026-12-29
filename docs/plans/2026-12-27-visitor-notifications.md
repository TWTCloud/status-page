# Visitor notifications and page functions

Decided on 2026-12-27. These functions address the gaps listed in
[automatic incident messages](2026-12-27-automatic-incident-messages.md).

| Order | Function | Status on main |
| --- | --- | --- |
| 1 | Automatic messages | Merged in [#218](https://github.com/TWTCloud/twt-status/pull/218) |
| 2 | Email subscriptions | Merged in [#219](https://github.com/TWTCloud/twt-status/pull/219) |
| 3 | Browser notifications | Merged in [#232](https://github.com/TWTCloud/twt-status/pull/232). Real iPhone and Android checks pending. |
| 4 | SMS for people added by the organisation | HTTPS gateway merged in [#232](https://github.com/TWTCloud/twt-status/pull/232). Real gateway check pending. |
| 5 | Reminder before a maintenance | Merged in [#232](https://github.com/TWTCloud/twt-status/pull/232) |
| 6 | Report after an incident | Merged in [#220](https://github.com/TWTCloud/twt-status/pull/220) |
| 7 | Public charts | Merged in [#221](https://github.com/TWTCloud/twt-status/pull/221) |
| 8 | Supplier status | Merged in [#224](https://github.com/TWTCloud/twt-status/pull/224) |
| 9 | Private pages | Planned |
| 10 | Domain monitoring | Expiry in [#225](https://github.com/TWTCloud/twt-status/pull/225), DNS changes in [#226](https://github.com/TWTCloud/twt-status/pull/226) |

RSS and Atom stay as they are. They carry the same content in two formats read by
the same applications, and cost almost nothing to keep.

## 2. Email subscriptions

Open to every visitor of a page, off until the page owner turns it on. It needs
the instance's mail settings.

- The address is confirmed by a link before anything is sent.
- The visitor chooses the whole page or some services.
- By default, one message at the start of an incident and one at the end. Every
  update is a choice.
- Every message has a one-click unsubscribe (`List-Unsubscribe` header and link).
  A page's messages never carry advertising.
- Unconfirmed addresses are deleted after a day, and unsubscribed ones at once.
  Deleting a page deletes its subscribers. The owner can export and delete them.
- Limits per network, per address and per page, as for sign-up in hosted mode.
  The form gives the same answer whether or not an address is known.
- Sending goes through a queue: a large page must not delay the team's alerts.
- Addresses are encrypted at rest and never logged.

Values chosen while building it:

| Question | Choice |
| --- | --- |
| Where an unconfirmed address waits | Only in the queue, encrypted, until its message leaves. The link itself carries the request, so nothing is left to delete after a day |
| What a link of a message does | Opens a page, which asks for a press. Mail software opens links by itself |
| Unsubscribe link | On the address of the instance. It still works once the page has another address or is no longer published |
| Confirmation requests | 10 an hour per network, 40 for a whole IPv6 site, one a minute per address and page, 10 a day per address, 200 an hour per page, 1,000 an hour for the instance. `name+label` counts as `name` |
| News that could not leave | Dropped after 6 hours, or as soon as a later message replaces it. Sent again at most 4 times when the relay does not say whether it took the message |
| A service joins an open incident | Those who follow it receive the latest message. Those who follow a service that leaves the incident still hear the end |
| An incident that started before the subscription | Its next message counts as the start. Nothing if that message is the end |
| Hosted mode | The daily email limit counts these messages apart from the team's alerts, and the confirmations apart from both |
| Maintenance announcements | Opt in when publishing an announcement. An optional reminder uses the same queue and limits |

## 3. Browser notifications

Open to every visitor of a page, off until the page owner turns it on. The
visitor presses a button and receives the alert on the phone or computer, with no
address to give. The browser makers' push services carry the messages: there is
no provider account to open and no price per message.

- The browser asks for permission only after a press on the button. After a
  refusal, the page explains how to change it and does not ask again.
- Same choices and defaults as email: the whole page or some services, one message
  at the start of an incident and one at the end. The same button stops them.
- A later message replaces the previous one of the same incident, waiting
  (`Topic`) or displayed (`tag`). A phone that was off shows the current state,
  not every step. `Topic` is readable by the push service: use a random value.
- A press on the notification opens the incident.
- Same queue as email. A push service that answers 404 or 410 ends the
  subscription, which is deleted at once.
- The button is hidden where it cannot work: page over HTTP, embedded widget,
  frozen copy, browser without support.

**iPhone and iPad.** Notifications only work once the page is added to the Home
Screen. The button explains how. The page has a web app manifest, allowed by
`manifest-src 'self'` in the page's security policy.

**Page address.** A subscription belongs to the address of the page. Changing the
address or the domain loses the subscribers: the console says so before the
change. One service worker per page, which only receives messages and presses: no
cache and no interception of requests. For a page [hosted
elsewhere](2026-12-16-external-status-shell.md), `export-shell` adds the worker
and the manifest, and the subscription route accepts that address only.

**Security.**

- The browser supplies the address the server will call, so a stranger could give
  any address. Accept HTTPS addresses of the known push services only (Google,
  Mozilla, Microsoft, Apple), follow no redirect, and apply the outbound address
  policy.
- Content is encrypted for the browser ([RFC 8291](https://www.rfc-editor.org/rfc/rfc8291)):
  the push service sees when a message leaves, not what it says. 3,993 bytes at
  most.
- The instance signs its messages with its own key
  ([RFC 8292](https://www.rfc-editor.org/rfc/rfc8292)), created on first use,
  encrypted at rest and included in backups. Losing it loses every subscriber.
- Subscription addresses and keys are encrypted at rest and never logged: whoever
  has them can reach the visitor's browser.
- Limits per network and per page. Deleting a page deletes its subscribers.
- `aws-lc-rs`, already used, has the algorithms needed. No new cryptography
  library.

Checked on 2026-12-27:
[Push API](https://developer.mozilla.org/en-US/docs/Web/API/Push_API),
[iPhone and iPad](https://webkit.org/blog/13878/web-push-for-web-apps-on-ios-and-ipados/),
[RFC 8030](https://www.rfc-editor.org/rfc/rfc8030). Try it on a real iPhone and a
real Android phone before the release.

## 4. SMS

Only for people the organisation adds. There is no SMS field on the public page:
open forms attract robots that make a service send paid messages to premium
numbers.

- The organisation adds a number. The person confirms with a code and can stop at
  any time from the link in the message, or by answering STOP when the provider
  supports it.
- Start and end of an outage by default. Short text with the page's address.
- A list of allowed country prefixes, and a daily limit per organisation. Reaching
  it alerts the team instead of failing in silence.
- The same connection also serves the team's own alerts, as a new channel.
- Numbers are encrypted at rest and never logged.

Each organisation chooses how messages are sent:

| Connection | For |
| --- | --- |
| HTTP address of your choice | Any gateway with an HTTPS API: address, key, field names, fixed extra fields, idempotency header |
| SMS Gate | An Android phone with its own SIM card |
| OVHcloud | Provider account |
| Twilio | Provider account |

Start with the HTTP connection, which covers most gateways, then the three others
as separate modules. A test button sends one message to a number confirmed by the
person testing. A retry uses the same idempotency key, so a timeout never sends
the message twice when the gateway enforces that key.

The HTTPS connection uses a JSON POST with Bearer authentication. Its daily
limit is shared by invitations, tests, incident messages and team alerts. The
gateway must enforce idempotency for the supplied header.
[Setup and use](../operations/sms.md).

## 5. Reminder before a maintenance

One optional reminder per announced maintenance, 24 hours before by default, to
the same subscribers. Moving the maintenance moves the reminder. Cancelling it
sends a cancellation only if the announcement or the reminder was already sent.

The console suggests 24 elapsed hours. Subscribers only receive a reminder if
the relay accepted their announcement before the reminder became due.
The scheduler keeps the same announcement when a new start can be identified,
and cancels it when an edited rule removes the occurrence. The stored queue
and acceptance records survive a restart.

## 6. Report after an incident

Written by a person after the resolution: what happened, the impact, the cause,
what changes. Draft, then published below the incident and in the feeds. Sending
it to subscribers is a choice made when publishing. The tool fills in the dates,
the duration and the services, and never guesses a cause.

- The email goes to those the incident concerned and who followed the page before
  it was over. A report withdrawn before it leaves is not sent.
- Reopening the incident returns the report to draft.

## 7. Public charts

Response time of a service over a day, a week or 90 days. The averages are already
stored (`stat_hourly`, `stat_daily`), so nothing new is measured. Off by default,
chosen service by service: response times can reveal how a system is built. Charts
come as cacheable JSON, with a text equivalent for screen readers.

## 8. Supplier status

A service can follow a supplier's own page instead of a monitor. Many suppliers
publish `/api/v2/summary.json`, checked on two of them on 2026-12-27, and our
`summary.json` has the same shape, so another TWT Status page can be followed too.

- The owner gives the address and picks the supplier's services.
- The page says where the state comes from and when it was read.
- A supplier that cannot be read shows as unknown, never as operational.
- Reads go through the outbound address policy, with a size and time limit, and
  are shared between pages that follow the same supplier.
- In automatic modes, the message names the supplier as the source.

## 9. Private pages

An organisation can already create one page per customer and publish the same
service on several pages. What is missing is access control: "unlisted" only
hides the address.

- A page can require sign-in: the visitor enters an address, and receives a code
  if the owner added that address or its domain. No password to manage.
- Public JSON, feeds, badges, the widget, history and the backup copy follow the
  same rule. The backup copy in object storage is the difficult part: a private
  page must not leave a readable copy there.
- An incident belongs to one page today. Publishing it on several customers' pages
  at once is part of this step.
- A browser notification can appear on a locked screen: for a private page, it only
  says that an update is available.

## 10. Domain monitoring

These checks alert the team about domain expiry and changes to DNS settings.
A domain lost by mistake can take the website and mail down together.

**Expiry.** A new `domain` monitor reads the registration over RDAP, using the
list of servers published by IANA.

- Read once a day, at a spread-out time: registries limit queries.
- Warnings 60, 30, 14, 7 and 1 days before by default. A renewal seen at the
  registry ends them.
- Warnings use the team's channels. The team can also name a contact for each
  domain, such as the customer who pays for it, reached by email or by SMS with
  the confirmation and limits of steps 2 and 4.
- A domain on hold, in redemption or pending deletion raises an alert at once.
- A registry that cannot be read gives "unknown", never "up" or "down".
- Checked on 2026-12-27: `.fr`, `.com` and `.org` publish the date. `.eu`, `.de`,
  `.be`, `.ch`, `.it`, `.es` and `.io` are not in IANA's list: the team types the
  date, and the console says it was typed.
- Only dates, status, registrar and name servers are kept. RDAP answers can
  contain a person's contact details, which are never stored or logged.

**Changed settings.** The team records a reference for the name servers, the mail
servers, SPF, DMARC and the DKIM selectors it names. A difference raises an alert
with the value before and after, and a person accepts the new reference or fixes
the domain.

- Cloudflare (`1.1.1.1`) gives the first read, Quad9 (`9.9.9.9`) confirms a
  difference. A failed read or two different answers keep the reference and are
  shown as unconfirmed, without an alert.
- Website addresses (`A`, `AAAA`) are optional: some hosts change them often.

Neither check opens an incident on a public page. The tool never buys, renews,
transfers or edits a domain.

## For every step

- Server first, then the console screen, in French and English, with a formal
  address in French.
- Off for existing pages. The migration changes nothing that visitors see.
- An independent review of steps 2, 3, 4 and 9, which handle personal data and access.
- No Stable release without the maintainer's agreement.
