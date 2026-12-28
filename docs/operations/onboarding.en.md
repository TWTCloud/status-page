# Set up a fresh instance

[Lire le guide en français](onboarding.fr.md)

## Start the image

On the Docker host, start the `stable` image with a new named volume.

```bash
docker run -d --pull always --name twt-status --restart unless-stopped \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  --sysctl 'net.ipv4.ping_group_range=65532 65532' \
  --publish 8787:8788 \
  --mount type=volume,source=twt-status-data,target=/var/lib/twt-status \
  ghcr.io/twtcloud/twt-status:stable
```

This command publishes HTTPS on all interfaces. For access from the Docker
host only, use `--publish 127.0.0.1:8787:8788`. The
[Compose example](../../examples/compose.yaml) uses that loopback mapping.

```bash
docker compose -f examples/compose.yaml up -d --wait --pull always
docker compose -f examples/compose.yaml logs twt-status
```

## Open the assistant

On a fresh instance, opening the HTTPS homepage or another page takes you
to the assistant, in the console at `/console/`. After server setup, the
homepage takes you to the console. With `TWT_STATUS_CONSOLE=0`, the assistant is
at `/setup` and the homepage takes you to `/app`. `/setup` also works without
JavaScript, whatever the setting.

1. For `docker run`, read `docker logs twt-status`. In either set of logs,
   find the line starting with `Startup code:` and keep the code private.
   The code also appears in the `setup_code` event. The `setup_certificate`
   event holds the certificate fingerprint in `sha256`.
