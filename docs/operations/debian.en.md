# Install on Debian 13

[Lire le guide en français](debian.fr.md)

> The APT repository opens with version 1.6.0. Until then, [use Docker](onboarding.en.md).

```bash
curl -fsSL https://www.twtstatus.com/install.sh | sudo bash
```

The command installs the server from Stable on Debian 13 (`amd64` or
`arm64`). To use Test, run the following command. Stable becomes available
after its first promotion.

```bash
curl -fsSL https://www.twtstatus.com/install.sh | sudo bash -s -- --test
```

Add `--collector` after `--` to install a collector. The script shows how to
finish setup or pairing. To repair an installation, rerun the command with the
same role and channel.

## Manual setup

| Package | Role | Service | Data |
| --- | --- | --- | --- |
| `twt-status` | server | `twt-status.service` | `/var/lib/twt-status` |
| `twt-status-collector` | collector of a remote server | `twt-status-collector.service` | `/var/lib/twt-status-collector` |

A machine holds one or the other: installing one removes the other and leaves
its data alone. Both services run as the `twt-status` account, created at
installation.

Install `curl` and `gpg` from Debian if needed. To configure Test, download
its certificate, compare its primary fingerprint with
`0FDE78A6DA9ED7AB85B9922CE12EA90DF3D3EB0B`, then add the source.
For Stable, replace `test` with `stable` in the filenames and in `Suites`,
and verify the fingerprint `FC88512E24A028C99380E2B25C4071EA57415442`.

```bash
work=$(mktemp -d)
curl -fsSLo "$work/twt-status-test-archive-keyring.gpg" \
  https://packages.twtstatus.com/apt/twt-status-test-archive-keyring.gpg
gpg --homedir "$work" --show-keys --with-fingerprint "$work/twt-status-test-archive-keyring.gpg"
```

Continue if the file contains one certificate and shows the expected fingerprint.

```bash
sudo install -m 0644 "$work/twt-status-test-archive-keyring.gpg" /usr/share/keyrings/
rm -r "$work"
sudo tee /etc/apt/sources.list.d/twt-status.sources <<'EOF'
Types: deb
URIs: https://packages.twtstatus.com/apt
Suites: test
Components: main
Signed-By: /usr/share/keyrings/twt-status-test-archive-keyring.gpg
EOF
sudo apt update
sudo apt install twt-status twt-status-archive-keyring
```

For a collector, replace `twt-status` with `twt-status-collector` in the
`apt install` command. The keyring installs and updates both certificates.
Keep the source readable by the services and writable only by `root`. Specify
one channel and its matching `Signed-By` path.

To install a downloaded file without configuring the TWT Status repository,
run, for example, `sudo apt install ./twt-status_1.5.0~test.42_amd64.deb`.
The packages recommend the keyring so that you can install a downloaded file
when the keyring is unavailable.

## Server

The service starts right away and listens on every interface: HTTP on port
8787, HTTPS on port 8788. Filter those ports to suit your network.

