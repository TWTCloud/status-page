# Upgrade from 1.3.0

[Lire le guide en français](upgrade-from-1.3.fr.md)

Up to 1.3.0, TWT Status was named `status-page`. The image, the program, the
directories and the variables are now named `twt-status`. You do not have to
rename anything: the former names are still accepted and your data stays in its
volume.

| Up to 1.3.0 | Now |
| --- | --- |
| `ghcr.io/twtcloud/status-page` | `ghcr.io/twtcloud/twt-status` |
| `/var/lib/status-page` | `/var/lib/twt-status` |
| `/etc/status-page/settings.json` | `/etc/twt-status/settings.json` |
| `/usr/local/bin/status-page` | `/usr/local/bin/twt-status` |
| `STATUS_PAGE_…` | `TWT_STATUS_…` |

If a variable exists under both names, the new one wins. The database keeps its
file name, `status-page.sqlite3`.

## Copy the data first

1.3.0 cannot read an upgraded database. To be able to go back, copy the volume
while the server is stopped:

```bash
docker stop status-page
docker run --rm --volume status-page-data:/from:ro --volume status-page-data-1.3.0:/to \
  alpine cp -a /from/. /to/
```

## With the update button

In **Platform → Updates**, install the new version as usual. The container
keeps its name, volume and settings. If the new server does not answer, 1.3.0
and its database come back on their own.

## With `docker run`

Remove the container, keep the volume, then run your usual command with the new
image. The rest of the command can stay the same:

```bash
docker rm status-page
docker run -d --pull always --name status-page --restart unless-stopped \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  --sysctl 'net.ipv4.ping_group_range=65532 65532' \
  --publish 8787:8788 \
  --mount type=volume,source=status-page-data,target=/var/lib/status-page \
  ghcr.io/twtcloud/twt-status:stable
```

You can also mount the same volume at `/var/lib/twt-status`. The image declares
that directory: if you keep the former one, Docker creates an unnamed volume
beside it, which stays empty.

## With Docker Compose

Compose names the volume after the project. If you move to the current
[example](../../examples/compose.yaml), keep the former project name, or the
server starts on an empty volume:

```bash
docker compose -p status-page down
TWT_STATUS_IMAGE=ghcr.io/twtcloud/twt-status:stable \
  docker compose -p status-page -f examples/compose.yaml up -d --wait --pull always
```

Do not add `--volumes` to `down`: that option deletes the data. If you keep your
own file, only change the image.

## The new console

The home page and the links in account emails now open the console, at
`/console/`, with the same accounts. The previous administration stays at `/app`.
To keep it on the home page, start the server with `TWT_STATUS_CONSOLE=0`.

## Collectors

1.3.0 collectors keep working with the new server. Update them afterwards: in the
new console, open **Platform → Updates**, then **Update command** under
“Collectors to update”. Run this command on the collector's machine: it finds a
container that still has the former name.

## Go back to 1.3.0

Stop and remove the new container, then start 1.3.0 on the copy:

```bash
docker rm -f status-page
docker run -d --name status-page --restart unless-stopped \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  --sysctl 'net.ipv4.ping_group_range=65532 65532' \
  --publish 8787:8788 \
  --mount type=volume,source=status-page-data-1.3.0,target=/var/lib/status-page \
  ghcr.io/twtcloud/status-page:1.3.0
```

Anything saved after the copy is not in it.
