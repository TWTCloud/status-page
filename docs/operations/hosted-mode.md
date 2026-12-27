# Quotas, suspension and open sign-up

These tools are for an operator who hosts several organisations on one
instance. They change nothing until an administrator uses them: a new or
updated instance has no limit and its sign-up is closed.

Everything is under **Platform → Users → Organisations, limits and sign-up**
(`/platform/organisations`) and in the API under `/api/v1/platform/`. Only a
platform administrator can read it. Changes ask for a recent confirmation of
identity, like the other platform settings, and are written to the platform
audit.

## Quotas

| Limit | API field | What counts |
| --- | --- | --- |
| Monitors | `max_monitors` | Every monitor, groups and paused ones included |
| Status pages | `max_pages` | Every page, drafts included |
| Private collectors | `max_collectors` | The collectors of the organisation, not the shared ones |
| Shortest interval | `min_interval_s` | The interval and the retry interval, 20 to 86,400 seconds. Groups are not concerned |

An empty field, or `null` in the API, is no limit. `PUT
/api/v1/platform/organisations/{id}/quota` replaces the four limits at once, so
send the ones to keep.

The server checks a limit when a monitor, a page or a collector is created, and
the shortest interval also when a monitor is changed. A refusal is a `422` with
one of these codes:

| Field | Code |
| --- | --- |
| `quota` | `monitors_reached`, `pages_reached`, `collectors_reached` |
| `interval`, `retry_interval` | `below_quota` |

Lowering a limit deletes nothing and slows nothing down. The organisation keeps
what it has, cannot add more, and must respect the shortest interval at the next
change of each monitor.

## Suspending an organisation

A suspended organisation stops its checks, its pages answer 404 and its members
cannot open it. Its private collectors stay connected with nothing to check.
Alerts and invitations waiting to be sent stay in the queue and expire at their
usual time. Nothing is deleted, and resuming it brings everything back.
Copies already published to an external bucket are separate files: check them
yourself when a page must disappear at once.

## Open sign-up

> Do not open sign-up to the Internet yet. Nothing stops a monitor on the
> built-in or a shared collector, or a webhook channel, from reaching a private
> address of your network. Invitations and email channels have no limit per
> organisation either. The switch suits a company or a trusted network.

Opening it needs:

- a mail relay, because each address is verified with a code;
- password sign-in, because the new account signs in with a password;
- the four limits for the organisations created that way. Changing them later
  does not affect the organisations that exist.

A person enters an address, receives a code valid for one hour, then chooses a
password and names the organisation. The answer is the same whether or not the
address has an account. The account owns that organisation and cannot create
others unless an administrator allows it in **Platform → Users**.

| Scope | Limit |
| --- | --- |
| Network (an IPv4 address or an IPv6 /64) | 5 codes an hour, 3 accounts a day |
| IPv6 /48 | 20 codes an hour, 12 accounts a day |
| Email address | 1 code a minute, 5 a day |
| Instance | 100 codes an hour |

Behind a reverse proxy, set `trusted_proxies`. Without it every visitor shares
the address of the proxy, and so its limits.

To close sign-up, clear the switch. Codes already sent are refused while it is
closed.

## Going back to an earlier version

The limits and the sign-up settings are rows of the existing `setting` table. An
earlier version starts normally and ignores them: limits stop being applied, and
sign-up disappears. A suspended organisation stays suspended, but that version
has no screen to resume it, so resume it first.
