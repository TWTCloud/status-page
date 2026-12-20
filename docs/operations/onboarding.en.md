# Set up a fresh instance

[Lire le guide en français](onboarding.fr.md)

## Start the image

On the Docker host, start the `main` image with a new named volume.

```bash
docker run -d --pull always --name status-page --restart unless-stopped \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  --sysctl 'net.ipv4.ping_group_range=65532 65532' \
  --publish 127.0.0.1:8787:8788 \
  --mount type=volume,source=status-page-data,target=/var/lib/status-page \
  ghcr.io/twtcloud/status-page:main
```

From a repository checkout, the [Compose example](../../examples/compose.yaml)
uses the same image and address.

```bash
docker compose -f examples/compose.yaml up -d --wait --pull always
docker compose -f examples/compose.yaml logs status-page
```

## Open the assistant

1. For `docker run`, read `docker logs status-page`. In either set of logs,
   find the `setup_code` event and keep the `code` value private. The
   `setup_certificate` event holds the certificate fingerprint in `sha256`.
2. On the Docker host, open [https://127.0.0.1:8787](https://127.0.0.1:8787/setup)
   or [https://localhost:8787](https://localhost:8787/setup).
   The browser shows a warning for the self-signed certificate. In the
   certificate details, compare its SHA-256 fingerprint with the one in
   the container logs. Accept the local exception when they match.
3. Enter the code and choose a language. Choose **Server**, then enter the
   first administrator's email, a password of at least 12 characters and a
   time zone. Name the organisation.
4. Review the details and finish setup. The access address defaults to the
   origin you opened in your browser, with an empty list of trusted proxies.
   Use **Edit** beside **Access address** if you already know the public URL or
   trusted proxy ranges. Then sign in with the account you created.

Use the same browser and address to continue an existing setup. If you have lost
that session, choose **Start over here**. This clears your draft and writes a new
`setup_code` event. Enter the latest code from the container logs. Each code can
be used once and expires after 30 minutes. If an unused code expires, restart
the container with `docker restart status-page` and read the latest code. With
Compose, use `docker compose -f examples/compose.yaml restart status-page`.

## Install a collector on another machine

Set the server's public HTTPS address under **Platform → Settings**. Under
the organisation's **Collectors**, create a private collector and open its
pairing screen. Platform administrators can also create a shared collector
under **Platform → Shared collectors**. Confirm your identity when prompted.
Local password accounts need two-factor authentication for this action.

Copy the Docker command from the pairing screen and run it on the collector
machine. If you have already started a container with an empty volume, open
its local assistant, enter its setup code and choose **Collector for an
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
`/etc/status-page/settings.json`, it uses the usual sign-in. Keep the existing
port mapping when upgrading a file-based instance. For a new file-based
deployment, publish `127.0.0.1:8787:8787` when a proxy on the Docker host
terminates HTTPS, and use the preserved `create-admin` command to create the
first account. Settings set by the file display their source and are read-only
in the browser. See [settings and storage](../../README.md#settings-and-storage).
