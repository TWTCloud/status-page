# Notes de la maquette

Vérifié dans le code de `main` au commit `0d57914`. Les chemins cités partent de la racine du dépôt.

## 1. Ce qui manque au serveur

`/api/v1/` couvre déjà les moniteurs, incidents, maintenances, pages, canaux, collecteurs, membres, rôles, jetons, journal et utilisateurs de la plateforme. Elle accepte une session de navigateur avec jeton CSRF. Voici ce qu’elle ne fait pas.

### Bloquant : sans cela, l’administration React ne démarre pas

| Besoin | Aujourd’hui | À créer |
| --- | --- | --- |
| Savoir qui est connecté, ses organisations, ses droits | `GET /api/v1/account` rend l’e-mail, la langue, le fuseau, l’état de la double vérification. Ni organisations, ni rôle, ni droits, ni « administrateur de la plateforme » | Un « moi » qui rend les organisations avec rôle et liste de `Permission`, plus `platform_admin` et `can_create_organisations` |
| Lister ses organisations | `/api/v1/organisations` ne connaît que `POST` | `GET /api/v1/organisations` |
| Assistant de première configuration | Formulaires HTML sur `/setup` seulement ; `/api/` répond `503 setup_required` | Lire l’étape, envoyer le code, le rôle, le compte, l’organisation, terminer, recommencer ; relier un collecteur ; lire son état |
| Réglages du serveur | Formulaires HTML (`src/admin/platform/`) | Lire et écrire l’adresse, les proxys, Telegram, le relais SMTP et son essai, OpenID Connect, avec la source de chaque valeur (certaines sont en lecture seule) et le refus en cas de modification concurrente |
| Mises à jour | Pages HTML (`src/admin/updates/`) | Lire l’état, vérifier, lancer, suivre les phases, activer la vérification quotidienne, commandes de secours |

### Par écran

**Accueil.** Aucun écran d’accueil n’existe : `/app/o/{organisation}` mène aux moniteurs. Il faut soit un résumé en un appel, soit quatre appels existants. L’état des « Premiers pas » et son masquage n’existent qu’en HTML (`src/admin/monitors/getting_started.rs`).

**Moniteurs.**
- La liste (`Card`, `src/admin/monitors/repo.rs`) ne rend ni la cible, ni le nom du collecteur (`remote_collector` est exclu du JSON), ni la date du dernier changement d’état. Les totaux par état et la liste des étiquettes existent en interne (`Listing`), pas dans la réponse.
- Elle rend 12 vérifications récentes. La maquette en dessine 30.
- **La cause d’une panne n’est visible nulle part.** Le moteur l’enregistre (`heartbeat.msg`, 200 caractères), mais ni l’API (`BeatView`) ni l’interface actuelle ne la montrent. La maquette l’affiche en tête de fiche : c’est la première chose qu’on cherche. Ces textes sont en anglais dans le moteur ; il faudra un code de cause pour les traduire.
- L’essai immédiat ne marche que pour un moniteur déjà enregistré, sur le collecteur du serveur, une fois toutes les 30 s. La maquette respecte cette limite.

**Incidents.**
- « Publier maintenant » à la création demande deux appels (`POST /incidents` puis `/publish`). Si le second échoue, l’incident reste en brouillon : l’écran devra le dire.
- L’aperçu est composé dans le navigateur. Le texte public étant affiché sans mise en forme, il n’a pas besoin du serveur.
- Un gabarit se crée et se modifie, mais ne se supprime pas. La maquette ne propose donc pas de le supprimer.

**Maintenances.** La semaine affichée existe (`GET /api/v1/maintenances/calendar`). L’API ne rend pas les occurrences et les composants qu’une annonce peut viser, ni son aperçu, ni l’historique des annonces : ces écrans n’existent qu’en HTML (`src/admin/maintenance_announcements/`).

**Pages de statut.** Les images (logo, icône) passent seulement par `/app/o/{organisation}/pages/{page}/branding/{type}`. Il faut une route d’API équivalente.

