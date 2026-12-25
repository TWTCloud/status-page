# Install on Debian 13

[Lire le guide en français](debian.fr.md)

Two Debian packages, for `amd64` and `arm64`, carry the same program as the
Docker image:

| Package | Role | Service | Data |
| --- | --- | --- | --- |
| `status-page` | server | `status-page.service` | `/var/lib/status-page` |
| `status-page-collector` | collector of a remote server | `status-page-collector.service` | `/var/lib/status-page-collector` |

A machine holds one or the other: installing one removes the other and leaves
its data alone. Both services run as the `status-page` account, created at
installation.

## Server

```bash
sudo apt install ./status-page_1.4.0~test.42_amd64.deb
```

The service starts right away and listens on every interface: HTTP on port
8787, HTTPS on port 8788. Filter those ports to suit your network.

Read the setup code and the certificate fingerprint, then open
`https://server-address:8788/setup` and follow
[the setup](onboarding.en.md#open-the-assistant).

```bash
sudo cat /var/lib/status-page/setup.code
sudo journalctl -u status-page | grep setup_certificate
```

An optional `/etc/status-page/settings.json` pins the settings (example:
`/usr/share/doc/status-page/settings.example.json`). As with the Docker image,
it disables the setup and port 8788. Variables such as `AUTH_*` or
`STATUS_PAGE_TRUSTED_PROXIES` go in `/etc/default/status-page`. Then restart
with `sudo systemctl restart status-page`.

## Collector

Create the collector on the server and open its pairing page, then on the
collector machine:

```bash
sudo apt install ./status-page-collector_1.4.0~test.42_amd64.deb
sudo STATUS_PAGE_AGENT_PAIRING_CODE='displayed-code' \
  status-page-collector-pair 'https://status.example.com'
```

Without the variable, the command asks for the code. The service starts only
once paired. Its local page listens on the machine itself only.

With a private certificate authority, add
`STATUS_PAGE_AGENT_CA_FILE=/etc/status-page/ca.pem` to
`/etc/default/status-page-collector` and in front of the pairing command. The
`status-page` account must be able to read the file.

To pair the machine with another server, delete
`/var/lib/status-page-collector/collector.json` and run the command again.

## Uninstall

`sudo apt remove` and `sudo apt purge` stop the service and keep the data, the
settings and the `status-page` account. Installing the package again resumes
the same instance. To erase everything, after a backup:

```bash
sudo rm -rf /var/lib/status-page /var/lib/status-page-collector /etc/status-page
sudo userdel status-page
```
