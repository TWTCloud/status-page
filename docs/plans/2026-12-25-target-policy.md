# Target policy for hosted mode

Third lot of phase 6 of the [design](../design/all-in-one.md) (§7), listed in the
[hosted mode plan](2026-12-25-hosted-mode.md) §4. When enabled, it prevents monitors and channels
within its scope from reaching private, local and reserved addresses.

The policy, per-host limits and email quotas landed in [#189](https://github.com/TWTCloud/twt-status/pull/189).
The React controls followed in [#191](https://github.com/TWTCloud/twt-status/pull/191). The policy is
off by default. See the [operator guide](../operations/hosted-mode.md#allowed-targets) for setup,
collector compatibility and limits.

## 1. Original base

None of the pull requests that change the same files was merged when this lot started.

| Pull request | Branch | Stands on | Brings here |
| --- | --- | --- | --- |
| 177 | `feat/canaux-notification` | 172, itself on 169 and 166 | 5 channels: Gotify, Pushover, Matrix, Google Chat, Mattermost |
| 180 to 183 | `feat/moniteur-docker` … `feat/moniteur-globalping` | 179, itself on 177 | 4 monitor types: Docker, game server, Tailscale, Globalping |
| 186 | `feat/mode-heberge` | `main` | Quotas, sign-up, organisations screen and `hosted-mode.md` |

183 contains 177, 179 to 182, and an earlier state of 166, 169 and 172, which received `main` on 25
December. That update changes nothing in `src/probe/`, `src/notify/`, `src/engine/` or `src/agent/`.
Neither 183 nor 186 contains the other. A trial merge of the two tips reports no conflict (text
only, nothing was compiled).

| Base | For | Against |
| --- | --- | --- |
| **186 and 183 merged together** (chosen) | Every type and channel is covered and tested once. The email limit and the screen of 186 are there | The pull request targets `feat/moniteur-globalping`, so its diff also shows 186 until 186 is on `main` and the chain is updated |
| Wait for `main` | Cleanest diff | Nine chained pull requests and 186 have to be merged first |
| 186 alone | Short diff on top of 186 | The 4 types and 5 channels above are not covered. A second lot is needed before sign-up can open |

## 2. Choices

| Question | Choice | Why |
| --- | --- | --- |
| Who turns it on | One switch for platform administrators, off by default, in a `setting` row `target_policy` | A self-hosted instance monitors private addresses on purpose. No migration |
| What it covers | The built-in collector, shared collectors, "test now" and the channels of every organisation | An exception for one organisation would be one more way in. The operator monitors a private network with a private collector |
| Private collectors | Never concerned | They run in the network of their owner |
| Where the address is checked | On the resolved `SocketAddr`, just before the connection. The connection then uses that address, with no second lookup | A name can resolve to something else a moment later (DNS rebinding) |
| Several addresses for a name | Refused ones are removed. Nothing left means refused | Only the remaining ones can be contacted |
| A new monitor type or channel | Exhaustive `match` with no default arm | The build fails until its author says how it is guarded |
| Result of a refusal | Monitor down with a fixed message, "target not allowed". Channel: outcome `target_refused`, no retry | Visible, and never confused with an outage |
| Opening sign-up without the policy | Still possible, with the current warning | A company may open sign-up on its own network. The warning goes away once the policy is on |

### Refused addresses

- **IPv4:** `0/8`, `10/8`, `100.64/10`, `127/8`, `169.254/16`, `172.16/12`, `192.0.0/24`,
  `192.0.2/24`, `192.88.99/24`, `192.168/16`, `198.18/15`, `198.51.100/24`, `203.0.113/24`, `224/4`,
  `240/4`.
- **IPv6:** everything outside `2000::/3`, which covers loopback, ULA, link-local, multicast and
  NAT64. Inside it: `2001::/23` (Teredo included), `2001:db8::/32`, `2002::/16` (6to4) and
  `3fff::/20`. An IPv4-mapped address is first converted, then follows the IPv4 list.
- **Cloud metadata:** already in the ranges above, except `168.63.129.16` (Azure), which is a public
  address and needs its own entry.
- **Networks added by the operator:** an optional list next to the switch. The public address of the
  server is not private, yet reaching it from the inside can bypass the firewall in front of it.

## 3. Connection points identified before implementation

The tables record the audit of the tips of 183 and 186 and the work planned for #189.
"Common resolver" is `ProbeCtx::resolve` in `src/probe/mod.rs`.

### Monitors

| Type | Connects in | Before #189 | Planned for #189 |
| --- | --- | --- | --- |
| `http`, `keyword`, `json-query` | `http.rs`, `final_response` and `follow_redirects` | `reqwest` resolves by itself | Guarded clients with their own resolver. Also check the host of every hop when it is a literal address: `reqwest` skips the resolver for those |
| Same, certificate reading | `tls.rs`, `CertificateProbe::read` | Reuses the address of the response | Nothing: that address was already checked. Covered by a test |
| Same, through a proxy | `proxy.rs` | Refused on shared collectors only | Refuse on the built-in collector too when the policy is on |
| `ping` | `ping.rs`, `resolve` | Own lookup, first address | Check, then keep the first allowed address |
| `port` | `port.rs`, `connect` | Own lookup | Check before `TcpStream::connect` |
| `dns` | `dns.rs`, `query` | Contacts the addresses in `servers` | Check each server. The answer is not a target |
| `snmp`, `mysql`, `postgres`, `sqlserver`, `mongodb`, `redis`, `smtp`, `grpc-keyword`, `mqtt`, `rabbitmq`, `radius`, `sip-options`, `websocket-upgrade` | One call per file | Common resolver | Resolve through the context instead of the deadline |
| `game-server` (183) | `game_server.rs`, `source` and `minecraft` | Common resolver, twice | Same |
| `docker` (183) | `docker.rs`, `probe` | Address: shared client. No address: **socket of the operator** | Guarded client. Refuse the socket: any organisation could read the containers of the host |
| `tailscale-ping` (183) | `tailscale_ping.rs`, `probe` | Socket of the operator, private address by nature | Refuse |
| `globalping` (183) | `globalping.rs`, `measure` | Fixed public service, which contacts the target | Allowed. The per-host limit counts the target |
| `kafka-producer` | `kafka_producer.rs`, `produce` | The library resolves, then connects to the brokers the server announces. Its documentation shows no hook to filter them | Refuse |
| `push`, `group` | None | No outgoing connection | Nothing |

Shared collectors already accept only `http`, `keyword`, `json-query`, `dns`, `port` and `ping`,
without a proxy (`eligibility` in `src/collector_contract.rs`). The other rows concern the built-in
collector.

The guarded clients have their own connection pool. Otherwise a connection opened to a private
address before the policy was turned on could be used again.

### Ways to run a monitor

| Path | File |
| --- | --- |
| Scheduled check, built-in collector | `src/engine/mod.rs`, `scheduled_check` and `check` |
| "Test now" | `src/admin/runtime/monitors.rs`, `test_now`, through `test_probe_context` |
| Shared collector | `src/agent/mod.rs`, `run_client`: the context is created on another machine |

The collector learns the policy from a response header, like the update order, on 200 and 304. A
shared collector announces an option `target-policy`. While the policy is on, the server gives no
monitor to a shared collector without that option: an old version would ignore the policy silently.
A change reaches a collector at its next poll, 30 seconds at most.

### Channels

All go through one client in `src/notify/mod.rs`, which already follows no redirect.

| Channel | Address chosen by | Planned for #189 |
| --- | --- | --- |
| `webhook`, `discord`, `slack`, `teams`, `ntfy` | Organisation | Guarded client and literal address check |
| `google_chat`, `mattermost`, `gotify`, `matrix` (177) | Organisation | Same |
| `telegram`, `pushover` (177) | Operator or fixed | Keep the current client: the operator may run a local Telegram relay |
| `email` | Relay of the operator | No connection to a chosen address. Refuse a recipient such as `user@[10.0.0.1]`, which the relay could contact. Email limit, §4 |

### Not concerned

Identity providers, database and page copies on S3, updates and the mail relay: only the platform
operator sets those addresses. Custom domains (178) open no outgoing connection.

## 4. Email limit per organisation

- New optional number in `Quota` (186): emails a day. Absent means no limit. Required to open
  sign-up, like the four others. No migration.
- One counter for invitations, sent again included, and email channels, tests included, for each UTC
  day. It is a `setting` row next to the quota: `login_throttle` is emptied on its own schedule.
- An invitation above the limit is refused with `quota: emails_reached`. An alert above the limit is
  dropped with the outcome `mail_limit_reached`, shown on the channel. It is not retried: old alerts
  would all leave together the next day.
- An alert counts once the relay accepted it, so an outage of the relay does not use up the limit. An
  invitation counts when it is queued.
- Password and address codes of an account are not counted: they have their own limits.

## 5. Twelve checks a minute per host

- Applies only while the policy is on, to the built-in and shared collectors and to "test now".
- The key is the host name in lower case without its final dot, or the address. Not the resolved
  address: thousands of unrelated sites share the addresses of one CDN.
- Twelve starts in any 60 seconds, in memory. Above that the check waits for its turn, first come
  first served, before it takes one of the global check slots. Nothing is reported down: 24
  monitors at 60 seconds on one host each run every two minutes.
- A redirect to another host counts on that host. If it has no room, no result is recorded and the
  next check waits for room there too. Otherwise redirects would get around the limit.
- One check counts once for its host, so it follows at most 10 redirects. A DNS monitor counts for each
  server it lists, so more than 4 servers are refused.
- "Test now" does not wait: it answers `target_busy`.
- **Whole instance.** Each shared collector is another process. The server divides the 12 between
  the built-in collector and the active shared collectors, at least 1 each, and sends each share in
  the header of §3. With one shared collector: 6 and 6.
- **Consequence to know:** 12 monitors at 60 seconds fill one host for the whole instance, all
  organisations included. A popular site monitored by many customers is checked less often.

## 6. Original implementation order

1. Policy: ranges, setting, resolver, unit tests of the ranges.
2. Monitors: `http` and redirects, `ping`, `port`, `dns`, common resolver, refused types.
3. Channels.
4. Shared collectors: option, header, refusal of old versions.
5. Per-host limit and its shares.
6. Email limit.
7. Platform screen and API (switch, networks, emails a day), French and English texts, conditional
   warning, `docs/operations/hosted-mode.md`.

## 7. Original test plan

- **Ranges:** first and last address of each range, the neighbours outside, IPv4-mapped, 6to4,
  Teredo, NAT64, Azure, operator networks.
- **Each monitor type:** policy on, listener on the loopback address. The monitor is down with the
  fixed message and **the listener received nothing**. Policy off: same result as today.
- **Redirect:** the policy of the test refuses `127.0.0.2` only. `127.0.0.1` redirects to it, by
  address and by name, and the second hop is refused.
- **Pool:** a connection opened before the policy is not used after it.
- **Each channel:** same method. Telegram with a local relay still works.
- **Private collector:** same monitor, policy on, still runs. **Shared collector:** refused, and an
  old version receives no monitor.
- **Limits:** the 13th check in a minute waits, a redirect counts on its host, shares with 0, 1 and
  12 shared collectors. The email limit for an invitation, an alert and a test.

See `src/target_policy/tests.rs`, `tests/hosted_mode.rs`, `tests/phase2_channels.rs` and
`tests/phase4_agent_api.rs` for coverage on `main`.

## 8. Known limits

- Names are resolved by the resolver of the server. "Target not allowed" instead of "DNS resolution
  failed" tells that an internal name exists, not what is behind it.
- The limit of §5 counts names. Several names of one server count separately.
- Above 11 shared collectors, one check each makes more than 12 a minute.
- An operator who opens sign-up without the policy sees the warning and nothing more.
- A server that reaches IPv4 sites through NAT64 cannot use the policy: `64:ff9b::/96` is refused. A
  NAT64 prefix of the operator is unknown here and belongs to the networks it adds.
- An email goes through the relay of the operator, which finds the server of the recipient itself. Only
  a literal address is refused here.
- No CAPTCHA and no list of disposable addresses, as in the previous lot.
