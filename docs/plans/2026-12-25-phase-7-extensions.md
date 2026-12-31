# Phase 7: extensions, implementation plan

**Goal:** add what someone leaving Uptime Kuma still misses: more notification
channels, the import of a Kuma database, and the Docker, game server, Tailscale
and Globalping monitors. OIDC sign-in, the other item of phase 7, is already
delivered.

**Spec:** [Design, §§8.2, 8.3, 9.4 and 13](../design/all-in-one.md).

One pull request per item, stacked in this order, on top of the React console
(#172) because every item but the import adds form fields to it.

| Order | Item | Merged pull request |
| --- | --- | --- |
| 1 | Gotify, Pushover, Matrix, Google Chat, Mattermost | [#177](https://github.com/TWTCloud/twt-status/pull/177) |
| 2 | `import-kuma FILE` | [#179](https://github.com/TWTCloud/twt-status/pull/179) |
| 3 | `docker` monitor | [#180](https://github.com/TWTCloud/twt-status/pull/180) |
| 4 | `game-server` monitor | [#181](https://github.com/TWTCloud/twt-status/pull/181) |
| 5 | `tailscale-ping` monitor | [#182](https://github.com/TWTCloud/twt-status/pull/182) |
| 6 | `globalping` monitor | [#183](https://github.com/TWTCloud/twt-status/pull/183) |

## Rules common to all

- **Secrets** go through the sealed paths that exist: `Credentials` for
  channels, `spec!(... secrets {...})` for monitors. They are written only.
- **Results** use the fixed `Failure` vocabulary. No reply body, container name
  or address reaches a heartbeat, a notification or a log.
- **No new SSRF.** Requests use `restricted_client`: no redirect, no
  environment proxy. New monitor types stay out of `SHARED_PROBES`, so a shared
  collector refuses them. Nothing new is served by the public router (§9.4).
- **Local sockets are the operator's choice, not the form's.** A path typed in
  a form would let an organisation administrator reach any Unix socket of the
  host. The Docker and Tailscale sockets are named by an environment variable of
  the server or collector, and are off without it.
- **One process, one binary.** The design refuses a second process in the
  container, so the Tailscale check talks to the `tailscaled` local API instead
  of running the `tailscale` command.
- The `kind` lists checked by SQLite are dropped, once for `notification` and
  once for `monitor`. The Rust enums already refuse an unknown kind, and the next
  addition will not rebuild a table. Migration files start at 0023: 0022 is taken
  on `main` by the user groups.

## Items

1. **Channels.** One module per provider in `src/notify/`. Google Chat and
   Mattermost are incoming webhooks. Matrix sends with a transaction ID taken
   from the queued job, so a retry is not shown twice. It writes in clear, not
   in encrypted rooms.
2. **Kuma import.** Reads `kuma.db` (1.x and 2.x on SQLite) read-only and builds
   the existing import document, applied in one transaction. A monitor that
   cannot be converted is listed with its reason and never stops the others.
   History, status pages, maintenance windows and users are not imported.
   Kuma 2 on MariaDB is not supported.
3. **Docker.** `GET /containers/{name}/json` on the declared socket or on an
   HTTP(S) address such as a read-only socket proxy. UP when the container runs
   and is not paused, restarting or unhealthy.
4. **Game servers.** Two protocols written here: Source query (A2S, used by most
   Steam games) and Minecraft Java status. No dependency.
5. **Tailscale.** `POST /localapi/v0/ping` on the declared `tailscaled` socket.
   Only Tailscale addresses are accepted.
6. **Globalping.** Ping, HTTP and DNS from one probe at a chosen place. A quota
   or an outage of Globalping itself gives no result rather than a false outage.

## Proof

The pull requests record automated tests and service checks.

- Gotify, Matrix and Mattermost passed against real services. Pushover and Google Chat still need
  test destinations. [Notification results](https://github.com/TWTCloud/twt-status/pull/177#issuecomment-8070272041)
- Minecraft Java status passed against Cuberite. Source/A2S passed against fixtures. The official
  dedicated server started on Hyper-V without a map, so the `Up` result against a running Source
  session remains to be checked. [Minecraft results](https://github.com/TWTCloud/twt-status/pull/181#issuecomment-8069948974) · [Source results](https://github.com/TWTCloud/twt-status/pull/181#issuecomment-8070758723)
- Tailscale ping passed against two `tailscaled` nodes on a private Headscale network.
  [Tailscale results](https://github.com/TWTCloud/twt-status/pull/182#issuecomment-8070126425)
- Globalping HTTP, ping and DNS passed against the public service without a token. The authenticated
  case remains to be checked. [Globalping results](https://github.com/TWTCloud/twt-status/pull/183#issuecomment-8070344924)
