# Quotas, allowed targets and open sign-up

These tools are for an operator who hosts several organisations on one
instance. They change nothing until an administrator uses them: a new or
updated instance has no limit, contacts any address and has its sign-up closed.

Everything is under **Platform → Users → Organisations, limits and sign-up**
(`/platform/organisations`) and in the API under `/api/v1/platform/`. In the
console, it is **Platform → Organisations**. Only a platform
administrator can read it. Changes ask for a recent confirmation of
identity, like the other platform settings, and are written to the platform
audit.

## Quotas

| Limit | API field | What counts |
| --- | --- | --- |
| Monitors | `max_monitors` | Every monitor, groups and paused ones included |
| Status pages | `max_pages` | Every page, drafts included |
| Private collectors | `max_collectors` | The collectors of the organisation, not the shared ones |
| Shortest interval | `min_interval_s` | The interval and the retry interval, 20 to 86,400 seconds. Groups are not concerned |
| Emails a day | `max_emails_per_day` | Invitations, sent again included, and the email channels, tests included. From midnight UTC. Messages to the subscribers of status pages: see below |

An empty field, or `null` in the API, is no limit. `PUT
/api/v1/platform/organisations/{id}/quota` replaces the five limits at once, so
send the ones to keep.

The server checks a limit when a monitor, a page or a collector is created, and
the shortest interval also when a monitor is changed. The email limit is checked
at each email. A refusal is a `422` with one of these codes:

| Field | Code |
| --- | --- |
| `quota` | `monitors_reached`, `pages_reached`, `collectors_reached`, `emails_reached`, `suppliers_reached` |
| `interval`, `retry_interval` | `below_quota` |

Lowering a limit deletes nothing and slows nothing down. The organisation keeps
what it has, cannot add more, and must respect the shortest interval at the next
change of each monitor.

Live updates of the monitor list have fixed limits on every installation: 10 open
at once per account or token, 50 per organisation and 500 in all. Beyond them the
server answers `429` with `too_many_live_updates`, and the page no longer updates
by itself.

The status of suppliers also has fixed limits on every installation: an
organisation follows 20 supplier addresses at most, counted once however many
components show them, and the instance follows 1,024. Each address is read once a
minute, and each host at most 12 times a minute.

An alert above the email limit is dropped, not sent the next day. The channel
shows **Email limit reached**, and the other channels of the monitor still
receive the alert. The codes that people ask for to sign in or to verify their
address are not counted.

The messages to the subscribers of status pages have the same limit, counted
apart: first the messages about incidents, then the confirmations that visitors
ask for. An organisation limited to 50 emails a day can therefore send up to 150.
A message above the limit is not queued. One network can ask for a quarter of the
confirmations of the day, so that a single visitor leaves some to the others.
The usage shown for an organisation only counts the emails to its team.

## Suspending an organisation

A suspended organisation stops its checks, its pages answer 404 and its members
cannot open it. Its private collectors stay connected with nothing to check.
Alerts and invitations waiting to be sent stay in the queue and expire at their
usual time. Nothing is deleted, and resuming it brings everything back.
Copies already published to an external bucket are separate files: check them
yourself when a page must disappear at once.

## Allowed targets

A self-hosted instance monitors private addresses on purpose, so nothing is
refused by default. When strangers can create monitors, turn on **Refuse
private, local and reserved addresses** under **Allowed targets**, or send
`PUT /api/v1/platform/target-policy`:

```json
{ "enabled": true, "denied_networks": ["198.51.100.0/24"] }
```

It applies to every organisation, yours included, for:

- the monitors run by this server and by the shared collectors, **Test now**
  included;
- the channels whose address is chosen by a member: webhook, Discord, Slack,
  Microsoft Teams, Google Chat, Mattermost, ntfy, Gotify and Matrix. An email
  to a literal address, such as `someone@[10.0.0.1]`, is refused too.

Private collectors are not concerned: they run in the network of their owner.
To monitor a private address while the protection is on, use one.

The address is checked after the name is resolved and again after each
redirect, in IPv4 and IPv6, and the connection uses the address that was
checked. A refused monitor is down with the message `target not allowed`, and a
refused channel shows **Address not allowed**.

The addresses of the machine that runs the check are refused too, the public ones
included. A container does not hold the public address of its host.

**Other networks to refuse** takes up to 64 addresses or networks. Add the other
public addresses of the platform, and that of the host when the server runs in a
container: a request sent from inside may skip the firewall in front of them.

### Types that stop working

Some monitors choose their address in a way that cannot be checked, use a socket
of this server or contact many hosts at once. They are down while the protection
is on, except on a private collector:

- Kafka, whose servers announce the addresses to contact;
- Tailscale;
- Docker without an address, which reads the local socket;
- HTTP through a proxy;
- DNS with more than 4 servers.

An HTTP monitor follows at most 10 redirects, whatever its own setting.

### Twelve checks a minute for one host

While the protection is on, one host receives at most 12 checks a minute from
the whole instance, so that many accounts cannot flood it. The next ones wait
for their turn and nothing is reported down. **Test now** answers that the host
is busy.

- 12 monitors at 60 seconds fill one host, all organisations included. With 24,
  each runs every two minutes.
- The server and the active shared collectors share the 12 equally, at least one
  each: with one shared collector, 6 and 6. Above 11 shared collectors the total
  exceeds 12.
- The limit counts the name of the host, not its address: unrelated sites share
  the addresses of a content network. Several names of one server count
  separately.
- A redirect also counts for the host it leads to.
- Organisations that wait for the same host are served in turn: the checks of one
  do not all pass before those of another.
- The public DNS servers of Cloudflare, Google, Quad9 and OpenDNS are not counted
  when a DNS monitor asks them.

### Before turning it on

1. Update every shared collector. An earlier version cannot apply the
   protection, so it receives no monitor while the protection is on, and its
   monitors show no data.
2. Move your own monitors of private addresses to a private collector.
3. Check that this server reaches IPv4 sites without NAT64: `64:ff9b::/96` is
   refused. If your network translates with a prefix of its own, add that prefix
   to the networks to refuse.

A change applies at once on this server, and within 30 seconds on the shared
collectors.

## Open sign-up

> Before opening sign-up to the Internet, turn on the protection above. Without
> it, a monitor or a webhook of a stranger can reach a private address from this
> server and from the shared collectors. The switch works without it for a
> company or a trusted network.

Opening it needs:

- a mail relay, because each address is verified with a code;
- password sign-in, because the new account signs in with a password;
- the five limits for the organisations created that way. Changing them later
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

The limits, the allowed targets and the sign-up settings are rows of the existing
`setting` table. An earlier version starts normally and ignores them: limits stop
being applied, private addresses can be contacted again, and sign-up disappears
if that version does not have it. Close sign-up before going back. A suspended organisation stays suspended, but that version
has no screen to resume it, so resume it first.
