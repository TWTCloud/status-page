# Phase 7: extensions, implementation plan

**Goal:** add what someone leaving Uptime Kuma still misses: more notification
channels, the import of a Kuma database, and the Docker, game server, Tailscale
and Globalping monitors. OIDC sign-in, the other item of phase 7, is already
delivered.

**Spec:** [Design, §§8.2, 8.3, 9.4 and 13](../design/all-in-one.md).

One pull request per item, stacked in this order, on top of the React console
(#172) because every item but the import adds form fields to it.

| Order | Item | Why here |
| --- | --- | --- |
| 1 | Gotify, Pushover, Matrix, Google Chat, Mattermost | Without its channel, nobody switches |
| 2 | `import-kuma FILE` | Replaces an evening of retyping |
| 3 | `docker` monitor | The most common Kuma type still missing |
| 4 | `game-server` monitor | Replaces both `gamedig` and `steam` |
| 5 | `tailscale-ping` monitor | Narrower audience |
| 6 | `globalping` monitor | Recent in Kuma, depends on a public service |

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

Each item has tests against a synthetic local peer, run by the CI of its pull
request. Trying each service for real is listed in the pull requests.
