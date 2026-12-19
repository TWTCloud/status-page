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
2. On the Docker host, open [https://127.0.0.1:8787](https://127.0.0.1:8787).
   The browser shows a warning for the self-signed certificate. In the
   certificate details, compare its SHA-256 fingerprint with the one in
   the container logs. Accept the local exception when they match.
3. Enter the code, choose a language, and check the suggested public address.
   For local access, keep the suggested address and leave trusted proxies
   empty. Enter the first administrator's email, a password of at least
   15 characters, a time zone and the organisation name.
4. Configure SMTP, Telegram, an OpenID Connect provider, a first monitor or a
   public page as needed. SMTP has a test message action. Review your choices,
   finish setup and sign in with the account you created.

The code expires after 30 minutes and can be used once. If it expires or you
lose access to the browser session before finishing, run
`docker restart status-page` and read the newest code in the logs. With Compose, use
`docker compose -f examples/compose.yaml restart status-page`.

## Change the configuration later

Open **Platform settings** from the organisation chooser for the public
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
