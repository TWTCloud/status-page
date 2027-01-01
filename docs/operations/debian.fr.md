# Installer sur Debian 13

[Read the English guide](debian.en.md)

> Le dépôt APT ouvre avec la version 1.6.0. D’ici là, [utilisez Docker](onboarding.fr.md).

```bash
curl -fsSL https://www.twtstatus.com/install.sh | sudo bash
```

La commande installe le serveur depuis Stable sur Debian 13 (`amd64` ou
`arm64`). Pour le canal Test, lancez la commande suivante. Stable devient
disponible après sa première promotion.

```bash
curl -fsSL https://www.twtstatus.com/install.sh | sudo bash -s -- --test
```

Ajoutez `--collector` après `--` pour installer un collecteur. Le script indique
comment terminer le démarrage ou l’appairage. Pour réparer une installation,
relancez la commande avec le même rôle et le même canal.

## Configuration manuelle

| Paquet | Rôle | Service | Données |
| --- | --- | --- | --- |
| `twt-status` | serveur | `twt-status.service` | `/var/lib/twt-status` |
| `twt-status-collector` | collecteur d’un serveur distant | `twt-status-collector.service` | `/var/lib/twt-status-collector` |

Une machine porte l’un ou l’autre : installer un paquet retire l’autre sans
toucher à ses données. Les deux services tournent sous le compte
`twt-status`, créé à l’installation.

Installez `curl` et `gpg` depuis Debian si nécessaire. Pour configurer Test,
téléchargez son certificat, comparez son empreinte principale à
`0FDE78A6DA9ED7AB85B9922CE12EA90DF3D3EB0B`, puis ajoutez la source.
Pour Stable, remplacez `test` par `stable` dans les noms de fichier et dans
`Suites`, et vérifiez l’empreinte `FC88512E24A028C99380E2B25C4071EA57415442`.

```bash
work=$(mktemp -d)
curl -fsSLo "$work/twt-status-test-archive-keyring.gpg" \
  https://packages.twtstatus.com/apt/twt-status-test-archive-keyring.gpg
gpg --homedir "$work" --show-keys --with-fingerprint "$work/twt-status-test-archive-keyring.gpg"
```

Poursuivez si le fichier contient un seul certificat et affiche l’empreinte attendue.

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

Pour un collecteur, remplacez `twt-status` par `twt-status-collector` dans la
commande `apt install`. Le trousseau installe et actualise les certificats des
deux canaux. La source doit rester lisible par les services et seul `root` doit pouvoir
l’écrire. Indiquez un seul canal et le chemin `Signed-By` correspondant.

Pour installer un fichier téléchargé sans configurer le dépôt TWT Status,
utilisez par exemple `sudo apt install ./twt-status_1.5.0~test.42_amd64.deb`.
Les paquets recommandent le trousseau pour que vous puissiez installer un
fichier téléchargé même si le trousseau est indisponible.

## Serveur

Le service démarre aussitôt et écoute sur toutes les interfaces : HTTP sur le
port 8787, HTTPS sur le port 8788. Filtrez ces ports selon votre réseau.

