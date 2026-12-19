# Première configuration depuis le navigateur

## Parcours

Sur un volume neuf, l’administration ouvre `/setup`. La page explique où lire
le code de démarrage dans les journaux du conteneur. Elle propose le français
ou l’anglais d’après `Accept-Language`. La langue choisie accompagne le parcours
et devient la préférence du compte initial, y compris lors des connexions suivantes.

1. Saisir le code et choisir la langue.
2. Vérifier l’adresse publique préremplie avec l’origine du navigateur. Les
   champs d’adresse et de proxys expliquent le format des CIDR, la provenance
   de l’adresse du pair TCP et les en-têtes attendus d’un proxy de confiance.
3. Créer le compte administrateur avec une adresse e-mail, un mot de passe
   d’au moins 15 caractères et un fuseau horaire IANA.
4. Nommer la première organisation. Le compte en devient propriétaire.
5. Configurer au choix le relais SMTP avec un envoi de test, un canal Telegram,
   un fournisseur OIDC, un premier moniteur HTTP et une première page publique.
   Le formulaire OIDC indique l’URL de rappel. L’utilisateur choisit de publier
   la page initiale dans cette étape.
6. Vérifier le récapitulatif sans affichage des secrets et appliquer. Le serveur
   enregistre les données et présente le lien de connexion sur l’origine retenue.

Le lien vers les réglages de la plateforme est visible des administrateurs de
plateforme. Ils peuvent y modifier l’adresse, les proxys, le relais et le
fournisseur OIDC. Le compte, l’organisation, les canaux, les moniteurs et les
pages restent modifiables depuis leurs écrans habituels.

## Accès et sécurité

La commande Docker publie le point d’entrée HTTPS local sur
`https://127.0.0.1:8787`. Le serveur génère le certificat auto-signé dans le
volume et conserve sa clé privée en mode `0600`. Le guide explique comment
reconnaître le certificat avant d’accepter l’exception du navigateur. Les
cookies d’authentification existants restent `Secure`, `HttpOnly` et réservés
à l’hôte. Le port HTTP interne existant reste disponible pour la vérification
de santé et les déploiements qui terminent TLS en amont. L’assistant n’accepte
de formulaires que sur le point d’entrée TLS et sur l’origine loopback exacte.
La publication loopback lie le port à l’hôte Docker, selon la configuration
réseau du moteur. [Documentation Docker](https://docs.docker.com/engine/network/port-publishing/)

Le code aléatoire reprend le principe de [Display Control](https://github.com/TWTCloud/Display-Control/blob/main/docs/installation.fr.md).
Le serveur le génère au démarrage quand l’assistant est disponible, le dépose
en mode `0600` dans le volume et l’affiche dans les journaux. Le code expire,
les tentatives sont limitées sur toute l’instance et une seule session peut
l’échanger. Cette session temporaire est liée à l’origine et à un cookie
`Secure`, `HttpOnly` et `SameSite`. Chaque formulaire d’écriture exige
l’origine attendue et un jeton CSRF lié à la session. Le serveur borne la durée
des brouillons et élimine le code à la fin du parcours. Un redémarrage génère
un nouveau code si le volume reste éligible. Les secrets ne figurent ni dans
les URL ni dans le récapitulatif.

La validation finale en SQLite empêche deux créations concurrentes du premier
administrateur. Le compte, les réglages et la marque de fin du parcours sont
commis ensemble. Les données facultatives réutilisent les validateurs et les
dépôts des écrans d’administration. Les réglages sont appliqués par le serveur
en cours d’exécution. L’adresse publique configurée et les proxys de confiance
ne peuvent pas élargir l’origine autorisée du formulaire de démarrage.

## Stockage et compatibilité

Une migration SQLite ajoute les réglages de plateforme et l’état de fin de
l’assistant. Les secrets saisis à l’écran sont chiffrés avec `instance.key` par
le mécanisme de chiffrement existant. Les sauvegardes et restaurations couvrent
ces lignes et vérifient la clé requise pour relire les secrets. Les copies de
la base n’emportent ni le code temporaire ni les brouillons de l’assistant.

Pour chaque réglage, une valeur définie par `settings.json` prévaut sur la
valeur en base. L’écran affiche la source de chaque réglage et désactive la
modification d’une valeur imposée par le fichier. Les réglages `AUTH_*`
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

- Accès local par certificat auto-signé, avec le même chemin que l’usage sans
  proxy. Cette option conserve les règles `Secure` et `__Host-` quelle que soit
  l’adresse à laquelle un conteneur est publié. [Attributs de cookie](https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Headers/Set-Cookie)
- Le moniteur de démarrage propose un contrôle HTTP avec les paramètres
  habituels. La page publique reste facultative et sa publication est explicite.
  Les écrans d’administration donnent accès aux options avancées.
- Le parcours crée un compte local. L’activation d’OIDC configure le
  fournisseur avec one-auth. L’administrateur associe ensuite son identité
  depuis son compte, selon les règles de liaison existantes.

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

Chaque lot passe par une PR et les contrôles GitHub pertinents sur sa tête.
La qualification inclut `cargo fmt --all --check`,
`cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked`,
les tests d’image et le job visuel avec un périmètre déclaré pour les écrans
touchés. Le parcours est aussi vérifié avec l’image `main` publiée.
