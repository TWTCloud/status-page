# Première configuration depuis le navigateur

## Parcours

Sur un volume neuf, `/` et les autres chemins de page redirigent les requêtes
`GET` et `HEAD` vers `/setup` en HTTPS, en direct ou via un proxy. Les chemins
`/setup`, les ressources de l’assistant et `/healthz` restent accessibles à
leur adresse. Les requêtes sous `/api/` reçoivent une réponse JSON `503` avec
le code `setup_required` pendant la configuration.

L’assistant explique où lire le code de démarrage dans les journaux du
conteneur. Il propose le français ou l’anglais d’après `Accept-Language`.
La langue choisie accompagne le parcours et devient la préférence du compte
initial, y compris lors des connexions suivantes.

1. Saisir le code, choisir la langue puis sélectionner **Serveur** ou
   **Collecteur pour un serveur existant**. Pour le collecteur, saisir
   l’adresse HTTPS du serveur et son code d’appairage.
2. Créer le compte administrateur avec une adresse e-mail, un mot de passe
   d’au moins 12 caractères et un fuseau horaire IANA.
3. Nommer la première organisation. Le compte en devient propriétaire.
4. Vérifier le récapitulatif puis appliquer. L’adresse d’accès reprend l’origine
   ouverte dans le navigateur. En passant par le port HTTP avec terminaison
   TLS en amont, **Vérification** propose un champ **Proxys de confiance**
   facultatif, prérempli avec l’adresse IP du pair qui se connecte au serveur,
   en `/32` ou `/128`. L’opérateur peut conserver, modifier ou effacer la
   proposition. Le serveur présente le lien de connexion sur l’adresse
   enregistrée, modifiable ensuite dans **Plateforme → Réglages**. Une fois
   le parcours Serveur terminé, `/` redirige vers `/app`.

Le tableau de bord propose un bloc **Premiers pas** avec les liens vers les
moniteurs, les pages d’état, les réglages SMTP, les canaux Telegram, les
fournisseurs OpenID Connect et les collecteurs de l’organisation. Le dernier
élément se coche dès qu’un collecteur distant est appairé. Le bloc indique
l’état de chaque réglage et se masque une fois les six éléments terminés ou à
la demande de l’administrateur.

## Accès et sécurité