Lisez le code de démarrage et l’empreinte du certificat, puis ouvrez
`https://adresse-du-serveur:8788/` et suivez
[l’assistant](onboarding.fr.md#ouvrir-lassistant).

```bash
sudo cat /var/lib/twt-status/setup.code
sudo journalctl -u twt-status | grep setup_certificate
```

Un fichier facultatif `/etc/twt-status/settings.json` fixe les réglages
(exemple : `/usr/share/doc/twt-status/settings.example.json`). Comme avec
l’image Docker, il désactive l’assistant et le port 8788. Les variables telles
que `AUTH_*` ou `TWT_STATUS_TRUSTED_PROXIES` se placent dans
`/etc/default/twt-status`. Redémarrez ensuite avec
`sudo systemctl restart twt-status`.

## Collecteur

Créez le collecteur sur le serveur et ouvrez sa page d’appairage, puis, sur la
machine du collecteur :

```bash
sudo twt-status-collector-pair 'https://status.example.com'
```

Saisissez le code d’appairage à l’invite. Le terminal masque la saisie.
Pour une exécution automatisée, fournissez `TWT_STATUS_AGENT_PAIRING_CODE`
dans l’environnement. Le service ne démarre qu’une fois l’appairage fait.
Sa page locale n’écoute que sur la machine elle-même.

Avec une autorité de certification privée, ajoutez
`TWT_STATUS_AGENT_CA_FILE=/etc/twt-status/ca.pem` à
`/etc/default/twt-status-collector` et devant la commande d’appairage. Le
fichier doit être lisible par le compte `twt-status`.

Pour appairer la machine avec un autre serveur, supprimez
`/var/lib/twt-status-collector/collector.json` puis relancez la commande.

## Mises à jour

**Plateforme → Mises à jour** vérifie la source, affiche la version et ses notes,
puis l’installe après confirmation. Le service `twt-status` n’a aucun droit
sur le système : il dépose une demande, que `twt-status-update.service`
exécute en `root` avec APT, sur la seule source TWT Status.

- La base est d’abord copiée dans
  `/var/lib/twt-status/before-update.sqlite3` (la copie précédente est
  remplacée).
- Seul le paquet TWT Status est mis à jour, sans retrait de paquet. Si une
  version demande un nouveau paquet Debian, l’interface signale l’échec :
  lancez alors la commande ci-dessous.
- Il n’y a pas de retour arrière automatique. En cas d’échec, lisez
  `sudo journalctl -u twt-status-update -u twt-status`.
- Un paquet bloqué par `apt-mark hold` n’est pas mis à jour.

Depuis la machine :

```bash
sudo apt update && sudo apt install --only-upgrade twt-status twt-status-archive-keyring
```

Un collecteur installé par paquet, avec la source APT, applique aussi la mise à
jour que son serveur demande depuis la même page. Pour refuser toute mise à jour
depuis l’interface sur une machine :
`sudo systemctl mask --now twt-status-update.path`.

Restaurer la base d’avant la mise à jour ne suffit pas à revenir en arrière :
il faut aussi réinstaller l’ancien paquet (`sudo apt install
twt-status=ancienne-version`), service arrêté.

## Changer de canal

Dans `/etc/apt/sources.list.d/twt-status.sources`, modifiez ensemble `Suites`
(`stable` ou `test`) et `Signed-By`
(`/usr/share/keyrings/twt-status-stable-archive-keyring.gpg` ou
`/usr/share/keyrings/twt-status-test-archive-keyring.gpg`). Chaque canal utilise
sa propre clé. Lancez `sudo apt update` et redémarrez le service du serveur ou
du collecteur. Si vous passez de Test à Stable, APT attend une version Stable
plus récente que celle installée.

## Désinstaller

`sudo apt remove` et `sudo apt purge` arrêtent le service et conservent les
données, les réglages et le compte `twt-status`. Réinstaller le paquet reprend
la même instance. Pour tout effacer, après une sauvegarde :

```bash
sudo rm -rf /var/lib/twt-status /var/lib/twt-status-collector /etc/twt-status
sudo userdel twt-status
```

Pour supprimer aussi la source et les certificats après avoir retiré le paquet du serveur ou du collecteur :

```bash
sudo rm -f /etc/apt/sources.list.d/twt-status.sources
sudo apt purge twt-status-archive-keyring
sudo rm -f /usr/share/keyrings/twt-status-{stable,test}-archive-keyring.gpg
sudo apt update
```

## Publier le dépôt

Attachez `packages.twtstatus.com` au Worker `packages-twtstatus-com`. Au départ,
les deux index `/apt/dists/{stable,test}/InRelease` doivent répondre HTTP 404.
Publiez le fichier `packaging/install.sh` à l’adresse
`https://www.twtstatus.com/install.sh` lorsque Test est disponible.

Dans l’environnement GitHub `prod`, configurez les secrets
`PACKAGES_TWTSTATUS_COM`, `APT_SIGNING_KEY`, `APT_SIGNING_PASSPHRASE`,
`APT_TEST_SIGNING_KEY` et `APT_TEST_SIGNING_PASSPHRASE`. Pour chaque canal,
importez dans GitHub uniquement l’export de la sous-clé secrète de signature.
Configurez aussi la variable `CLOUDFLARE_ACCOUNT_ID` et, si nécessaire,
`APT_MAINTAINER` avec un contact générique du projet.

1. Lancez **Publish APT** sur `main` avec `channel: test`, une version Test
   numérotée qui contient cette configuration et `first_publication` coché.
2. Pour publier Stable, exécutez **Promote Stable** pour l’image, puis **Publish
   APT** avec `channel: stable` et le même numéro Test. Stable reçoit le paquet
   déjà publié dans Test.
3. Après la première publication Test, définissez la variable de dépôt
   `PACKAGES_TWTSTATUS_COM_DEPLOY_ENABLED` à `true` pour automatiser la suite.
   Un échec APT reste visible dans l’exécution qui a publié l’image.

La publication vérifie les index en ligne des deux canaux et ne resigne que
celui qu’elle publie. Elle conserve les cinq dernières versions de chaque
paquet par canal et architecture. Renouvelez les sous-clés avant le
27 décembre 2028 et augmentez la version du trousseau dans `build-deb.sh`
lorsque ses certificats changent. Distribuez le trousseau actualisé sur les
deux canaux avant de signer avec de nouvelles sous-clés.

La 1.3.0 cherche ses mises à jour sous l’ancien nom du dépôt GitHub. Gardez
ce nom disponible pour que GitHub continue à rediriger ces serveurs.
