# Maquette de l’administration en React

Maquette cliquable de la future administration de Status Page : React, Tailwind et [Kumo](https://github.com/cloudflare/kumo). Le moteur Rust n’est pas touché. Toutes les données sont fictives et rien ne sort du navigateur.

**Ouvrir `maquette.html`** dans un navigateur suffit : c’est un fichier autonome.

La page de statut publique n’est pas concernée par React. La maquette en montre un aperçu composé avec les vraies feuilles de style de `web/public-status/`.

## Se déplacer

- Chaque écran a son adresse : `maquette.html#/moniteurs/3`, `#/plateforme/mises-a-jour`, `#/assistant`…
- Le menu « Maquette », en pointillés dans le pied de page, change la situation montrée : instance neuve, panne, mise à jour, rôle de la personne connectée.
- Les situations se mettent aussi dans l’adresse et se cumulent : `#/?montrer=panne,collecteur`. La liste est dans `src/maquette/magasin.ts` (`SITUATIONS`, `SITUATIONS_ENTREE`).
- `?mode=clair` ou `?mode=sombre` impose un thème, `?menu=reduit` réduit le menu.

Recharger la page rétablit les données d’exemple.

## Reconstruire

```bash
npm ci
npm run build      # vérifie les types et écrit maquette.html
npm run captures   # rejoue tous les scénarios, dans .travail/captures/
```

Les captures utilisent le Google Chrome installé, sans interface. Chaque scénario de `captures/scenarios.mjs` est pris à 1440 px et 390 px, en clair et en sombre, et contrôlé : erreurs de console, appels réseau, débordement horizontal, boutons sans nom. `npm run clavier` rejoue les parcours au clavier.

Ce qui manque au serveur pour brancher ces écrans, les choix de conception et les questions ouvertes sont dans [`NOTES.md`](NOTES.md).

Polices : Hanken Grotesk vient de `web/fonts/`, JetBrains Mono est copiée ici avec sa licence (OFL).
