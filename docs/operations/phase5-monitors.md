# Phase 5 monitor operations

Both roles run from the same binary. A server uses its own build flags for
its built-in collector and the advertised capabilities for a paired agent.
Pair and start the collector before assigning a Phase 5 monitor to it. An
assignment already in storage is unavailable when its collector loses
the required capability. It produces no target outage while unavailable.
The shared collector is restricted to its original monitor types and
direct transports. The agent learns its private organisation from the
authenticated configuration response. An older server that omits this
information leaves the agent under the shared collector policy. Upgrade
the server and collector before assigning Phase 5 monitors to a collector.

## Cargo and image builds

| Probe | Enabled by |
| --- | --- |
| SMTP, RADIUS, SIP OPTIONS, WebSocket upgrade, Docker, game servers, Tailscale, Globalping, HTTP/SOCKS proxies | Every build |
| SNMP | `probe-snmp` |
| MySQL/MariaDB | `probe-mysql` |
| PostgreSQL | `probe-postgres` |
| SQL Server | `probe-sqlserver` |
| MongoDB | `probe-mongodb` on Unix |
| Redis | `probe-redis` |
| gRPC keyword | `probe-grpc-keyword` |
| MQTT | `probe-mqtt` |
| RabbitMQ | `probe-rabbitmq` |
| Kafka producer | `probe-kafka-producer` |

For a sparse image, pass a comma-separated feature list to the Dockerfile
argument `PROBE_FEATURES`, or leave it empty. For a build from source use
`cargo build --release --locked --no-default-features --features probe-redis,probe-mqtt`.
The standard published image enables all ten optional features. The image
workflow verifies the compressed size and peak server RSS on amd64 and
arm64, with 20 active monitors against synthetic peers. The featureless
image exercises mixed server and agent builds.

## Time zone data

The server and collector agent use the IANA data embedded by `jiff-tzdb`
through the bundled database, independently of the host's zoneinfo tree and
`TZDIR`. To refresh the data, update `jiff-tzdb` in the lockfile with
`cargo update -p jiff-tzdb` and rebuild both modes from the new lockfile.
Review changes to the form catalogue and the UTC start times of scheduled
maintenance before rolling out the rebuilt binary.
Administration accepts civil dates from 0001-01-01 through 9999-12-31 in UTC.

## Docker containers

A `docker` monitor reads the state of one container. It is UP while the
container runs and is neither paused, restarting nor `unhealthy`. A health
check that is still starting counts as UP.

The preferred setup is a proxy that only allows reading containers, on a
network shared with TWT Status. Give its address in the monitor, for example
`http://docker-proxy:2375`. The probe only sends `GET /containers/NAME/json`.

TWT Status can also read a local socket. Access to the Docker socket amounts to
root access on the host, so a monitor cannot name one: the operator declares it
on the server, or on the collector that runs the check. Mount it, give the
container the group that owns it, and set the variable.

```yaml
services:
  twt-status:
    environment:
      TWT_STATUS_DOCKER_SOCKET: /var/run/docker.sock
    volumes:
      - /var/run/docker.sock:/var/run/docker.sock:ro
    group_add:
      - "999" # stat -c %g /var/run/docker.sock
```

Mounting it read-only does not limit what the API accepts. Once declared, every
account that can edit monitors on this server can learn whether a container with
a given name runs. Without the variable and without an address, the check
reports `invalid probe configuration`. The variable is separate from the
one-click updates setting.

## Game servers

A `game-server` monitor asks a server for its public status, without joining a
game or needing an account. `minecraft` covers Java Edition over TCP. `source`
covers the A2S query over UDP that Source, GoldSource and most games sold on
Steam answer. Use the query port, which can differ from the game port. A server
with its query disabled does not answer and reports `timeout`.

## Tailscale

A `tailscale-ping` monitor asks the `tailscaled` of the server, or of the
collector that runs the check, to reach another machine of the same tailnet. It
is the equivalent of `tailscale ping`: UP means that the machine answers through
Tailscale, not that its services work. The `tailscale` command is not needed.

