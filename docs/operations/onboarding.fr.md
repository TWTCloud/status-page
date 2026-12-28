# Configurer une instance neuve

[Read the English guide](onboarding.en.md)

## Démarrer l’image

Sur l’hôte Docker, lancez l’image `stable` avec un volume nommé neuf.

```bash
docker run -d --pull always --name twt-status --restart unless-stopped \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  --sysctl 'net.ipv4.ping_group_range=65532 65532' \
  --publish 8787:8788 \
  --mount type=volume,source=twt-status-data,target=/var/lib/twt-status \
  ghcr.io/twtcloud/twt-status:stable
```

Cette commande publie HTTPS sur toutes les interfaces. Pour limiter l’accès
à l’hôte Docker, utilisez `--publish 127.0.0.1:8787:8788`.
L’[exemple Compose](../../examples/compose.yaml) utilise cette publication
sur la boucle locale.

```bash
docker compose -f examples/compose.yaml up -d --wait --pull always
docker compose -f examples/compose.yaml logs twt-status
```

## Ouvrir l’assistant

Sur une instance neuve, la page d’accueil et les autres pages ouvertes en
HTTPS mènent à l’assistant, dans la console à l’adresse `/console/`. Une fois le
serveur configuré, la page d’accueil mène à la console. Avec
`TWT_STATUS_CONSOLE=0`, l’assistant est à l’adresse `/setup` et la page d’accueil
mène à `/app`. `/setup` fonctionne aussi sans JavaScript, quel que soit le
réglage.

1. Avec `docker run`, lisez `docker logs twt-status`. Dans les journaux,
   repérez la ligne qui commence par `Startup code:` et gardez ce code privé.
   L’événement `setup_certificate` indique l’empreinte du certificat dans
   le champ `sha256`.