Read the startup code and the certificate fingerprint, then open
`https://server-address:8788/` and follow
[the setup](onboarding.en.md#open-the-assistant).

```bash
sudo cat /var/lib/twt-status/setup.code
sudo journalctl -u twt-status | grep setup_certificate
```

An optional `/etc/twt-status/settings.json` pins the settings (example:
`/usr/share/doc/twt-status/settings.example.json`). As with the Docker image,
it disables the setup and port 8788. Variables such as `AUTH_*` or
`TWT_STATUS_TRUSTED_PROXIES` go in `/etc/default/twt-status`. Then restart
with `sudo systemctl restart twt-status`.

## Collector

Create the collector on the server and open its pairing page, then on the
collector machine:

```bash
sudo twt-status-collector-pair 'https://status.example.com'
```

Enter the pairing code when prompted. The terminal hides what you type.
Automation can supply `TWT_STATUS_AGENT_PAIRING_CODE` in the environment.
The service starts only once paired. Its local page listens on the machine
itself only.

With a private certificate authority, add
`TWT_STATUS_AGENT_CA_FILE=/etc/twt-status/ca.pem` to
`/etc/default/twt-status-collector` and in front of the pairing command. The
`twt-status` account must be able to read the file.

To pair the machine with another server, delete
`/var/lib/twt-status-collector/collector.json` and run the command again.

## Updates

**Platform → Updates** checks the source, shows the version and its notes, then
installs it once confirmed. The `twt-status` service has no rights over the
system: it leaves a request that `twt-status-update.service` carries out as
`root` with APT, from the TWT Status source alone.

- The database is first copied to
  `/var/lib/twt-status/before-update.sqlite3` (replacing the previous copy).
- Only the TWT Status package is upgraded, and nothing is removed. If a
  version needs a new Debian package, the page reports the failure: run the
  command below instead.
- Nothing is rolled back automatically. If it fails, read
  `sudo journalctl -u twt-status-update -u twt-status`.
- A package held with `apt-mark hold` is not updated.

From the machine:

```bash
sudo apt update && sudo apt install --only-upgrade twt-status twt-status-archive-keyring
```

A collector installed from a package, with the APT source, also applies the
update its server asks for from the same page. To refuse every update from the
web interface on a machine:
`sudo systemctl mask --now twt-status-update.path`.

Restoring the pre-update database is not enough to go back: the previous package
has to be installed again too (`sudo apt install
twt-status=previous-version`), with the service stopped.

## Switch channels

In `/etc/apt/sources.list.d/twt-status.sources`, edit `Suites` (`stable` or
`test`) and `Signed-By`
(`/usr/share/keyrings/twt-status-stable-archive-keyring.gpg` or
`/usr/share/keyrings/twt-status-test-archive-keyring.gpg`) together. Each
channel uses its own key. Run `sudo apt update` and restart the server or
collector service. When moving from Test to Stable, APT waits for a Stable
version newer than the one installed.

## Uninstall

`sudo apt remove` and `sudo apt purge` stop the service and keep the data, the
settings and the `twt-status` account. Installing the package again resumes
the same instance. To erase everything, after a backup:

```bash
sudo rm -rf /var/lib/twt-status /var/lib/twt-status-collector /etc/twt-status
sudo userdel twt-status
```

To remove the source and certificates after removing the server or collector package:

```bash
sudo rm -f /etc/apt/sources.list.d/twt-status.sources
sudo apt purge twt-status-archive-keyring
sudo rm -f /usr/share/keyrings/twt-status-{stable,test}-archive-keyring.gpg
sudo apt update
```

## Publish the repository

Attach `packages.twtstatus.com` to the `packages-twtstatus-com` Worker. Both
`/apt/dists/{stable,test}/InRelease` indexes must initially return HTTP 404.
Publish `packaging/install.sh` at `https://www.twtstatus.com/install.sh` once
Test is available.

In the `prod` GitHub environment, configure the secrets
`PACKAGES_TWTSTATUS_COM`, `APT_SIGNING_KEY`, `APT_SIGNING_PASSPHRASE`,
`APT_TEST_SIGNING_KEY` and `APT_TEST_SIGNING_PASSPHRASE`. For each channel,
store only the exported signing secret subkey in GitHub. Set the
`CLOUDFLARE_ACCOUNT_ID` variable and optionally `APT_MAINTAINER` with a
generic project contact.

1. Run **Publish APT** on `main` with `channel: test`, a numbered Test build
   that includes this configuration and `first_publication` selected.
2. For Stable, run **Promote Stable** for the image, then **Publish APT** with
   `channel: stable` and the same Test number. Stable receives the package
   already published in Test.
3. After the first Test publication, set the repository variable
   `PACKAGES_TWTSTATUS_COM_DEPLOY_ENABLED` to `true` to automate later
   publications. APT failures appear in the run that published the image.

Publication verifies the live indexes for both channels and signs the
published channel's index. Each channel retains the last five versions of
each package per architecture. Renew the signing subkeys before 27 December
2028 and bump the keyring version in `build-deb.sh` if its certificates
change. Distribute the updated keyring on both channels before signing with
new subkeys.

Version 1.3.0 checks for updates under the former GitHub repository name.
Keep that name available so that GitHub continues to redirect those servers.