The operator declares the socket on that server or collector, and mounts it in
the container:

```yaml
services:
  twt-status:
    environment:
      TWT_STATUS_TAILSCALE_SOCKET: /var/run/tailscale/tailscaled.sock
    volumes:
      - /var/run/tailscale:/var/run/tailscale:ro
```

Mount the directory, because `tailscaled` creates a new socket when it restarts.
Only addresses in `100.64.0.0/10` and `fd7a:115c:a1e0::/48` are accepted. A name
must resolve to one of them from TWT Status: give the address, or the full
MagicDNS name if the container uses the DNS of the host. Without the variable,
the check reports `invalid probe configuration`.

## Globalping

A `globalping` monitor asks one probe of the public
[Globalping](https://globalping.io) network to check a public address from
another place. `ping` is UP when a packet comes back, `http` when a GET answers
with a status from 200 to 399 without following redirects, and `dns` when the A
query returns an answer. The location is a country, a city, a continent or a
network, in English.

The target leaves the server: Globalping receives it and keeps the result. A URL
with a query is refused, because a query can hold a key.

Without a token, Globalping grants 250 measurements per hour to the IP address of
the server, about four monitors checked every minute. A token raises this quota
and is needed for a URL with a path. It is encrypted like the other monitor
secrets.

An exhausted quota, an unavailable service, a location without a probe or a
measurement that takes longer than the timeout records no beat: none says
anything about the target. Keep a timeout of at least 20 seconds. If a new
monitor stays without a result, check its location and the quota first.

## Domain names

Only the server checks a domain, once a day and never from a collector. It
needs these outbound connections:

| Destination | Used for |
| --- | --- |
| `data.iana.org`, HTTPS | The list of registries |
| The registry of the domain, HTTPS | The expiry date and the status |
| `1.1.1.1`, then `9.9.9.9`, UDP and TCP port 53 | DNS settings, only on the monitors that follow them |

Without them the console shows the registry as unread and the DNS reading as
unconfirmed, and no alert leaves. When the instance restricts the addresses it
may contact, the same rules apply here: a resolver in a denied network is not
asked.

## Certificate expiry

| Phase 5 monitor | Records a verified target leaf |
| --- | --- |
| SNMP | No |
| MySQL/MariaDB | No |
| PostgreSQL | Verified TLS |
| SQL Server | No |
| MongoDB | Verified TLS through the attempt-owned relay |
| Redis | Verified TLS |
| SMTP | STARTTLS or implicit TLS |
| gRPC keyword | Verified TLS |
| MQTT | Verified TLS |
| RabbitMQ | Verified TLS |
| Kafka producer | No |
| RADIUS | No |
| SIP OPTIONS | TLS transport |
| WebSocket upgrade | Verified WSS |
| HTTP, keyword and JSON query over a proxy | Verified HTTPS origin over the selected proxy |

MySQL/MariaDB, SQL Server and Kafka support TLS verification. Their
drivers do not provide the target leaf to the expiry notification path.
Plaintext checks leave certificate data empty. A proxy certificate
protects the proxy hop. Expiry for an HTTPS monitor concerns the
verified origin.

## Non-root image with a read-only root filesystem

Mount a writable volume at `/var/lib/twt-status` for each server and
agent. The image uses UID/GID 65532 and sets
`TMPDIR=/var/lib/twt-status`. MongoDB creates a private directory and
Unix socket under that path for each attempt. If that path is unwritable
or cannot host the socket, the check reports the fixed
`connection failed` result. For source builds keep the temporary path
short enough for a Unix-domain socket.

Kafka runs a short-lived subprocess of the same executable. The image
requires permission to execute its entrypoint again. Kafka reports UP
after the broker acknowledges the record with an offset. Use a dedicated
topic with short retention and a narrowly scoped producer account.
The SQL Server Developer image is a CI fixture and is separate from the
twt-status image.
