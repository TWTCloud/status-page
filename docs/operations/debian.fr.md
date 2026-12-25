# Installer sur Debian 13

[Read the English guide](debian.en.md)

Deux paquets Debian, pour `amd64` et `arm64`, contiennent le même programme
que l’image Docker :

| Paquet | Rôle | Service | Données |
| --- | --- | --- | --- |
| `status-page` | serveur | `status-page.service` | `/var/lib/status-page` |
| `status-page-collector` | collecteur d’un serveur distant | `status-page-collector.service` | `/var/lib/status-page-collector` |

Une machine porte l’un ou l’autre : installer un paquet retire l’autre sans
toucher à ses données. Les deux services tournent sous le compte
`status-page`, créé à l’installation.

## Source APT

La source APT apporte les mises à jour, depuis l’interface comme depuis la
machine. **Aucun dépôt n’est encore publié et son adresse reste à choisir :**
`packages.example.com` est un exemple.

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
sudo apt install status-page   # ou status-page-collector
```

`Suites` est le canal de l’installation : `stable` ou `test`. Il n’y a ni
réglage ni variable. Le fichier doit garder cette forme (une seule source,
`https`, cette clé, écrite par `root` seul), sinon l’interface la refuse.

Sans dépôt, un paquet se télécharge et s’installe directement, comme
ci-dessous.

## Serveur

```bash
sudo apt install ./status-page_1.4.0~test.42_amd64.deb
```

Le service démarre aussitôt et écoute sur toutes les interfaces : HTTP sur le
port 8787, HTTPS sur le port 8788. Filtrez ces ports selon votre réseau.

Lisez le code de démarrage et l’empreinte du certificat, puis ouvrez
`https://adresse-du-serveur:8788/setup` et suivez
[l’assistant](onboarding.fr.md#ouvrir-lassistant).

```bash
sudo cat /var/lib/status-page/setup.code
sudo journalctl -u status-page | grep setup_certificate
```

Un fichier facultatif `/etc/status-page/settings.json` fixe les réglages
(exemple : `/usr/share/doc/status-page/settings.example.json`). Comme avec
l’image Docker, il désactive l’assistant et le port 8788. Les variables telles
que `AUTH_*` ou `STATUS_PAGE_TRUSTED_PROXIES` se placent dans
`/etc/default/status-page`. Redémarrez ensuite avec
`sudo systemctl restart status-page`.

## Collecteur

Créez le collecteur sur le serveur et ouvrez sa page d’appairage, puis, sur la
machine du collecteur :

```bash
sudo apt install ./status-page-collector_1.4.0~test.42_amd64.deb
sudo STATUS_PAGE_AGENT_PAIRING_CODE='code-affiché' \
  status-page-collector-pair 'https://status.example.com'
```

Sans la variable, la commande demande le code. Le service ne démarre qu’une
fois l’appairage fait. Sa page locale n’écoute que sur la machine elle-même.

Avec une autorité de certification privée, ajoutez
`STATUS_PAGE_AGENT_CA_FILE=/etc/status-page/ca.pem` à
`/etc/default/status-page-collector` et devant la commande d’appairage. Le
fichier doit être lisible par le compte `status-page`.

Pour appairer la machine avec un autre serveur, supprimez
`/var/lib/status-page-collector/collector.json` puis relancez la commande.

## Mises à jour

**Plateforme → Mises à jour** vérifie la source, affiche la version et ses notes,
puis l’installe après confirmation. Le service `status-page` n’a aucun droit
sur le système : il dépose une demande, que `status-page-update.service`
exécute en `root` avec APT, sur la seule source Status Page.

- La base est d’abord copiée dans
  `/var/lib/status-page/before-update.sqlite3` (la copie précédente est
  remplacée).
- Seul le paquet Status Page est mis à jour, sans retrait de paquet. Si une
  version demande un nouveau paquet Debian, l’interface signale l’échec :
  lancez alors la commande ci-dessous.
- Il n’y a pas de retour arrière automatique. En cas d’échec, lisez
  `sudo journalctl -u status-page-update -u status-page`.
- Un paquet bloqué par `apt-mark hold` n’est pas mis à jour.

Depuis la machine :

```bash
sudo apt update && sudo apt install --only-upgrade status-page
```

Un collecteur installé par paquet, avec la source APT, applique aussi la mise à
jour que son serveur demande depuis la même page. Pour refuser toute mise à jour
depuis l’interface sur une machine :
`sudo systemctl mask --now status-page-update.path`.

Pour changer de canal, modifiez `Suites` puis redémarrez le service. APT ne
revient jamais à une version antérieure : une installation Test passée sur
Stable attend que Stable la dépasse.

Restaurer la base d’avant la mise à jour ne suffit pas à revenir en arrière :
il faut aussi réinstaller l’ancien paquet (`sudo apt install
status-page=ancienne-version`), service arrêté.

## Désinstaller

`sudo apt remove` et `sudo apt purge` arrêtent le service et conservent les
données, les réglages et le compte `status-page`. Réinstaller le paquet reprend
la même instance. Pour tout effacer, après une sauvegarde :

```bash
sudo rm -rf /var/lib/status-page /var/lib/status-page-collector /etc/status-page
sudo userdel status-page
```

## Publier le dépôt (mainteneur)

Rien ne se publie tout seul : le workflow **Publish APT** se lance à la main, sur
`main`. Avant la première fois, renseignez dans le dépôt GitHub :

| Nom | Type | Contenu |
| --- | --- | --- |
| `APT_REPOSITORY_URL` | variable | adresse publique du dépôt, par exemple `https://packages.example.com/apt` |
| `APT_MAINTAINER` | variable facultative | champ `Maintainer` des paquets, `Nom <adresse>` |
| `CLOUDFLARE_ACCOUNT_ID` | variable | compte qui porte la zone du domaine |
| `CLOUDFLARE_API_TOKEN` | secret | droit de déployer un Worker et son domaine |
| `APT_SIGNING_KEY` | secret | clé privée OpenPGP dédiée, au format texte |
| `APT_SIGNING_PASSPHRASE` | secret facultatif | phrase de passe de cette clé |

Le workflow ne crée ni clé ni secret. Le dépôt est un Worker Cloudflare de
fichiers statiques (`status-page-packages`), attaché au domaine de l’adresse.

Avant la première publication, l’adresse doit déjà répondre 404 : attachez son
domaine au Worker `status-page-packages` sans y mettre de dépôt (une page
d’accueil suffit). Un nom absent du DNS, une erreur réseau ou tout autre statut
arrête le workflow, car rien ne prouve alors qu’aucun dépôt n’est publié.

1. **Test** : lancez *Publish APT* avec `channel: test` et le numéro d’une
   version Test publiée. La première fois, cochez `first_publication`.
2. **Stable** : lancez *Promote Stable* (images Docker), puis *Publish APT* avec
   `channel: stable` et le même numéro. Stable reçoit les fichiers mêmes de Test.

Chaque publication repart de ce qui est en ligne, vérifié avec la clé, et garde
les cinq dernières versions de chaque canal. Changer de clé de signature demande
de republier le dépôt à la main et de redistribuer la clé aux machines.
