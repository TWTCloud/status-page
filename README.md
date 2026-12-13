# status-page

status-page is a self-hosted monitoring service written in Rust. Its built-in
collector records heartbeats and uptime statistics in SQLite. It supports HTTP,
keyword, JSONPath, DNS, TCP, ICMP, push and group monitors, certificate expiry
checks, and webhook and Discord notifications.

## Start with Docker

The image runs `status-page server` and is available for Linux amd64 and arm64.
Use the `main` tag from GHCR or Docker Hub.

```bash
image=ghcr.io/twtcloud/status-page:main
# For Docker Hub, use image=twtcloud/status-page:main.
docker run -d --name status-page --restart unless-stopped \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  --sysctl 'net.ipv4.ping_group_range=65532 65532' \
  --publish 127.0.0.1:8787:8787 \
  --mount type=volume,source=status-page-data,target=/var/lib/status-page \
  "$image"
```

After startup, `curl --fail http://127.0.0.1:8787/healthz` returns
`{"database":"ok"}` when the database is healthy. Docker uses the same endpoint
for its health check.

## Start with Compose

From the repository checkout, start the service defined in
[examples/compose.yaml](examples/compose.yaml).

```bash
docker compose -f examples/compose.yaml up -d --wait
```

Compose defaults to the Docker Hub image. Set
`STATUS_PAGE_IMAGE=ghcr.io/twtcloud/status-page:main` in the Compose environment
to pull from GHCR.

## Settings and storage

The container runs as UID and GID `65532`. Its read-only root filesystem uses
`/var/lib/status-page` for writable data. A fresh named volume inherits the
correct ownership and mode `0700`. Preserve the volume across upgrades. It
contains `status-page.sqlite3` and the `instance.key` that the server generates
on first startup to encrypt configuration secrets.

The published port is bound to the host loopback. To serve through a reverse
proxy, copy [settings.example.json](examples/settings.example.json) to
`settings.json`, set `public_url` to the external URL, and mount the file at
`/etc/status-page/settings.json` in read-only mode. Keep `listen` at
`0.0.0.0:8787` when publishing that port from the container.

The ping group range in the examples lets the container group open datagram
ICMP sockets on Linux while all capabilities remain dropped.

## Administration

On a self-hosted instance, create the first administrator with the binary
using the same settings, data directory and user as the server.

```bash
status-page create-admin --email admin@example.com --password-file ./admin-password --settings ./settings.json
```

The password file must be private and owned by the service user. The password
must have at least 15 characters. Sign in at `/app/sign-in` and open the
default organisation. Enrol a second factor in the account security settings
to enable reauthentication for token creation and organisation deletion.

Existing settings files default to `mode: "self-hosted"`. To enable account
mail and email notifications, set `smtp` with `host`, `from`, and, for an
authenticated relay, `username` and `password_file`. The default is required
STARTTLS on port 587. Use `tls: "implicit"` for implicit TLS on port 465.
Set `telegram_api` to the instance's Bot API base URL to enable Telegram
delivery.

## Remote collectors

Create a private collector in the organisation's **Collectors** screen, or a
shared collector in **Platform → Collectors** as a platform administrator.
Pair it after reauthentication and save the one-time credential to a file
readable only by the agent's user. Select the collector when configuring each
probe. Push and group monitors run on the built-in collector.

The same image runs the agent. Give each agent its own persistent queue volume
and mount the credential file read-only. The file must be readable by UID
`65532`. The agent initiates HTTPS connections to the server, so it needs no
published port. Disable the image's server health check for this role.

```bash
docker run -d --name status-page-agent --restart unless-stopped \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  --no-healthcheck \
  --mount type=volume,source=status-page-agent-data,target=/var/lib/status-page \
  --mount "type=bind,source=$PWD/agent-token,target=/run/secrets/agent-token,readonly" \
  "$image" agent --server-url https://status.example.com \
  --token-file /run/secrets/agent-token --data-dir /var/lib/status-page
```

The binary also runs as `status-page agent --server-url https://status.example.com
--token-file ./agent-token --data-dir ./agent-data`. Use a private queue directory
owned by the agent's user. Keep it across disconnects and restarts so the agent
can replay pending results for the same collector.

For a private CA or local qualification, terminate HTTPS at a reverse proxy
using a certificate whose subject alternative name matches the agent's URL.
Set `STATUS_PAGE_AGENT_CA_FILE` to the PEM CA certificate bundle when starting
the agent. In Docker, mount the bundle read-only and use its container path.
The bundle extends the default trust roots and the agent verifies the
certificate chain and hostname.

## Import, export and backup

Start the server once to create the instance key. Adapt
[monitors.example.json](examples/monitors.example.json) to your targets and
save it as `monitors.json`. On a Linux Docker host with the default UID mapping,
prepare it for the container user.

```bash
chmod 0600 monitors.json
sudo chown 65532:65532 monitors.json
```

For the Docker deployment, run the import against the same named volume and
restart the server to load the monitors.

```bash
docker run --rm --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  --mount type=volume,source=status-page-data,target=/var/lib/status-page \
  --mount "type=bind,source=$PWD/monitors.json,target=/etc/status-page/monitors.json,readonly" \
  "$image" import /etc/status-page/monitors.json
docker restart status-page
```

With Compose, use its service and volume.

```bash
docker compose -f examples/compose.yaml run --rm --no-deps \
  -v "$PWD/monitors.json:/etc/status-page/monitors.json:ro" \
  status-page import /etc/status-page/monitors.json
docker compose -f examples/compose.yaml restart status-page
```

If you added a settings mount to `docker run`, pass it to the import container
too. Imports apply atomically. Monitors and notification channels with matching
names in the same organisation are updated. The command prints record counts.
See the [Uptime Kuma migration guide](docs/migrating-from-uptime-kuma.md) for
field mappings and JSONPath examples.

Export writes monitor and notification configuration as JSON. Secret values
appear as `{"set":true}` markers. Remote monitors export a document-local
`location` reference such as `collector-1`. Before importing, add a top-level
`"locations": {"collector-1": 42}` mapping to the target collector IDs visible
in the target organisation. Every remote reference needs a mapping to a
collector eligible for that probe. Local monitor entries omit `location`.

Backup takes an online SQLite snapshot at a
new path. Keep a copy off the volume and store the original instance key
separately so encrypted settings can be recovered.

```bash
(umask 077 && docker exec status-page /usr/local/bin/status-page \
  export --organization default > monitors-export.json)
docker exec status-page /usr/local/bin/status-page \
  backup /var/lib/status-page/status-page-backup.sqlite3
docker cp status-page:/var/lib/status-page/status-page-backup.sqlite3 ./status-page-backup.sqlite3
```

With Compose, use `docker compose -f examples/compose.yaml exec -T status-page`
in place of `docker exec status-page`, and `docker compose -f examples/compose.yaml cp`
in place of `docker cp`.

## Build and test

Use stable Rust and a C compiler for the bundled libraries.

```bash
cargo build --release --locked
./target/release/status-page check-settings --settings examples/settings.example.json
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
(cd web && node --test)
```

The container build uses static musl and a distroless runtime. The image workflow
tests the running container on native amd64 and arm64 runners. See the
[all-in-one design](docs/design/all-in-one.md) for the architecture and roadmap.

## License

Copyright TWT Cloud. Licensed under either the
[Apache License, Version 2.0](LICENSE-APACHE) or the [MIT license](LICENSE-MIT)
at your option. The bundled Hanken Grotesk font uses the
[SIL Open Font License](web/fonts/OFL-hankengrotesk.txt).
