/**
 * Un scénario par écran, menu, fenêtre ou section dépliée.
 * `fenetre` : garde la taille de l'écran (menus et fenêtres). `apres` : avance l'horloge de la maquette.
 */
const bouton = (page, nom, exact = false) => page.getByRole("button", { name: nom, exact }).first();
const clic = (nom, exact) => async (page) => bouton(page, nom, exact).click();
const choix = async (page, nom) => page.getByRole("menuitem", { name: nom }).first().click();
/** Ouvre un menu d'actions, puis y choisit une entrée. */
const menu = (nom, entree) => async (page) => { await bouton(page, nom).click(); await choix(page, entree); };
/** Déplie toutes les sections fermées du contenu. */
const deplier = async (page) => {
  const fermes = page.locator('#contenu button[aria-expanded="false"]:not([aria-haspopup]):not([role="combobox"])');
  for (let n = await fermes.count(); n > 0; n = await fermes.count()) {
    await fermes.first().click();
    await page.waitForTimeout(60);
    if ((await fermes.count()) >= n) break;
  }
};
const suite = (...gestes) => async (page, largeur) => { for (const g of gestes) { await g(page, largeur); await page.waitForTimeout(120); } };
const saisir = (champ, texte) => async (page) => page.getByLabel(champ, { exact: false }).first().fill(texte);
/** La fenêtre « Confirmez votre identité », remplie. */
const identite = async (page) => {
  await page.waitForTimeout(350);
  await page.getByRole("dialog").getByLabel("Mot de passe").first().fill("exemple");
  await page.getByRole("dialog").getByLabel("Code de votre application").fill("123456");
  await page.getByRole("dialog").getByRole("button", { name: "Confirmer", exact: true }).last().click();
  await page.waitForTimeout(500);
};
const appairer = suite(saisir("Nom", "Entrepôt"), clic("Obtenir la commande"), identite);