2. Open `https://192.0.2.10:8787/`, substituting the Docker host's IP
   address or DNS name and the published HTTPS port. On the Docker host
   you can also open [https://127.0.0.1:8787/](https://127.0.0.1:8787/).
   For direct HTTPS, verify the self-signed certificate as described below.
   Behind a proxy or tunnel, open its public HTTPS address.
3. Enter the code and choose a language. Choose **Server**, then enter the
   first administrator's email, a password of at least 12 characters and a
   time zone. Name the organisation.
4. Review the details and finish setup. The assistant uses the origin you
   opened at the start of setup as the default administration address. When a
   proxy is detected, **Trusted proxies** shows its address in CIDR form.
   Keep it to trust that proxy, edit the range, or clear the field to leave
   it unset. Then sign in with the account you created.

### Resume in another browser

Open the server over HTTPS and enter the same startup code from the logs. The
assistant opens at the current step with your draft. The previous browser
shows the same resume screen and can enter the code again to take over.
This works for both Server and Collector setup.

The assistant leaves password fields blank. If you already submitted a valid
administrator password, you can continue without entering it again. In the
browser currently in control, choose **Start over** to clear the draft and
return to the role selection.

Enter the code within 30 minutes of issue. You then have one hour from the
first successful entry to finish setup, including after switching browsers
or clearing the draft. Attempts share an instance-wide limit. The code becomes
invalid when setup finishes.
If the assistant says the code has expired, restart the container with
`docker restart twt-status` and read the latest line starting with `Startup code:`.
With Compose, use `docker compose -f examples/compose.yaml restart twt-status`.

### Verify the certificate from another machine

Get the `sha256` value from the Docker host's `setup_certificate` log over a
trusted connection such as SSH. On the machine where you will open the
assistant, read the fingerprint from the certificate the server presents.
[OpenSSL certificate fingerprints](https://docs.openssl.org/3.5/man1/openssl-x509/#fingerprint)

```bash
host=192.0.2.10
port=8787
openssl s_client -connect "$host:$port" </dev/null 2>/dev/null \
  | openssl x509 -noout -sha256 -fingerprint
```

Substitute your actual host and published port. In the browser warning, open
the certificate details and check that its SHA-256 fingerprint matches the
log and the command output before accepting the exception or entering the
code. The certificate is self-signed and the browser may also report that the
certificate name differs from the address you opened.

### Start behind a reverse proxy or Cloudflare Tunnel

For a proxy or `cloudflared` running on the Docker host, replace the Docker
command's port mapping with `--publish 127.0.0.1:8786:8787`. The browser uses
HTTPS to the proxy, and the proxy connects to the private HTTP port. Preserve
the public `Host`, including its port if present, and overwrite
`X-Forwarded-Proto` with the original scheme. The assistant accepts `https`
on this HTTP listener. A plain HTTP request receives a message showing the
host with `https://` and pointing you to the published HTTPS port. The command
in the README publishes port `8787`. Behind a proxy or tunnel, use its public
HTTPS address.

In an existing Nginx HTTPS virtual host for `status.example.test`, use this
location block. [Nginx proxy directives](https://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_set_header)

```nginx
location / {
    proxy_pass http://127.0.0.1:8786;
    proxy_set_header Host $http_host;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
}
```

For Cloudflare Tunnel, add a **Published application** route with hostname
`status.example.test` and **Service URL** `http://127.0.0.1:8786`. Leave the
HTTP Host Header override unset to keep the public hostname. Cloudflare sets
`X-Forwarded-Proto` from the browser's connection. With either example, open
`https://status.example.test/`.
[Published application routes](https://developers.cloudflare.com/tunnel/get-started/#publish-an-application) · [Origin parameters](https://developers.cloudflare.com/tunnel/reference/origin-parameters/#httphostheader) · [Cloudflare HTTP headers](https://developers.cloudflare.com/fundamentals/reference/http-headers/#x-forwarded-proto)

To set trusted proxies at launch, add
`--env TWT_STATUS_TRUSTED_PROXIES=192.0.2.20/32,192.0.2.21/32` to `docker run`,
using the source addresses of the proxies that connect to the container. A
proxy on the Docker host usually connects from the Docker network gateway.
The variable applies during setup and takes precedence over the stored and file
settings. **Platform → Settings** shows the variable as the source, with the
value read-only while the variable is set.

## Install a collector on another machine

Set the server's public HTTPS address under **Platform → Settings**. Under
the organisation's **Collectors**, create a private collector and open its
pairing screen. Platform administrators can also create a shared collector
under **Platform → Shared collectors**. Confirm your identity when prompted: with
your password, unless a platform administrator chose otherwise under
**Platform → Settings**.

Copy the Docker command from the pairing screen and run it on the collector
machine. If you have already started a container with an empty volume, open
its assistant over HTTPS, enter its startup code and choose **Collector for an
existing server**. Enter the server's public HTTPS address and the pairing
code shown by the server.

The pairing code expires after one hour and can be used once. Generating a
new code invalidates any unused code. On first contact, the server shows
the collector as **Online**. Keep the collector's volume for its role,
connection key and queued results. Its local page shows the server, last
contact, assigned monitor count and any connection error.

Choose the collector when creating or editing a monitor to run it from that
machine. See [Remote collectors](../../README.md#remote-collectors) for
existing file-based credentials and private certificate authorities.

## Change the configuration later

Open the organisation dashboard after signing in. **Getting started** links to
the screens for creating a monitor, publishing a status page, setting up email,
adding Telegram, connecting an OpenID Connect provider and installing a collector
on another machine. The remote collector item completes after a collector
paired from **Collectors** first contacts the instance. The checklist
disappears when all six items are complete or when you choose
**Hide getting started**.

Open **Platform → Settings** from the administration menu for the public
address, trusted proxies, SMTP, the Telegram API and OIDC. Manage the account
and its language from the account settings. The organisation's screens manage
its details, notification channels, monitors and pages.

Keep the named volume when updating the image. Backups cover the settings in
SQLite. Preserve `instance.key` to restore the encrypted credentials. See
[backup and recovery](phase3-backups.md).

If the instance already has an administrator or a mounted
`/etc/twt-status/settings.json`, it uses the usual sign-in. Keep the existing
port mapping when upgrading a file-based instance. For a new file-based
deployment, publish `127.0.0.1:8787:8787` when a proxy on the Docker host
terminates HTTPS, and use the preserved `create-admin` command to create the
first account. Settings set by the file display their source and are read-only
in the browser. See [settings and storage](../../README.md#settings-and-storage).

## Docker updates

Open **Platform → Updates** as a platform administrator to see the running
build, the latest version for its channel and the release notes. The `:stable`
tag follows Stable, for normal use, with a release version such as `1.4.0`. The
`:main` and `:test` tags follow Test, which publishes a build such as
`1.5.0-test.42` after each merge. Stable keeps the layers of the Test image it
comes from. To switch channels, recreate the container with the other image tag
and keep its volume and settings. Stable cannot open a database upgraded by a
newer Test build. With Compose, set
`TWT_STATUS_IMAGE=ghcr.io/twtcloud/twt-status:main` to follow Test.

The server checks the public channel feed at startup and once a day, with no
account, token or instance ID. Use **Check now** for an on-demand check.
Disable checks on the page or set `TWT_STATUS_UPDATE_CHECK=0` when launching
the server to disable scheduled and on-demand checks. If the check fails, the
server continues running and the page reports the failure.

For standalone Docker Engine, you can also run the command shown on the
Docker host. It launches the official image by digest as a temporary updater
with access to the Docker socket. Set `TWT_STATUS_CONTAINER_NAME` on the
server if you changed its container name. For a collector, run its command
on that collector's host. Use the collector's actual container name and data
path if you changed them.

### Enable updates in the browser

Use the following command on the Linux host running standalone Docker Engine.
To recreate the instance from [Start the image](#start-the-image), back up
its data, then stop and remove the old container while keeping the named
volume. For a customised installation, keep your current name, port mapping,
image tag, data mount and other settings.

**This container will control Docker and therefore the entire host.** Enable
this only on a trusted installation.
[Docker Engine security](https://docs.docker.com/engine/security/#docker-daemon-attack-surface)

```bash
socket_gid=$(stat -Lc '%g' /var/run/docker.sock) && \
  docker run -d --pull always --name twt-status --restart unless-stopped \
    --read-only --cap-drop ALL --security-opt no-new-privileges:true \
    --sysctl 'net.ipv4.ping_group_range=65532 65532' \
    --publish 8787:8788 \
    --mount type=volume,source=twt-status-data,target=/var/lib/twt-status \
    --mount type=bind,source=/var/run/docker.sock,target=/var/run/docker.sock \
    --group-add "$socket_gid" \
    --env TWT_STATUS_DOCKER_UPDATES=1 \
    ghcr.io/twtcloud/twt-status:stable
```

For Compose, add `TWT_STATUS_DOCKER_UPDATES: "1"` under the service's
`environment`, `group_add: ["${DOCKER_SOCKET_GID}"]` and
`/var/run/docker.sock:/var/run/docker.sock` under `volumes`. Set
`DOCKER_SOCKET_GID` to the group ID on the host. Recreate the service with its
existing data volume. From the page, confirm **Update** and wait for the
result. The server stops during the SQLite backup and container replacement.
If the replacement fails `/healthz`, the updater restores the old container
and database. The result appears when the page reconnects, with the step that
failed.
If Docker Engine or the helper stops during replacement, recovery may require
access to the host. The helper keeps its SQLite snapshot under `.docker-update`
in the data directory.

### Update collectors from the server

A collector replaces itself only when its container has access to Docker, which
is off by default. **Whoever takes control of such a collector controls its
whole machine.** For a new collector, open **Allow updates from the server** on
its pairing page and run that command.

For an existing collector, first update it with its command, then recreate its
container with the same volume, options and arguments, adding before the image
name:

```text
--mount type=bind,source=/var/run/docker.sock,target=/var/run/docker.sock
--group-add "$(stat -Lc '%g' /var/run/docker.sock)"
--env TWT_STATUS_DOCKER_UPDATES=1
```

**Platform → Updates** then shows **Update** for that collector, and **Update
all** from two of them. These buttons ask for the confirmation of sensitive
actions. No port needs to be opened: the collector receives the order at its
next contact, and the order carries a version number only. The collector
downloads the official image of that version itself and restores its previous
container if the new one stops; the page then shows the reason. On Kubernetes,
Swarm or Podman, the command to copy remains.

A Stable release is one of the Test builds of its number. A collector left on a
later Test than the one the server's Stable release was made from is neither
offered the update nor taken back to it: the page shows it as newer.

### If the Update button is unavailable

- **Browser updates are disabled.** Recreate the container with
  `TWT_STATUS_DOCKER_UPDATES=1` and the Docker access shown above.
- **The socket is missing.** Recreate the container with the host's Docker
  socket mounted at `/var/run/docker.sock`.
- **The socket is read-only.** Remove `readonly` from the bind mount or use
  `:rw` with `-v` or Compose, then recreate the container.
- **The socket is unreachable.** Check that `docker info` succeeds on the
  Docker host. Check the socket path and use its numeric group ID with
  `--group-add` or Compose's `group_add` when recreating the container.
- **TWT Status cannot identify its container.** Use the socket of the Docker
  Engine that runs the container. Check that `docker inspect twt-status`
  on that host finds it, using its actual name. If the problem persists,
  use the manual update command from the Docker host.
- **The data directory lacks a writable mount.** Back up the SQLite database
  and `instance.key`, then move the data directory to a writable Docker volume
  or bind mount. Recreate the container with that directory mounted at its
  configured data path (`/var/lib/twt-status` by default).
- **The Docker configuration cannot be recreated from the browser.** Update
  using your deployment configuration and keep the data mount. Options such
  as `--rm`, `--volumes-from` and `--network container:…` prevent browser updates.
- **Swarm manages the container.** Run the displayed `docker service update`
  command from a manager. Set `TWT_STATUS_SWARM_SERVICE` if the page cannot
  find the service name.
- **Kubernetes manages the container.** Use `kubectl` or your deployment tool.
  For the command on the page, set `TWT_STATUS_KUBE_WORKLOAD` to a resource
  such as `deployment/twt-status` and use the container name from the workload.
- **Podman manages the container.** Update it with Podman. Use the actual
  container name in the command on the page, or change the image in the
  deployment configuration that manages it.

Back up the data before updating with an orchestrator or Podman, and record
the new image in the deployment configuration.