La commande Docker publie le point d’entrée HTTPS sur toutes les interfaces.
L’assistant Serveur et Collecteur est accessible depuis l’adresse IP, le nom
DNS et le port auxquels l’instance est publiée. L’opérateur peut choisir une
publication limitée à `127.0.0.1`. Le serveur génère le certificat auto-signé
dans le volume et conserve sa clé privée en mode `0600`. Les guides expliquent
comment vérifier son empreinte SHA-256 depuis la machine qui ouvre l’assistant.
[Publication des ports Docker](https://docs.docker.com/engine/network/port-publishing/)

Le port HTTP `8787` sert à la vérification de santé et permet d’ouvrir
l’assistant derrière un proxy inverse ou un tunnel qui termine TLS. Sur ce
port, l’assistant accepte un seul en-tête `X-Forwarded-Proto` de valeur
`https`. Le proxy conserve le `Host` public avec son port éventuel et fixe
le protocole de la connexion entrante. Une requête de page en HTTP simple
reçoit un refus qui indique l’adresse HTTPS directe du serveur. L’adresse
de publication Docker ou du proxy peut utiliser un autre port.

Le code aléatoire reprend le principe de [Display Control](https://github.com/TWTCloud/Display-Control/blob/main/docs/installation.fr.md).
Le serveur le génère au démarrage quand l’assistant est disponible, le dépose
en mode `0600` dans le volume et l’affiche dans les journaux. Le code expire,
les tentatives sont limitées sur toute l’instance et une seule session peut
l’échanger. Cette session temporaire est liée à l’origine et à un cookie
`Secure`, `HttpOnly` et `SameSite`, réservé à l’hôte. Le serveur détermine
l’origine à partir du `Host` de la requête. Chaque formulaire d’écriture
exige cette origine et un jeton CSRF lié à la session. Un second navigateur
est refusé pendant une session active. Le serveur borne la durée des
brouillons et élimine le code à la fin du parcours. Pour reprendre après la
perte d’une session ou l’expiration du code, redémarrer le service génère un
nouveau code si le volume reste éligible. Les secrets sont exclus des URL et
du récapitulatif.

La validation finale en SQLite empêche deux créations concurrentes du premier
administrateur. Le compte, les réglages et la marque de fin du parcours sont
commis ensemble. Les réglages sont appliqués par le serveur en cours
d’exécution. La vérification d’origine du formulaire dépend de l’adresse
ouverte et de la session.

## Stockage et compatibilité

Une migration SQLite ajoute les réglages de plateforme et l’état de fin de
l’assistant. Les secrets saisis à l’écran sont chiffrés avec `instance.key` par
le mécanisme de chiffrement existant. Les sauvegardes et restaurations couvrent
ces lignes et vérifient la clé requise pour relire les secrets. Les copies de
la base n’emportent ni le code temporaire ni les brouillons de l’assistant.

La variable de démarrage facultative `STATUS_PAGE_TRUSTED_PROXIES` reçoit
des plages CIDR séparées par des virgules. Elle s’applique dès l’ouverture
de l’assistant et prévaut sur le fichier et la base pour ce réglage. Une
valeur vide définit une liste vide. Dans **Plateforme → Réglages**, sa valeur
est en lecture seule et la source affiche le nom de la variable. Pendant
l’assistant, **Vérification** affiche alors les plages configurées.

Une valeur définie par `settings.json` prévaut sur la valeur en base. L’écran
affiche la source de chaque réglage et désactive la modification d’une valeur
imposée par le fichier. Les réglages `AUTH_*`
existants conservent leur priorité sur la base et leurs règles de compatibilité
avec le fichier. Les secrets définis par fichier ou en base sont masqués.
`listen`, `data_dir` et `secret_key_file` restent réservés au démarrage.

Une base qui contient déjà un compte administrateur ou une instance munie d’un
`settings.json` explicite suit le chemin d’administration existant. La commande
`create-admin` et les vérifications des fichiers existants restent utilisables.
L’image fournit les valeurs opérationnelles par défaut et cesse de monter
implicitement l’exemple avec `https://status.example.com`. Un fichier monté
sur `/etc/status-page/settings.json` conserve son rôle.

## Choix à confirmer

- Décision actée pour l’accès direct ou derrière un proxy. Le code de
  configuration protège l’assistant sur toute adresse publiée. L’accès direct
  utilise le certificat auto-signé et les cookies `Secure` et `__Host-`.
  [Attributs de cookie](https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Headers/Set-Cookie)
- Le parcours crée un compte local. L’activation d’OIDC configure le
  fournisseur avec one-auth. L’administrateur associe ensuite son identité
  depuis son compte, selon les règles de liaison existantes.
- Lorsque l’instance sert exactement une page d’état publique, faut-il
  rediriger `/` vers cette page après la configuration du serveur ?

## Lots et validation

1. Fusionner cette spécification.
2. Introduire les réglages de plateforme en SQLite, leur résolution et leur
   sauvegarde, puis brancher l’écran de réglages et corriger la langue de connexion.
3. Livrer le point d’entrée TLS local, le code et le parcours Askama fr/en.
   Couvrir les étapes, l’expiration, les refus et les rejeux, la compatibilité
   et les opérations concurrentes avec des tests d’intégration.
4. Basculer l’image et Compose sur le démarrage sans fichier. Mettre à jour le
   README et les guides fr/en. Le test d’image configure un volume neuf en HTTP
   sur TLS avec les formulaires réels, puis vérifie la connexion. Les écrans
   sont référencés dans `tools/ui-audit`. Vérifier la navigation au clavier,
   le focus et les noms accessibles, et lier les captures à la dernière PR.
5. Couvrir les parcours Serveur sur une IP et un domaine et Collecteur sur
   une IP depuis HTTPS direct. Vérifier le parcours Serveur derrière un proxy
   sur le port HTTP, le refus du HTTP simple, la proposition et la sauvegarde
   du proxy, la priorité des CIDR définis au lancement et la connexion de
   l’administrateur à l’adresse de configuration. Vérifier les redirections
   des pages en `GET` et `HEAD`, l’accès aux ressources et à `/healthz`, la
   réponse JSON de l’API pendant la configuration et la redirection de `/`
   vers `/app` après la configuration du serveur. Vérifier les refus d’un
   formulaire d’une autre origine ou d’une deuxième session, l’expiration
   du code et la limitation des essais. Comparer les écrans modifiés à
   1440 et 390 px en clair et sombre avec `tools/ui-audit`.

Chaque lot passe par une PR et les contrôles GitHub pertinents sur sa tête.
La qualification inclut `cargo fmt --all --check`,
`cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked`,
les tests d’image et le job visuel avec un périmètre déclaré pour les écrans
touchés. Le parcours est aussi vérifié avec l’image `main` publiée.
