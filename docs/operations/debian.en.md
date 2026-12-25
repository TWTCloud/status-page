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

## APT source

The APT source brings the updates, from the web interface and from the machine.
**No repository is published yet and its address is still to be chosen:**
`packages.example.com` is an example.

```bash
sudo install -d -m 0755 /etc/apt/keyrings
sudo curl -fsSLo /etc/apt/keyrings/status-page.gpg https://packages.example.com/apt/status-page.gpg
sudo tee /etc/apt/sources.list.d/status-page.sources <<'EOF'
Types: deb
URIs: https://packages.example.com/apt
Suites: stable
Components: main
Signed-By: /etc/apt/keyrings/status-page.gpg
EOF
sudo apt update
sudo apt install status-page   # or status-page-collector
```

`Suites` is the channel of the installation: `stable` or `test`. There is no
setting or variable for it. The file must keep this shape (one source, `https`,
this key, writable by `root` alone), or the web interface refuses it.

Without a repository, download a package and install it directly, as below.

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

## Updates

**Platform → Updates** checks the source, shows the version and its notes, then
installs it once confirmed. The `status-page` service has no rights over the
system: it leaves a request that `status-page-update.service` carries out as
`root` with APT, from the Status Page source alone.

- The database is first copied to
  `/var/lib/status-page/before-update.sqlite3` (replacing the previous copy).
- Only the Status Page package is upgraded, and nothing is removed. If a
  version needs a new Debian package, the page reports the failure: run the
  command below instead.
- Nothing is rolled back automatically. If it fails, read
  `sudo journalctl -u status-page-update -u status-page`.
- A package held with `apt-mark hold` is not updated.

From the machine:

```bash
sudo apt update && sudo apt install --only-upgrade status-page
```

A collector installed from a package, with the APT source, also applies the
update its server asks for from the same page. To refuse every update from the
web interface on a machine:
`sudo systemctl mask --now status-page-update.path`.

To change channel, edit `Suites` and restart the service. APT never goes back to
an earlier version: a Test installation moved to Stable waits until Stable is
ahead of it.

Restoring the pre-update database is not enough to go back: the previous package
has to be installed again too (`sudo apt install
status-page=previous-version`), with the service stopped.

## Uninstall

`sudo apt remove` and `sudo apt purge` stop the service and keep the data, the
settings and the `status-page` account. Installing the package again resumes
the same instance. To erase everything, after a backup:

```bash
sudo rm -rf /var/lib/status-page /var/lib/status-page-collector /etc/status-page
sudo userdel status-page
```

## Publish the repository (maintainer)

Nothing publishes by itself: the **Publish APT** workflow is started by hand, on
`main`. Before the first time, set in the GitHub repository:

| Name | Kind | Content |
| --- | --- | --- |
| `APT_REPOSITORY_URL` | variable | public address of the repository, for example `https://packages.example.com/apt` |
| `APT_MAINTAINER` | optional variable | `Maintainer` field of the packages, `Name <address>` |
| `CLOUDFLARE_ACCOUNT_ID` | variable | account that holds the zone of the domain |
| `CLOUDFLARE_API_TOKEN` | secret | may deploy a Worker and its domain |
| `APT_SIGNING_KEY` | secret | dedicated OpenPGP private key, ASCII armored |
| `APT_SIGNING_PASSPHRASE` | optional secret | passphrase of that key |

The workflow creates no key and no secret. The repository is a Cloudflare Worker
of static files (`status-page-packages`), attached to the domain of the address.

Before the first publication, the address must already answer 404: attach its
domain to the `status-page-packages` Worker with no repository in it (a home page
is enough). A name missing from DNS, a network error or any other status stops the
workflow, since nothing then proves that no repository is published.

1. **Test**: run *Publish APT* with `channel: test` and the number of a published
   Test version. Tick `first_publication` the first time.
2. **Stable**: run *Promote Stable* (Docker images), then *Publish APT* with
   `channel: stable` and the same number. Stable receives the very files of Test.

Each publication starts from what is online, verified with the key, and keeps the
last five versions of each channel. Changing the signing key means republishing
the repository by hand and handing the key to the machines again.
