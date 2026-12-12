# Migrating from Uptime Kuma

Use the Kuma monitor editor or a legacy JSON export as a reference and build a
status-page import file. Kuma 2 removed the legacy JSON backup feature. Keep the
Kuma data directory to retain access to old heartbeats, incidents, maintenance
windows and status pages. The status-page import loads monitor and notification
configuration into SQLite.

Start with [monitors.example.json](../examples/monitors.example.json). Put the
converted entries in `monitors` and any webhook or Discord channels in
`notifications`. The optional `organization` slug defaults to `default`. Keep
the import file private and follow the [import steps](../README.md#import-export-and-backup).
After import, restart the server to load the checks and confirm that the new
monitors and notification routes work before switching over.

## Common fields

Each monitor has a `kind` object with a `type` and, for probes with settings,
a `spec`. The other fields below go on the monitor itself.

| Kuma field | Import field | Conversion |
| --- | --- | --- |
| `name`, `description` | `name`, `description` | Give each monitor and group a unique name within the organisation. An import updates a matching name. |
| `active` | `active` | Use a JSON boolean. Omit for an active monitor. |
| `interval`, `retryInterval` | `interval`, `retry_interval` | Use 20 to 86,400 seconds. `interval` defaults to 60 and `retry_interval` defaults to `interval`. |
| `maxretries`, `timeout` | `max_retries`, `timeout` | Use 0 to 10 retries. Use whole seconds for `timeout`, from 1 through 80% of `interval` rounded down. The default is 48 seconds capped to that limit. |
| `resendInterval` | `resend_interval` | Use 0 to 1,000 consecutive DOWN beats between reminders. Zero disables reminders. |
| `upsideDown`, `expiryNotification` | `upside_down`, `expiry_notification` | Use booleans. Expiry notifications concern TLS certificates on HTTPS or TLS port checks. |
| `parent` | `parent` | Replace the Kuma group ID with its converted group name. Omit for a top-level monitor. |
| `notificationIDList` | `notifications` | Replace enabled channel IDs with channel names. At the top level, each channel supplies `name`, `type` (`webhook` or `discord`), `url` and optional `default`. |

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
| Group | `group` | Set each child's `parent` to the group name. Groups may nest up to five levels. |

For `http`, `keyword` and `json-query`, copy `url` and `method`, convert `headers`
to a JSON object with string values, and supply the encoded request `body` as a
string when needed. Map `accepted_statuscodes` to `accepted_status_codes`
(strings such as `"200-299"` or `"301"`), `maxredirects` to `max_redirects`, and
`ignoreTls` to `ignore_tls`. Map `basic_auth_user` and `basic_auth_pass` to
`basic_auth.username` and `basic_auth.password`. A fixed bearer credential can
go in the `Authorization` header. Keep any credentials, query strings and
notification URLs in the private import file.

For push monitors, each sender posts JSON to
`/api/v1/monitors/<monitor-id>/heartbeats` with its monitor's token in the
`Authorization: Bearer` header. Use the new numeric monitor ID from the
`monitor` table in a private SQLite backup. A payload such as `{"status":"up"}`
records a successful beat. `status` also accepts `down`, and `ping_ms` is
optional. Send a beat within the configured monitor interval to keep it UP.

## Probes and options outside the current import

- SNMP, MySQL/MariaDB, PostgreSQL, SQL Server, MongoDB, Redis, SMTP, gRPC keyword,
  MQTT, RabbitMQ, Kafka Producer, RADIUS, SIP and WebSocket Upgrade are outside
  the current engine. Where the application exposes a health endpoint, use an
  HTTP probe. A script running the original check can report via a push monitor.
- Docker Container, GameDig, Steam, Tailscale Ping, Globalping and real-browser
  checks require another checker. Keep them in Kuma if you still need those
  checks during migration.
- Per-monitor proxies, browser flows, dynamic HTTP auth, ICMP packet size and
  per-packet timeout settings, and domain registration expiry have no current
  mapping. TLS certificate expiry has its own `expiry_notification` setting.
- The file importer supports webhook and Discord channels. Recreate other
  notification routes outside the importer or forward events through a webhook.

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
