# Passer de la 1.3.0 à la version suivante

[Read the English guide](upgrade-from-1.3.en.md)

Jusqu’à la 1.3.0, TWT Status s’appelait `status-page`. L’image, le programme,
les dossiers et les variables portent maintenant le nom `twt-status`. Vous
n’avez rien à renommer : les anciens noms restent acceptés et vos données
restent dans leur volume.

| Jusqu’à la 1.3.0 | Maintenant |
| --- | --- |
| `ghcr.io/twtcloud/status-page` | `ghcr.io/twtcloud/twt-status` |
| `/var/lib/status-page` | `/var/lib/twt-status` |
| `/etc/status-page/settings.json` | `/etc/twt-status/settings.json` |
| `/usr/local/bin/status-page` | `/usr/local/bin/twt-status` |
| `STATUS_PAGE_…` | `TWT_STATUS_…` |

Si une variable existe sous les deux noms, le nouveau l’emporte. La base garde
son nom de fichier, `status-page.sqlite3`.

## Copier les données d’abord

La 1.3.0 ne sait pas lire une base mise à jour. Pour pouvoir y revenir, faites
une copie du volume, serveur arrêté :

```bash
docker stop status-page
docker run --rm --volume status-page-data:/from:ro --volume status-page-data-1.3.0:/to \
  alpine cp -a /from/. /to/
```

## Avec le bouton de mise à jour

Dans **Plateforme → Mises à jour**, installez la nouvelle version comme
d’habitude. Le conteneur garde son nom, son volume et ses réglages. Si le
nouveau serveur ne répond pas, la 1.3.0 et sa base reviennent d’elles-mêmes.

## Avec `docker run`

Supprimez le conteneur en gardant le volume, puis relancez votre commande
habituelle avec la nouvelle image. Le reste de la commande peut rester
identique :

```bash
docker rm status-page
docker run -d --pull always --name status-page --restart unless-stopped \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  --sysctl 'net.ipv4.ping_group_range=65532 65532' \
  --publish 8787:8788 \
  --mount type=volume,source=status-page-data,target=/var/lib/status-page \
  ghcr.io/twtcloud/twt-status:stable
```

Vous pouvez aussi monter le même volume dans `/var/lib/twt-status`. L’image
déclare ce dossier : si vous gardez l’ancien, Docker crée à côté un volume
sans nom, qui reste vide.

## Avec Docker Compose

Compose nomme le volume d’après le projet. Si vous passez au nouvel
[exemple](../../examples/compose.yaml), gardez l’ancien nom de projet, sinon le
serveur démarre sur un volume vide :

```bash
docker compose -p status-page down
TWT_STATUS_IMAGE=ghcr.io/twtcloud/twt-status:stable \
  docker compose -p status-page -f examples/compose.yaml up -d --wait --pull always
```

N’ajoutez pas `--volumes` à `down` : cette option supprime les données. Si vous
gardez votre propre fichier, changez seulement l’image.

## La nouvelle console

La page d’accueil et les liens des e-mails de compte ouvrent maintenant la
console, à l’adresse `/console/`, avec les mêmes comptes. L’ancienne
administration reste à l’adresse `/app`. Pour la garder en page d’accueil, lancez
le serveur avec `TWT_STATUS_CONSOLE=0`.

## Collecteurs

Les collecteurs 1.3.0 continuent de fonctionner avec le nouveau serveur.
Mettez-les à jour ensuite : dans la nouvelle console, ouvrez **Plateforme → Mises
à jour**, puis **Commande de mise à jour** sous « Collecteurs à mettre à jour ».
Lancez cette commande sur la machine du collecteur : elle retrouve un conteneur
qui porte encore l’ancien nom.

## Revenir à la 1.3.0

Arrêtez et supprimez le nouveau conteneur, puis lancez la 1.3.0 sur la copie :

```bash
docker rm -f status-page
docker run -d --name status-page --restart unless-stopped \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  --sysctl 'net.ipv4.ping_group_range=65532 65532' \
  --publish 8787:8788 \
  --mount type=volume,source=status-page-data-1.3.0,target=/var/lib/status-page \
  ghcr.io/twtcloud/status-page:1.3.0
```

Ce qui a été enregistré depuis la copie n’y figure pas.
