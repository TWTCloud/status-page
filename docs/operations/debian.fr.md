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

## Désinstaller

`sudo apt remove` et `sudo apt purge` arrêtent le service et conservent les
données, les réglages et le compte `status-page`. Réinstaller le paquet reprend
la même instance. Pour tout effacer, après une sauvegarde :

```bash
sudo rm -rf /var/lib/status-page /var/lib/status-page-collector /etc/status-page
sudo userdel status-page
```
