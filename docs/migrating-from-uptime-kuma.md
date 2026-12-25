# Migrating from Uptime Kuma

Status Page reads the monitors and notification channels of an Uptime Kuma
SQLite database (versions 1 and 2) with one command. Kuma 2 installations that
use MariaDB have to be [converted by hand](#convert-by-hand).

Users, tags, check history, incidents, maintenance windows and status pages are
not imported. Keep the Kuma data directory to retain access to them.

## Import a Kuma database

1. Stop Uptime Kuma, so that `kuma.db` holds its latest changes, and copy the
   file from its data directory.
2. Make the copy private: it contains passwords and tokens. The owner must be
   the user that runs Status Page, 65532 in the Docker image.
3. Stop Status Page, run `import-kuma`, then start it again.

```bash
chmod 0600 kuma.db
sudo chown 65532:65532 kuma.db
docker compose -f examples/compose.yaml stop status-page
docker compose -f examples/compose.yaml run --rm --no-deps \
  -v "$PWD/kuma.db:/etc/status-page/kuma.db:ro" \
  status-page import-kuma /etc/status-page/kuma.db
docker compose -f examples/compose.yaml start status-page
```

Add `--organization SLUG` to import into another organisation than `default`.
The command prints the counts and two lists. It never prints an address, a
password or a token.

- `skipped`: what was left out, with the reason. One entry that cannot be
  converted does not stop the others.
- `review`: what was imported but behaves differently. Read it before you
  switch over.

What to expect:

- Monitors or channels that share a name get a number, such as `Site (2)`. A
  second run updates the rows with the same names, and overwrites changes made
  to them in the meantime.
- Push monitors keep their token with an `sp_` prefix. Their senders need the
  new address and header, [described below](#push-senders).
- Database monitors with a password are imported paused unless the connection
  already uses TLS, because Status Page sends a password over verified TLS only.
- Docker monitors that used the local socket, and Tailscale monitors, stay down
  until the operator declares the [Docker](operations/phase5-monitors.md#docker-containers)
  or [Tailscale](operations/phase5-monitors.md#tailscale) socket.
- JSONata expressions that only follow members, such as `data.items[0].state`,
  become JSONPath. Others are skipped, see
  [the conversion examples](#convert-jsonata-expressions-to-jsonpath).
- MQTT, RabbitMQ, Kafka, gRPC, MongoDB, SQL Server and SIP monitors are skipped:
  their settings have no direct equivalent. Create them again in the console.

Then delete the copy of `kuma.db`.

## Convert by hand

Without a SQLite database, or to choose what to import, use the Kuma monitor
editor or a legacy JSON export as a reference and build a status-page import
file. Start with [monitors.example.json](../examples/monitors.example.json). Put
the converted entries in `monitors` and the channels in `notifications`. The
optional `organization` slug defaults to `default`. Keep the import file private
and follow the [import steps](../README.md#import-export-and-backup). After
import, restart the server to load the checks and confirm that the new monitors
and notification routes work before switching over.

## Common fields

Each monitor has a `kind` object with a `type` and, for probes with settings,
a `spec`. The other fields below go on the monitor itself.

| Kuma field | Import field | Conversion |
| --- | --- | --- |
| `name`, `description` | `name`, `description` | Give each monitor and group a unique name within the organisation. An import updates a matching name. |
| `active` | `active` | Use a JSON boolean. Omit for an active monitor. |
| `interval`, `retryInterval` | `interval`, `retry_interval` | Use 20 to 86,400 seconds. `interval` defaults to 60 and `retry_interval` defaults to `interval`. |
| `maxretries`, `timeout` | `max_retries`, `timeout` | Use 0 to 10 retries. Use whole seconds for `timeout`, from 1 through 80% of `interval` rounded down. The default is 48 seconds capped to that limit. |
| `resendInterval` | `resend_interval` | Use 0 to 1,000 consecutive DOWN checks between reminders. Zero disables reminders. |
| `upsideDown`, `expiryNotification` | `upside_down`, `expiry_notification` | Use booleans. Use expiry notifications for probes that [record certificate dates](operations/phase5-monitors.md#certificate-expiry). |
| `parent` | `parent` | Replace the Kuma group ID with its converted group name. Omit for a top-level monitor. |
| `notificationIDList` | `notifications` | Replace enabled channel IDs with channel names. At the top level, each channel supplies `name`, `type`, optional `default` and `secrets`, an object with the fields of that type. For a channel made of one address, `url` is a short form of `secrets.url`. |

Kuma monitor IDs, tags, maintenance windows and historical results have no
import field. Retry rules use the final probe verdict, including keyword and
JSONPath outcomes. Test these transitions if Kuma used status-code-only retries.

## Supported probes

| Kuma probe | `kind.type` | Type-specific mapping |
| --- | --- | --- |
| HTTP(s) | `http` | Put the HTTP settings below in `kind.spec`. |
| HTTP(s) - Keyword | `keyword` | Put the HTTP settings in `kind.spec.http`. Map `keyword` and `invertKeyword` to `kind.spec.check.keyword` and `kind.spec.check.inverted`. |
| HTTP(s) - Json Query | `json-query` | Put the HTTP settings in `kind.spec.http`. Convert the condition to `kind.spec.check` as shown below. |
| DNS | `dns` | Map `hostname` to `spec.host`, `dns_resolve_type` to `spec.record_type`, `dns_resolve_server` to `spec.servers`, and `port` to `spec.port`. `servers` is a comma-separated string of IP addresses. The port defaults to 53. Supported record types are A, AAAA, CAA, CNAME, MX, NS, PTR, SOA, SRV and TXT. Optional `spec.conditions` use `operator` (`==` or `contains`) and `value`. |
| TCP Port | `port` | Map `hostname` and `port` to `spec.host` and `spec.port`. Enable `spec.tls` to check the TLS handshake and collect certificate details. |
| Ping | `ping` | Map `hostname` to `spec.host` and `ping_count` to `spec.packet_count`. The overall monitor timeout covers all requests. Use explicit IPv4 or IPv6 targets if the two families must be checked independently. The platform must allow unprivileged datagram ICMP. |
| Push | `push` | Use a top-level `token` with a fresh, random value prefixed with `sp_`. Update the sender as described below. |
| Docker Container | `docker` | Map `docker_container` to `spec.container`. For a TCP Docker host, set `spec.url` to its `http://` or `https://` address. Otherwise [declare the socket](operations/phase5-monitors.md#docker-containers). |
| GameDig, Steam | `game-server` | Set `spec.protocol` to `minecraft` (Java Edition) or `source` (A2S, most games sold on Steam), and `spec.host` and `spec.port` to the query address. The query port can differ from the game port. |
| Tailscale Ping | `tailscale-ping` | Map `hostname` to `spec.host`, as a Tailscale address or a full MagicDNS name. The operator [declares the socket](operations/phase5-monitors.md#tailscale). |
| Globalping | `globalping` | Map the subtype to `spec.measurement`, the URL or hostname to `spec.target`, and `location` to `spec.location`. Keyword, JSON, header and record checks have no equivalent. The token is set on each monitor. |
| Group | `group` | Set each child's `parent` to the group name. Groups may nest up to five levels. |

For `http`, `keyword` and `json-query`, copy `url` and `method`, convert `headers`
to a JSON object with string values, and supply the encoded request `body` as a
string when needed. Map `accepted_statuscodes` to `accepted_status_codes`
(strings such as `"200-299"` or `"301"`), `maxredirects` to `max_redirects`, and
`ignoreTls` to `ignore_tls`. Map `basic_auth_user` and `basic_auth_pass` to
`basic_auth.username` and `basic_auth.password`. A fixed bearer credential can
go in the `Authorization` header. Keep any credentials, query strings and
notification URLs in the private import file.

### Push senders

For push monitors, each sender posts JSON to
`/api/v1/monitors/<monitor-id>/heartbeats` with its monitor's token in the
`Authorization: Bearer` header. Use the new numeric monitor ID from the
`monitor` table in a private SQLite backup. A payload such as `{"status":"up"}`
records a successful check. `status` also accepts `down`, and `ping_ms` is
optional. Send a signal within the configured monitor interval to keep it UP.

## Phase 5 import fields

Use the following fields in `kind.spec`. Pick a location whose build
advertises the probe and transport. Copy credentials into the private input
file. An export uses presence markers that preserve existing credentials
when reimported into the same monitor.

| Kuma probe | `kind.type` | Fields to convert |
| --- | --- | --- |
| SNMP | `snmp` | `host`, optional `port`, `version` (`v1`, `v2c`, `v3`), numeric `oid`, and `condition` with `operator` and `value`. Use `community` for v1/v2c. For v3 use `security` and `security_name`, with `auth_protocol` (`sha256` or `sha1`), `auth_passphrase`, `privacy_protocol` (`aes128-cfb`) and `privacy_passphrase` as applicable. |
| MySQL/MariaDB, PostgreSQL, SQL Server | `mysql`, `postgres`, `sqlserver` | `host`, optional `port`, `database`, `tls`, `username`, `password`. Replace SQL with `read.relation`, `read.column` and optional `read.where_equal` containing a column and scalar value. Without `read` the probe checks connectivity and a trivial read. |
| MongoDB | `mongodb` | Convert the connection string to one `host` and `port`, `database`, `auth_database`, verified `tls`, `username` and `password`. Optional `read.collection` and `read.where_equal` with `field` and scalar `value`. |
| Redis | `redis` | `host`, optional `port`, `tls`, numeric `database`, optional ACL `username` and `password`, and optional `key` to check for existence. |
| SMTP | `smtp` | `host`, `port` and `tls` (`plain`, `starttls`, or `implicit_tls`). The check sends EHLO and can negotiate TLS. |
| gRPC(s) - Keyword | `grpc-keyword` | `address` with `host` and `port`, `service`, `method`, `tls`, `schema`, JSON-encoded `request`, optional `authorization`, `keyword`, and `inverted`. Schema takes base64 `data` with `format: "descriptor_set"` or a map of `files` with `format: "proto_files"`. |
| MQTT | `mqtt` | `host`, `port`, `tls`, optional `username` and `password`, and optional `subscription` with exact `topic` and `payload`. |
| RabbitMQ | `rabbitmq` | `host`, `port`, `virtual_host`, verified `tls`, `username`, and `password`. |
| Kafka Producer | `kafka-producer` | `bootstrap` array of `host` and `port` objects, `topic`, `partition`, `tls`, and optional SCRAM `username` and `password`. Use a dedicated, pre-created topic. |
| RADIUS | `radius` | `host`, optional `port`, `username`, `password`, and `shared_secret`. Use a trusted network and a peer that supports Message-Authenticator. |
| SIP Options | `sip-options` | `uri`, `host`, `port`, `transport` (`udp`, `tcp`, `tls`) and optional `statuses` containing accepted final reply codes. |
| WebSocket Upgrade | `websocket-upgrade` | `url`, optional `authorization`, `query` and expected `subprotocol`. |

For probes with a TLS mode object, use `{"mode":"verified"}` or
`{"mode":"plain"}` where allowed. A verified mode may include `ca_pem`.
Use verified TLS for credentials on database and broker connections.

For each HTTP-family monitor that references a Kuma proxy, put its
`scheme`, `host`, `port` and optional `auth` object with `username` and
`password` alongside the HTTP settings. Supported schemes are `http`,
`https`, `socks4`, `socks4a`, `socks5` and `socks5h`. The legacy
`socks` alias selects `socks5h`. SOCKS4a and SOCKS5h resolve the origin
through the proxy.

## Probes and options outside the current import

- GameDig games that use another protocol and real-browser
  checks require another checker. Keep them in Kuma if you still need those
  checks during migration.
- Browser flows, dynamic HTTP auth, ICMP packet size and
  per-packet timeout settings, and domain registration expiry have no current
  mapping. TLS certificate expiry has its own `expiry_notification` setting.

## Convert JSONata expressions to JSONPath

Kuma evaluates the expression in its `jsonPath` field with JSONata. In
status-page, `kind.spec.check.path` selects nodes using JSONPath. `operator`
compares each selected node with the typed JSON `expected` value. The probe
passes when any selected node matches. An empty selection fails.

| Kuma JSONata (`jsonPath`) | JSONPath (`check.path`) | `operator` | `expected` |
| --- | --- | --- | --- |
| `status` | `$.status` | `==` | `"operational"` |
| `metrics.latencyMs` | `$.metrics.latencyMs` | `<` | `250` |
| `services[name = "api"].healthy` | `$.services[?@.name == 'api'].healthy` | `==` | `true` |

Copy `jsonPathOperator` to `operator` and convert `expectedValue` to the actual
JSON type in the response. Supported operators are `==`, `!=`, `<`, `<=`, `>`,
`>=` and `contains`. For example, `contains` on a selected string checks for a
substring and on a selected array checks for an element. JSONata transformations
such as `$count()` and `$sum()` need a value computed by the application or a
separate check before the comparison.

This import checks that the `api` entry in a JSON response is healthy.

```json
{
  "monitors": [
    {
      "name": "API health",
      "kind": {
        "type": "json-query",
        "spec": {
          "http": {"url": "https://example.com/health.json"},
          "check": {"path": "$.services[?@.name == 'api'].healthy", "operator": "==", "expected": true}
        }
      }
    }
  ]
}
```