**Collecteurs.**
- La commande unique à coller **existe déjà** dans le moteur (`templates/admin/collectors/pairing.html`). Aucun développement pour la commande elle-même.
- L’API, elle, ne rend que `{id, token}` à l’appairage. La commande complète, l’attente du premier contact (`pairing-status?installation=…`) et les événements récents n’existent qu’en HTML.
- Un collecteur refuse un certificat auto-signé (`src/agent/mod.rs` : autorités publiques, ou `STATUS_PAGE_AGENT_CA_FILE`). Une instance neuve, ouverte par son adresse IP, ne peut donc relier aucun collecteur avant d’avoir une vraie adresse HTTPS. L’écran le dit et mène au réglage.

**Journal.** Une entrée garde le type et le numéro de l’objet (`append_audit`, `src/admin/mod.rs`), pas son nom, sauf dans quelques détails. La maquette affiche « Moniteur modifié « Base de données » » : il faudra enregistrer le nom au moment de l’action, car l’objet peut être supprimé ensuite.

**Comptes et connexion.** Manquent la liste des fournisseurs de connexion disponibles, le départ d’une connexion OpenID Connect ou par proxy, et la liaison d’une identité à un compte. Le reste existe sous `/api/v1/auth/` et `/api/v1/account/`. Le moteur ne permet pas de changer son mot de passe une fois connecté : la maquette renvoie vers « Mot de passe oublié ».

### Logique serveur que la maquette change

1. **Le rôle avant le code.** Le serveur attend le code, puis le rôle (`src/http/setup/`). La maquette demande le rôle d’abord. Le plus simple : garder l’ordre du serveur et retenir le rôle dans le navigateur jusqu’à ce que le code soit accepté. Seule la reprise dans un autre navigateur retrouve alors le rôle après le code.
2. **Compte et organisation en une étape.** Le serveur les enregistre en deux. L’écran enverra deux demandes de suite.
3. **Le collecteur se relie à la quatrième étape.** Aujourd’hui, envoyer l’adresse et le code relie tout de suite. La maquette montre d’abord un récapitulatif, sans rien envoyer.
4. **La double vérification s’active au moment où elle devient nécessaire.** Voir la question 1.

### Contradiction à lever dans la documentation

`docs/design/all-in-one.md` (§ 5 et § 14) refuse « a JavaScript build chain » et choisit une interface rendue par le serveur. Passer à React demande de réviser cette décision, et de dire où se construit l’interface : l’image finale n’a pas besoin de Node, la CI oui.

## 2. Choix de conception