export const SCENARIOS = [
  /* Accueil et menu */
  { id: "accueil", route: "/" },
  { id: "accueil-vide", route: "/?montrer=vide" },
  { id: "accueil-panne", route: "/?montrer=panne,collecteur,maj" },
  { id: "accueil-chargement", route: "/?montrer=chargement" },
  { id: "accueil-echec", route: "/?montrer=echec" },
  { id: "accueil-lecteur", route: "/?montrer=lecteur" },
  { id: "accueil-editeur", route: "/?montrer=editeur" },
  { id: "accueil-administrateur", route: "/?montrer=administrateur" },
  { id: "menu-reduit", route: "/?menu=reduit", largeurs: [1440] },
  { id: "menu-reduit-panne", route: "/moniteurs?menu=reduit&montrer=panne,maj", largeurs: [1440], fenetre: true },
  { id: "menu-mobile", route: "/", largeurs: [390], fenetre: true, gestes: clic("Ouvrir le menu") },
  { id: "menu-mobile-lecteur", route: "/?montrer=lecteur", largeurs: [390], fenetre: true, gestes: clic("Ouvrir le menu") },
  { id: "menu-organisation", route: "/", largeurs: [1440], fenetre: true, gestes: clic("Changer d’organisation") },
  { id: "menu-compte", route: "/", fenetre: true, gestes: clic("Mon compte") },
  { id: "menu-aide", route: "/", fenetre: true, gestes: clic("Aide", true) },
  { id: "menu-maquette", route: "/", fenetre: true, gestes: clic("Maquette :") },
  { id: "recherche", route: "/", fenetre: true, gestes: async (page) => { await page.keyboard.press("Meta+k"); await page.waitForTimeout(200); } },
  { id: "recherche-saisie", route: "/", fenetre: true, gestes: async (page) => { await page.keyboard.press("Meta+k"); await page.waitForTimeout(200); await page.keyboard.type("conn"); } },
  { id: "aide-comprendre", route: "/", fenetre: true, gestes: menu("Aide", "Comprendre") },
  { id: "aide-raccourcis", route: "/", fenetre: true, gestes: menu("Aide", "Raccourcis") },
  { id: "introuvable", route: "/nulle-part" },

  /* Moniteurs */
  { id: "moniteurs", route: "/moniteurs" },
  { id: "moniteurs-vide", route: "/moniteurs?montrer=vide" },
  { id: "moniteurs-panne", route: "/moniteurs?montrer=panne,collecteur" },
  { id: "moniteurs-chargement", route: "/moniteurs?montrer=chargement" },
  { id: "moniteurs-echec", route: "/moniteurs?montrer=echec" },
  { id: "moniteurs-lecteur", route: "/moniteurs?montrer=lecteur" },
  { id: "moniteurs-filtre", route: "/moniteurs", fenetre: true, gestes: async (page) => page.getByRole("textbox").first().fill("zzz") },
  { id: "moniteurs-actions", route: "/moniteurs", fenetre: true, gestes: clic("Actions pour") },
  { id: "moniteur-fiche", route: "/moniteurs/2" },
  { id: "moniteur-panne", route: "/moniteurs/3?montrer=panne" },
  { id: "moniteur-collecteur-perdu", route: "/moniteurs/9?montrer=collecteur" },
  { id: "moniteur-pause", route: "/moniteurs/12" },
  { id: "moniteur-lecteur", route: "/moniteurs/2?montrer=lecteur" },
  { id: "moniteur-verifications", route: "/moniteurs/11/verifications" },
  { id: "moniteur-reglages", route: "/moniteurs/4/reglages" },
  { id: "moniteur-reglages-deplies", route: "/moniteurs/4/reglages", gestes: deplier },
  { id: "moniteur-push", route: "/moniteurs/10" },
  { id: "moniteur-groupe", route: "/moniteurs/1" },
  { id: "moniteur-menu", route: "/moniteurs/2", fenetre: true, gestes: clic("Autres actions") },
  { id: "moniteur-supprimer", route: "/moniteurs/2", fenetre: true, gestes: menu("Autres actions", "Supprimer") },
  { id: "moniteur-nouveau", route: "/moniteurs/nouveau" },
  { id: "moniteur-nouveau-tous", route: "/moniteurs/nouveau", gestes: deplier },
  ...["http", "keyword", "json-query", "dns", "port", "ping", "websocket-upgrade", "push", "group", "postgres"].map((t) => ({ id: `moniteur-nouveau-${t}`, route: `/moniteurs/nouveau?type=${t}` })),
  { id: "moniteur-nouveau-erreurs", route: "/moniteurs/nouveau?type=http", gestes: clic("Ajouter", true) },
  { id: "moniteur-nouveau-avance", route: "/moniteurs/nouveau?type=http", gestes: deplier },

  /* Incidents */
  { id: "incidents", route: "/incidents" },
  { id: "incidents-vide", route: "/incidents?montrer=vide" },
  { id: "incidents-brouillons", route: "/incidents?vue=brouillons&montrer=panne" },
  { id: "incidents-resolus", route: "/incidents?vue=resolus" },
  { id: "incidents-lecteur", route: "/incidents?montrer=lecteur" },
  { id: "incident-fiche", route: "/incidents/41" },
  { id: "incident-automatique", route: "/incidents/42?montrer=panne" },
  { id: "incident-resolu", route: "/incidents/38" },
  { id: "incident-resoudre", route: "/incidents/41", fenetre: true, gestes: clic("Résoudre") },
  { id: "incident-modifier", route: "/incidents/41", fenetre: true, gestes: clic("Modifier", true) },
  { id: "incident-publier", route: "/incidents/42?montrer=panne", fenetre: true, gestes: clic("Publier", true) },
  { id: "incident-nouveau", route: "/incidents/nouveau?moniteur=3&gabarit=1" },
  { id: "incident-nouveau-erreurs", route: "/incidents/nouveau", gestes: clic("Publier maintenant") },
  { id: "incident-nouveau-page-brouillon", route: "/incidents/nouveau?moniteur=7" },
  { id: "gabarits", route: "/incidents/gabarits" },
  { id: "gabarit-creer", route: "/incidents/gabarits", fenetre: true, gestes: clic("Créer un gabarit") },

  /* Maintenances */
  { id: "maintenances", route: "/maintenances" },
  { id: "maintenances-vide", route: "/maintenances?montrer=vide" },
  { id: "maintenances-lecteur", route: "/maintenances?montrer=lecteur" },
  { id: "maintenance-immediate", route: "/maintenances", fenetre: true, gestes: clic("Commencer maintenant") },
  { id: "maintenance-supprimer", route: "/maintenances", fenetre: true, gestes: menu("Actions pour", "Supprimer") },
  { id: "maintenance-nouvelle", route: "/maintenances/nouvelle" },
  { id: "maintenance-nouvelle-erreurs", route: "/maintenances/nouvelle", gestes: suite(clic("Planifier", true), deplier) },
  { id: "maintenance-fiche", route: "/maintenances/2" },
  { id: "maintenance-annonce", route: "/maintenances/1/annonce" },

  /* Pages de statut */
  { id: "pages", route: "/pages" },
  { id: "pages-vide", route: "/pages?montrer=vide" },
  { id: "pages-lecteur", route: "/pages?montrer=lecteur" },
  { id: "page-composants", route: "/pages/1" },
  { id: "page-composants-lecteur", route: "/pages/1?montrer=lecteur" },
  { id: "page-composant-modifier", route: "/pages/1", fenetre: true, gestes: menu("Actions pour E-mails", "Modifier") },
  { id: "page-composant-ajouter", route: "/pages/1", fenetre: true, gestes: clic("Ajouter") },
  { id: "page-brouillon", route: "/pages/2" },
  { id: "page-apparence", route: "/pages/1/apparence" },
  { id: "page-apparence-sombre-telephone", route: "/pages/1/apparence", largeurs: [1440], gestes: async (page) => { await page.getByRole("tab", { name: "Téléphone" }).first().click(); await page.getByRole("tab", { name: "Sombre" }).first().click(); } },
  { id: "page-reglages", route: "/pages/1/reglages" },
  { id: "page-publique", route: "/apercu/1", fenetre: true },
  { id: "page-nouvelle", route: "/pages/nouvelle" },

  /* Collecteurs */
  { id: "collecteurs", route: "/collecteurs" },
  { id: "collecteurs-hors-ligne", route: "/collecteurs?montrer=collecteur" },
  { id: "collecteurs-vide", route: "/collecteurs?montrer=vide" },
  { id: "collecteurs-lecteur", route: "/collecteurs?montrer=lecteur" },
  { id: "collecteur-fiche", route: "/collecteurs/2" },
  { id: "collecteur-hors-ligne", route: "/collecteurs/3?montrer=collecteur" },
  { id: "collecteur-menu", route: "/collecteurs/2", fenetre: true, gestes: clic("Autres actions") },
  { id: "collecteur-supprimer", route: "/collecteurs/2", fenetre: true, gestes: menu("Autres actions", "Supprimer") },
  { id: "collecteur-couper", route: "/collecteurs/2", fenetre: true, gestes: menu("Autres actions", "Couper") },
  { id: "collecteur-nouveau", route: "/collecteurs/nouveau" },
  { id: "collecteur-nouveau-sans-adresse", route: "/collecteurs/nouveau?montrer=sans-adresse" },
  { id: "collecteur-identite", route: "/collecteurs/nouveau", fenetre: true, gestes: suite(saisir("Nom", "Entrepôt"), clic("Obtenir la commande")) },
  { id: "collecteur-appairage", route: "/collecteurs/nouveau", gestes: appairer },
  { id: "collecteur-appairage-deplie", route: "/collecteurs/nouveau", gestes: suite(appairer, deplier) },
  { id: "collecteur-relie", route: "/collecteurs/nouveau", gestes: suite(appairer, async (page) => page.waitForSelector("text=est relié", { timeout: 15000 })) },
  { id: "collecteur-sans-commande", route: "/collecteurs/3/appairage" },

  /* Notifications */
  { id: "notifications", route: "/notifications" },
  { id: "notifications-vide", route: "/notifications?montrer=vide" },
  { id: "notifications-lecteur", route: "/notifications?montrer=lecteur" },
  { id: "notification-types", route: "/notifications/nouveau" },
  ...["email", "ntfy", "telegram"].map((t) => ({ id: `notification-${t}`, route: `/notifications/nouveau?type=${t}` })),
  { id: "notification-email-sans-relais", route: "/notifications/nouveau?type=email&montrer=vide" },
  { id: "notification-erreurs", route: "/notifications/nouveau?type=ntfy", gestes: clic("Ajouter le canal") },
  { id: "notification-fiche", route: "/notifications/2" },
  { id: "notification-supprimer", route: "/notifications/1", fenetre: true, gestes: clic("Supprimer") },

  /* Membres et rôles */
  { id: "membres", route: "/membres" },
  { id: "membres-vide", route: "/membres?montrer=vide" },
  { id: "membres-administrateur", route: "/membres?montrer=administrateur" },
  { id: "membres-sans-droit", route: "/membres?montrer=lecteur" },
  { id: "membre-inviter", route: "/membres", fenetre: true, gestes: clic("Inviter quelqu’un") },
  { id: "membre-retirer", route: "/membres", fenetre: true, gestes: clic("Retirer support") },
  { id: "roles", route: "/membres/roles" },
  { id: "roles-vide", route: "/membres/roles?montrer=vide" },
  { id: "role-fiche", route: "/membres/roles/r-exploitation" },
  { id: "role-nouveau", route: "/membres/roles/nouveau" },
  { id: "role-dupliquer", route: "/membres/roles/nouveau?depuis=editor" },
  { id: "role-supprimer", route: "/membres/roles", fenetre: true, gestes: menu("Actions pour le rôle Support", "Supprimer") },

  /* Jetons, journal, réglages, organisations, compte */
  { id: "jetons", route: "/jetons" },
  { id: "jetons-vide", route: "/jetons?montrer=vide" },
  { id: "jeton-creer", route: "/jetons?nouveau=push&moniteur=10", fenetre: true },
  { id: "jeton-secret", route: "/jetons", fenetre: true, gestes: suite(clic("Créer un jeton"), async (page) => page.getByRole("dialog").getByLabel("Nom").fill("Essai"), async (page) => page.getByRole("dialog").getByRole("button", { name: "Créer le jeton" }).click(), identite) },
  { id: "jeton-revoquer", route: "/jetons", fenetre: true, gestes: clic("Révoquer Rapport") },
  { id: "journal", route: "/journal" },
  { id: "journal-deplie", route: "/journal", gestes: clic("Voir le changement") },
  { id: "reglages", route: "/reglages" },
  { id: "reglages-deplies", route: "/reglages", gestes: deplier },
  { id: "reglages-supprimer", route: "/reglages", fenetre: true, gestes: clic("Supprimer") },
  { id: "organisations", route: "/organisations" },
  { id: "organisations-lecteur", route: "/organisations?montrer=lecteur" },
  { id: "organisation-nouvelle", route: "/organisations/nouvelle", gestes: saisir("Nom", "Équipe réseau") },
  { id: "compte", route: "/compte" },
  { id: "compte-vide", route: "/compte?montrer=vide" },
  { id: "compte-fuseau", route: "/compte", fenetre: true, gestes: async (page) => page.getByRole("combobox").last().click() },
  { id: "compte-activer", route: "/compte?montrer=vide", fenetre: true, gestes: suite(clic("Activer"), async (page) => page.getByRole("dialog").getByLabel("Mot de passe").first().fill("exemple"), clic("Continuer")) },
  { id: "compte-codes-secours", route: "/compte?montrer=vide", fenetre: true, gestes: suite(clic("Activer"), async (page) => page.getByRole("dialog").getByLabel("Mot de passe").first().fill("exemple"), clic("Continuer"), async (page) => page.getByRole("dialog").getByLabel("Code affiché").fill("123456"), async (page) => page.getByRole("dialog").getByRole("button", { name: "Activer" }).last().click()) },

  /* Plateforme */
  { id: "plateforme-utilisateurs", route: "/plateforme/utilisateurs" },
  { id: "plateforme-utilisateur-droits", route: "/plateforme/utilisateurs", fenetre: true, gestes: menu("Actions pour exploitation", "Droits") },
  { id: "plateforme-utilisateur-desactiver", route: "/plateforme/utilisateurs", fenetre: true, gestes: menu("Actions pour support", "Désactiver") },
  { id: "plateforme-inviter", route: "/plateforme/utilisateurs", fenetre: true, gestes: clic("Inviter sur la plateforme") },
  { id: "plateforme-refusee", route: "/plateforme/utilisateurs?montrer=administrateur" },
  { id: "plateforme-collecteurs", route: "/plateforme/collecteurs" },
  { id: "plateforme-collecteur", route: "/plateforme/collecteurs/4" },
  { id: "plateforme-collecteur-nouveau", route: "/plateforme/collecteurs/nouveau" },
  { id: "plateforme-adresse", route: "/plateforme/reglages" },
  { id: "plateforme-adresse-depliee", route: "/plateforme/reglages", gestes: deplier },
  { id: "plateforme-emails", route: "/plateforme/reglages/e-mails" },
  { id: "plateforme-emails-vide", route: "/plateforme/reglages/e-mails?montrer=vide" },
  { id: "plateforme-connexion", route: "/plateforme/reglages/connexion", gestes: deplier },
  { id: "maj-a-jour", route: "/plateforme/mises-a-jour" },
  { id: "maj-disponible", route: "/plateforme/mises-a-jour?montrer=maj", gestes: deplier },
  { id: "maj-confirmer", route: "/plateforme/mises-a-jour?montrer=maj", fenetre: true, gestes: clic("Mettre à jour", true) },
  { id: "maj-en-cours", route: "/plateforme/mises-a-jour?montrer=maj", gestes: async (page) => { await bouton(page, "Mettre à jour", true).click(); await page.getByRole("alertdialog").getByRole("button", { name: "Mettre à jour" }).click(); await page.waitForTimeout(1600); } },
  { id: "maj-terminee", route: "/plateforme/mises-a-jour?montrer=maj", gestes: async (page) => { await bouton(page, "Mettre à jour", true).click(); await page.getByRole("alertdialog").getByRole("button", { name: "Mettre à jour" }).click(); await page.waitForSelector("text=Status Page est à jour", { timeout: 20000 }); } },
  { id: "maj-annulee", route: "/plateforme/mises-a-jour?montrer=maj-echec" },
  { id: "maj-bloquee", route: "/plateforme/mises-a-jour?montrer=maj-bloquee" },

  /* Assistant et connexion */
  { id: "assistant-role", route: "/assistant" },
  { id: "assistant-code", route: "/assistant/serveur/code" },
  { id: "assistant-code-refuse", route: "/assistant/serveur/code?montrer=code-refuse" },
  { id: "assistant-code-expire", route: "/assistant/serveur/code?montrer=code-expire" },
  { id: "assistant-trop-essais", route: "/assistant/serveur/code?montrer=trop-essais" },
  { id: "assistant-ailleurs", route: "/assistant/serveur/code?montrer=autre-navigateur" },
  { id: "assistant-sans-https", route: "/assistant?montrer=sans-https", gestes: deplier },
  { id: "assistant-compte", route: "/assistant/serveur/compte" },
  { id: "assistant-compte-erreurs", route: "/assistant/serveur/compte", gestes: suite(clic("Continuer"), deplier) },
  { id: "assistant-verification", route: "/assistant/serveur/verification" },
  { id: "assistant-verification-proxy", route: "/assistant/serveur/verification?montrer=proxy" },
  { id: "assistant-recommencer", route: "/assistant/serveur/verification", fenetre: true, gestes: clic("Recommencer depuis") },
  { id: "assistant-termine", route: "/assistant/serveur/termine" },
  { id: "assistant-collecteur-code", route: "/assistant/collecteur/code" },
  { id: "assistant-collecteur-serveur", route: "/assistant/collecteur/liaison" },
  { id: "assistant-collecteur-verification", route: "/assistant/collecteur/verification" },
  { id: "assistant-collecteur-injoignable", route: "/assistant/collecteur/verification?montrer=serveur-injoignable", gestes: async (page) => { await bouton(page, "Relier", true).click(); await page.waitForSelector("text=ne répond pas en HTTPS"); } },
  { id: "assistant-collecteur-refuse", route: "/assistant/collecteur/verification?montrer=appairage-refuse", gestes: async (page) => { await bouton(page, "Relier", true).click(); await page.waitForSelector("text=a refusé ce code"); } },
  { id: "assistant-collecteur-attente", route: "/assistant/collecteur/relie" },
  { id: "assistant-collecteur-relie", route: "/assistant/collecteur/relie", gestes: async (page) => page.waitForSelector("text=Ce collecteur est relié", { timeout: 8000 }) },
  { id: "assistant-maquette", route: "/assistant", fenetre: true, gestes: clic("Maquette") },
  { id: "connexion", route: "/connexion" },
  { id: "connexion-refusee", route: "/connexion?montrer=mdp-refuse" },
  { id: "connexion-entreprise", route: "/connexion?montrer=entreprise" },
  { id: "connexion-code", route: "/connexion/code" },
  { id: "connexion-e-mail", route: "/connexion/e-mail" },
  { id: "connexion-oubli", route: "/connexion/oubli", gestes: suite(saisir("Adresse e-mail", "admin@example.com"), clic("Envoyer le code")) },
  { id: "connexion-invitation", route: "/connexion/invitation" },
];