2. Ouvrez `https://192.0.2.10:8787/` en utilisant l’adresse IP ou le nom
   DNS de l’hôte Docker et le port HTTPS publié. Sur l’hôte Docker, vous pouvez
   aussi ouvrir [https://127.0.0.1:8787/](https://127.0.0.1:8787/).
   En HTTPS direct, vérifiez le certificat auto-signé comme indiqué ci-dessous.
   Derrière un proxy ou un tunnel, ouvrez son adresse HTTPS publique.
3. Saisissez le code, choisissez la langue, puis sélectionnez **Serveur**.
   Indiquez l’adresse e-mail du premier administrateur, un mot de passe d’au
   moins 12 caractères et un fuseau horaire. Nommez ensuite l’organisation.
4. Vérifiez le récapitulatif et terminez. L’assistant reprend l’origine
   ouverte au début du parcours comme adresse d’administration par défaut.
   Si un proxy est détecté, le champ **Proxys de confiance** contient son
   adresse au format CIDR. Gardez cette valeur pour lui faire confiance,
   modifiez-la ou effacez-la pour laisser le champ vide. Connectez-vous
   ensuite avec le compte créé.

### Reprendre dans un autre navigateur

Ouvrez le serveur en HTTPS et saisissez le même code de démarrage, lu dans
les journaux. Vous retrouvez l’étape atteinte et le brouillon. Le navigateur
précédent affiche à son tour l’écran de reprise et peut ressaisir le même
code pour reprendre la main. Cette procédure s’applique aux parcours Serveur
et Collecteur.

L’assistant laisse les champs de mot de passe vides. Si vous avez déjà
validé le mot de passe administrateur, vous pouvez poursuivre sans le
ressaisir. Depuis le navigateur qui a la main, choisissez **Recommencer
depuis le début** pour effacer le brouillon et revenir au choix du rôle.

Saisissez le code dans les 30 minutes suivant son émission. Vous disposez
ensuite d’une heure à compter de la première saisie réussie pour terminer le
parcours, y compris si vous changez de navigateur ou effacez le brouillon.
Les essais sont limités sur toute l’instance. Le code devient invalide à la
fin de la configuration. Si l’assistant signale que le code a expiré,
relancez le conteneur avec `docker restart twt-status` et lisez la dernière
ligne qui commence par `Startup code:`.
Avec Compose, utilisez `docker compose -f examples/compose.yaml restart twt-status`.

### Vérifier le certificat depuis une autre machine

Récupérez le champ `sha256` de l’événement `setup_certificate` dans les
journaux de l’hôte Docker via une connexion de confiance, par exemple SSH.
Depuis la machine où vous ouvrez l’assistant, lisez l’empreinte du certificat
présenté par le serveur.
[Empreintes de certificat OpenSSL](https://docs.openssl.org/3.5/man1/openssl-x509/#fingerprint)

```bash
host=192.0.2.10
port=8787
openssl s_client -connect "$host:$port" </dev/null 2>/dev/null \
  | openssl x509 -noout -sha256 -fingerprint
```

Adaptez l’adresse et le port publié. Dans la page d’avertissement du
navigateur, ouvrez les détails du certificat. Vérifiez que son empreinte
SHA-256 correspond aux journaux et à la commande avant d’accepter
l’exception ou de saisir le code. Le certificat est auto-signé et le
navigateur peut aussi signaler que son nom diffère de l’adresse ouverte.

### Démarrer derrière un proxy inverse ou Cloudflare Tunnel

Si le proxy ou `cloudflared` tourne sur l’hôte Docker, remplacez la publication
de la commande Docker par `--publish 127.0.0.1:8786:8787`. Le navigateur
accède au proxy en HTTPS et le proxy rejoint le port HTTP privé. Conservez
le `Host` public, y compris son port éventuel, et réécrivez
`X-Forwarded-Proto` avec le protocole de la connexion entrante. L’assistant
accepte la valeur `https` sur ce point d’entrée HTTP. Une requête en HTTP
simple reçoit un message qui indique le nom de l’hôte en HTTPS et invite à
utiliser le port publié pour HTTPS. Avec la commande du README, ce port est
`8787`. Derrière un proxy ou un tunnel, utilisez son adresse HTTPS publique.

Dans un hôte virtuel HTTPS Nginx déjà configuré pour `status.example.test`,
utilisez ce bloc. [Directives de proxy Nginx](https://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_set_header)

```nginx
location / {
    proxy_pass http://127.0.0.1:8786;
    proxy_set_header Host $http_host;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
}
```

Pour Cloudflare Tunnel, ajoutez une route **Published application** avec le
nom d’hôte `status.example.test` et l’URL de service `http://127.0.0.1:8786`.
Laissez **HTTP Host Header** vide pour conserver le nom public. Cloudflare
renseigne `X-Forwarded-Proto` d’après la connexion du navigateur. Dans les deux
exemples, ouvrez `https://status.example.test/`.
[Routes d’application](https://developers.cloudflare.com/tunnel/get-started/#publish-an-application) · [Paramètres d’origine](https://developers.cloudflare.com/tunnel/reference/origin-parameters/#httphostheader) · [En-têtes HTTP Cloudflare](https://developers.cloudflare.com/fundamentals/reference/http-headers/#x-forwarded-proto)

Pour définir les proxys de confiance dès le lancement, ajoutez
`--env TWT_STATUS_TRUSTED_PROXIES=192.0.2.20/32,192.0.2.21/32` à `docker run`,
avec les adresses sources des proxys qui se connectent au conteneur. Un proxy
sur l’hôte Docker arrive généralement depuis la passerelle du réseau Docker.
La variable s’applique pendant l’assistant et prévaut sur les réglages
enregistrés et ceux du fichier. **Plateforme → Réglages** affiche son nom
comme source et la valeur en lecture seule tant que la variable est définie.

## Installer un collecteur sur une autre machine

Renseignez l’adresse HTTPS publique du serveur dans **Plateforme → Réglages**.
Dans **Collecteurs**, créez un collecteur privé et ouvrez sa page d’appairage.
Les administrateurs de la plateforme peuvent aussi créer un collecteur partagé
dans **Plateforme → Collecteurs partagés**. Confirmez votre identité à l’invite :
avec votre mot de passe, sauf si un administrateur de la plateforme a choisi
autre chose dans **Plateforme → Réglages**.

Copiez la commande Docker affichée et exécutez-la sur la machine du collecteur.
Si vous avez déjà lancé un conteneur avec un volume vide, ouvrez son assistant
en HTTPS, saisissez son code de configuration et sélectionnez **Collecteur pour
un serveur existant**. Saisissez l’adresse HTTPS publique du serveur et le
code d’appairage qu’il affiche.

Le code d’appairage est valable une heure et sert une seule fois. La génération
d’un nouveau code invalide tout code inutilisé. Au premier contact, le serveur
affiche le collecteur **En ligne**. Conservez le volume du collecteur, qui garde
son rôle, sa clé de connexion et les résultats en attente. Sa page locale
affiche le serveur, le dernier contact, le nombre de moniteurs et les erreurs
de connexion.

Sélectionnez le collecteur lors de la création ou de la modification d’un
moniteur pour le faire vérifier depuis cette machine. Voir
[les collecteurs distants](../../README.md#remote-collectors) pour les fichiers
de jeton existants et les autorités de certification privées.

## Modifier les réglages

Après connexion, ouvrez le tableau de bord de l’organisation. Le bloc
**Premiers pas** mène aux écrans pour créer un moniteur, publier une page d’état,
configurer l’envoi d’e-mails, ajouter Telegram, connecter un fournisseur
OpenID Connect et installer un collecteur sur une autre machine. Le dernier
élément mène à **Collecteurs** et se coche au premier contact du collecteur
distant appairé. Le bloc disparaît une fois les six éléments terminés ou si
vous choisissez **Masquer les premiers pas**.

Dans le menu d’administration, ouvrez **Plateforme → Réglages**
pour l’adresse publique, les proxys de confiance, SMTP, l’API Telegram et
OIDC. Les réglages du compte permettent de modifier la langue. Les écrans
de l’organisation donnent accès à ses détails, ses canaux de notification,
ses moniteurs et ses pages.

Conservez le volume nommé pour les mises à jour. Les sauvegardes couvrent
les réglages SQLite. Gardez `instance.key` pour restaurer les secrets
chiffrés. Voir la [sauvegarde et la restauration](phase3-backups.md).

Si l’instance a déjà un administrateur ou un fichier monté dans
`/etc/twt-status/settings.json`, utilisez la connexion habituelle. Conservez
la publication de port existante lors d’une mise à jour avec ce fichier.
Pour un nouveau déploiement par fichier, publiez `127.0.0.1:8787:8787` si un
proxy HTTPS tourne sur l’hôte Docker, puis créez le premier compte avec
`create-admin`. Les valeurs définies par le fichier affichent leur source
et restent en lecture seule dans le navigateur. Voir les [réglages et le
stockage dans le README](../../README.md#settings-and-storage).

## Mises à jour Docker

Ouvrez **Plateforme → Mises à jour** avec un compte administrateur de la
plateforme pour voir la version installée, la dernière version de son canal
et les nouveautés. L’étiquette `:stable` suit Stable, pour un usage normal, avec
une version telle que `1.4.0`. Les étiquettes `:main` et `:test` suivent Test,
qui publie une version telle que `1.5.0-test.42` après chaque fusion. Stable
conserve les couches de l’image Test dont elle vient. Pour changer de canal,
recréez le conteneur avec l’autre étiquette en conservant son volume et ses
réglages. Stable ne peut pas ouvrir une base mise à jour par une version Test
plus récente. Avec Compose, définissez
`TWT_STATUS_IMAGE=ghcr.io/twtcloud/twt-status:main` pour suivre Test.

Le serveur consulte la source publique de son canal au démarrage puis une
fois par jour, sans compte, jeton ni identifiant d’instance. **Vérifier
maintenant** lance une vérification à la demande. Pour désactiver toutes les
vérifications, utilisez la page ou définissez `TWT_STATUS_UPDATE_CHECK=0`
au lancement. Si une vérification échoue, le serveur continue de fonctionner
et la page signale l’échec.

Avec Docker Engine autonome, vous pouvez aussi exécuter la commande affichée
sur l’hôte Docker. Elle lance l’image officielle par digest dans un conteneur
temporaire qui accède au socket Docker. Définissez `TWT_STATUS_CONTAINER_NAME`
sur le serveur si vous avez changé le nom du conteneur. Pour un collecteur,
exécutez sa commande sur son hôte et adaptez le nom du conteneur et le
répertoire de données si vous les avez personnalisés.

### Activer la mise à jour depuis le navigateur

Exécutez la commande suivante sur l’hôte Linux qui exécute Docker Engine
en mode autonome. Pour recréer l’instance de [Démarrer l’image](#démarrer-limage),
sauvegardez ses données, puis arrêtez et supprimez l’ancien conteneur en
gardant le volume nommé. Pour une installation personnalisée, conservez
le nom, les ports, l’étiquette de l’image, le montage des données et les
autres réglages existants.

**Ce conteneur contrôlera Docker, donc toute la machine.** Activez cet accès
uniquement sur une installation de confiance.
[Sécurité de Docker Engine](https://docs.docker.com/engine/security/#docker-daemon-attack-surface)

```bash
socket_gid=$(stat -Lc '%g' /var/run/docker.sock) && \
  docker run -d --pull always --name twt-status --restart unless-stopped \
    --read-only --cap-drop ALL --security-opt no-new-privileges:true \
    --sysctl 'net.ipv4.ping_group_range=65532 65532' \
    --publish 8787:8788 \
    --mount type=volume,source=twt-status-data,target=/var/lib/twt-status \
    --mount type=bind,source=/var/run/docker.sock,target=/var/run/docker.sock \
    --group-add "$socket_gid" \
    --env TWT_STATUS_DOCKER_UPDATES=1 \
    ghcr.io/twtcloud/twt-status:stable
```

Pour Compose, ajoutez `TWT_STATUS_DOCKER_UPDATES: "1"` sous `environment`,
`group_add: ["${DOCKER_SOCKET_GID}"]` et le montage
`/var/run/docker.sock:/var/run/docker.sock` sous `volumes`. Renseignez le
groupe dans `DOCKER_SOCKET_GID` sur l’hôte, puis recréez le service en gardant
le volume de données. Sur la page, confirmez **Mettre à jour** et attendez
le résultat. Le serveur s’arrête pendant la sauvegarde SQLite et le
remplacement du conteneur. Si le nouveau conteneur échoue à `/healthz`,
l’auxiliaire restaure l’ancien conteneur et sa base. La page affiche le
résultat après la reconnexion, avec l’étape qui a échoué.
Si Docker Engine ou l’auxiliaire s’arrête pendant le remplacement, la
restauration peut nécessiter un accès à l’hôte. L’auxiliaire conserve sa copie
SQLite sous `.docker-update` dans le répertoire de données.

### Mettre à jour les collecteurs depuis le serveur

Un collecteur ne se remplace que si son conteneur a accès à Docker, ce qui est
désactivé par défaut. **Qui prend le contrôle de ce collecteur contrôle alors
toute sa machine.** Pour un nouveau collecteur, ouvrez **Autoriser les mises à
jour depuis le serveur** sur sa page d’appairage et exécutez cette commande.

Pour un collecteur existant, mettez-le d’abord à jour avec sa commande, puis
recréez son conteneur avec le même volume, les mêmes options et les mêmes
arguments, en ajoutant avant le nom de l’image :

```text
--mount type=bind,source=/var/run/docker.sock,target=/var/run/docker.sock
--group-add "$(stat -Lc '%g' /var/run/docker.sock)"
--env TWT_STATUS_DOCKER_UPDATES=1
```

**Plateforme → Mises à jour** affiche alors **Mettre à jour** pour ce
collecteur, et **Tout mettre à jour** à partir de deux. Ces boutons demandent la
confirmation des actions sensibles. Aucun port n’est à ouvrir : le collecteur
reçoit l’ordre à son prochain contact, avec pour seul contenu un numéro de
version. Il télécharge lui-même l’image officielle de cette version et restaure
son ancien conteneur si le nouveau s’arrête ; la page affiche alors la raison.
Sous Kubernetes, Swarm ou Podman, la commande à copier reste affichée.

Une version Stable est l’une des versions Test de son numéro. Un collecteur resté
sur un Test plus récent que celui dont vient la Stable du serveur n’est ni
proposé à la mise à jour ni ramené en arrière : la page le dit plus récent.

### Si le bouton Mettre à jour est indisponible

- **La mise à jour depuis le navigateur est désactivée.** Recréez le conteneur
  avec `TWT_STATUS_DOCKER_UPDATES=1` et l’accès à Docker décrit ci-dessus.
- **Le socket n’est pas monté.** Recréez le conteneur en montant le socket
  Docker de l’hôte à l’emplacement `/var/run/docker.sock`.
- **Le socket est monté en lecture seule.** Retirez `readonly` du montage
  ou utilisez `:rw` avec `-v` ou Compose, puis recréez le conteneur.
- **Le socket est inaccessible.** Vérifiez que `docker info` fonctionne sur
  l’hôte Docker. Vérifiez le chemin du socket, puis utilisez son numéro de
  groupe avec `--group-add` ou `group_add` dans Compose pour recréer le conteneur.
- **TWT Status ne retrouve pas son conteneur.** Utilisez le socket du moteur
  Docker qui exécute le conteneur. Sur cet hôte, vérifiez que
  `docker inspect twt-status` le retrouve en indiquant son nom réel. Si le
  problème persiste, utilisez la commande de mise à jour manuelle sur l’hôte.
- **Le répertoire de données exige un montage accessible en écriture.**
  Sauvegardez la base SQLite et `instance.key`, puis déplacez le répertoire
  de données dans un volume Docker ou un montage accessible en écriture.
  Recréez le conteneur avec ce montage au chemin de données configuré
  (`/var/lib/twt-status` par défaut).
- **La configuration Docker est incompatible avec la mise à jour depuis le
  navigateur.** C’est le cas avec les options `--rm`, `--volumes-from` ou
  `--network container:…`. Utilisez votre configuration de déploiement pour
  mettre à jour le conteneur en gardant le montage des données.
- **Swarm gère le conteneur.** Exécutez la commande `docker service update`
  affichée depuis un nœud manager. Renseignez `TWT_STATUS_SWARM_SERVICE` si
  la page ne trouve pas le nom du service.
- **Kubernetes gère le conteneur.** Utilisez `kubectl` ou votre outil de
  déploiement. Pour la commande affichée, renseignez `TWT_STATUS_KUBE_WORKLOAD`
  avec une ressource comme `deployment/twt-status` et utilisez le nom du
  conteneur de cette ressource.
- **Podman gère le conteneur.** Mettez-le à jour avec Podman. Indiquez son nom
  réel dans la commande affichée ou changez l’image dans la configuration qui
  gère le déploiement.

Sauvegardez les données avant une mise à jour avec un orchestrateur ou Podman,
puis reportez la nouvelle image dans la configuration de déploiement.