- **Un seul menu**, le même partout. Trois groupes : ce qu’on fait chaque jour, l’organisation, la plateforme. Une entrée absente du rôle disparaît ; une adresse ouverte sans le droit explique pourquoi au lieu de rester blanche.
- **L’accueil dit d’abord si tout va bien**, en une phrase, puis ce qui attend une action. Pas de cartes de chiffres.
- **Bleu pour l’action seulement.** Les courbes et repères sont en encre neutre ; vert, orange et rouge ne servent qu’aux états, toujours avec un mot.
- **Réglages avancés repliés**, avec leur valeur actuelle visible à côté du titre quand elle compte.
- **Une action destructive nomme ce qu’elle touche** et ses conséquences. Quand le moteur la refuserait (rôle attribué, collecteur utilisé, dernier propriétaire), l’écran le dit avant et indique quoi faire.
- **Confirmer son identité** se fait dans une fenêtre, et l’action reprend ensuite toute seule. L’interface actuelle change de page et fait perdre la saisie.
- **Rôles propres à l’organisation** : séparés des quatre rôles fournis, avec un aperçu du menu que verra la personne.
- **Mots unifiés.** L’administration dit « Identifié » et « Surveillance », la page publique « Cause identifiée » et « Sous surveillance ». La maquette garde les mots publics partout.
- **Forme des badges et étiquettes d’état** (choix de William, après comparaison avec 2 px) : rayon 8 px, contour fin, point de couleur, fond transparent, 12,5 px / 500, marge 2 px 8 px. Le repère de version du menu, qui sert de compteur, et les points de couleur ne changent pas. L’aperçu public applique la même forme à l’étiquette des événements par-dessus les vraies feuilles : au code, c’est `.event-tag` dans `web/public-status/status.css` qu’il faudra changer (un point y remplace l’icône).
- **La page publique reste rendue par le serveur.** Un bandeau le rappelle dans « Apparence ». L’aperçu utilise les vraies feuilles de style, avec la seule retouche ci-dessus. En détail, c’est une page HTML statique complétée par un petit script qui lit le JSON public ; `status-page export-shell` l’exporte.
- **Apparence de la page publique** (tranchée par William sur `references/batons.html`), réglable page par page : bâtons pleins (défaut), arrondis ou avec repères aux jours d’incident ; légende sous les bâtons (défaut), liste ou cartes ; thème automatique avec bouton pour le visiteur (défaut), toujours clair ou toujours sombre ; mention affichée ou non. Couleurs d’état contrastées, police Hanken Grotesk, 45 jours au lieu de 90 sur un écran étroit. Les formes propres à chaque état disparaissent : elles reviendront en réglage d’accessibilité, plus tard. **C’est codé** sur la branche `feat/page-publique-apparence` (plan et parité : `docs/plans/2026-12-23-public-page-appearance.md`), et l’aperçu en reprend les feuilles.
- **Mention TWT Cloud** (demande de William), avec un lien vers `https://www.twtcloud.com`. Page publique : « Propulsé par Status Page · TWT Cloud », sans numéro de version, désactivable page par page ; codée avec l’apparence. Administration : « Status Page <version> · Édité par TWT Cloud » en bas de chaque écran, assistant et connexion compris ; ces deux-là s’ouvrent sans compte, la version y est donc visible de tous. Celle-là **reste à coder** : le pied de `templates/admin/base.html` est dans la barre latérale et ne porte que la déconnexion.
- **Tout ce qui n’existe que pour la maquette est en pointillés.**
- **Deux manques de Kumo sont corrigés ici**, à reprendre dans le produit : les entrées du menu n’ont aucun contour au clavier (`theme.css`), et son champ masqué garde des libellés anglais que l’on ne peut pas traduire (`ChampSecret`, dans `composants.tsx`).

## 3. Questions à trancher

1. **Double vérification dès le départ ?** Aujourd’hui, un compte neuf ne peut ni ajouter un collecteur, ni créer un jeton, ni modifier un rôle : le moteur exige un code à usage unique (`src/admin/identity/factors.rs`). On ne l’apprend qu’après l’échec, sur la page « Confirmer votre identité ». Un fournisseur de connexion externe permet aussi de confirmer. La maquette propose de l’activer au moment du besoin, puis reprend l’action. Il faudra alors que le serveur considère l’identité confirmée juste après l’activation : aujourd’hui il redemande un code, et le même code n’est pas accepté deux fois. Autre possibilité : l’ajouter aux « Premiers pas ».
   *Conseil : l’activer au moment du besoin.*
2. **Le code de démarrage dans les journaux.** Il est au milieu d’une ligne JSON. L’assistant montre à quoi elle ressemble, mais une ligne en clair (« Code de démarrage : … ») serait bien plus simple à trouver.
   *Conseil : ajouter cette ligne.*
3. **L’accueil** devient-il la première page après la connexion, à la place de la liste des moniteurs ? *Conseil : oui.*
4. **« Programmés » dans les incidents.** L’interface actuelle y range les annonces de maintenance. La maquette les laisse avec les maintenances. *Conseil : les laisser là.*
5. **Un échec de mise à jour** ne dit pas pourquoi : le conteneur auxiliaire est supprimé à la fin (`AutoRemove`, `src/update_docker.rs`), ses journaux aussi. Faut-il que le serveur garde la raison ? *Conseil : oui.*

## 4. Limites de la maquette

- Une seule organisation a des données. En changer modifie le nom et le rôle affichés.
- Les notes de version de la mise à jour sont un texte d’exemple.
- La langue anglaise n’est pas traduite.
- L’aperçu public n’exécute pas le script du produit : ni détail d’un jour au survol, ni bouton de thème actif. Son historique de 90 jours est inventé.
- Deux choses existent dans le moteur et ne sont pas dessinées : la connexion par un proxy d’authentification, et les réglages du serveur verrouillés par un fichier ou une variable d’environnement.
