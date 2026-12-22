/**
 * Parcours au clavier, avec le Chrome installé, sans interface : `npm run clavier`.
 * Aucune souris : seulement Tab, Entrée, Espace, Échap, les flèches et la saisie.
 */
import { dirname, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { chromium } from "playwright-core";

const base = pathToFileURL(resolve(dirname(fileURLToPath(import.meta.url)), "../maquette.html")).href;
const navigateur = await chromium.launch({ channel: "chrome", args: ["--disable-gpu"] });
const defauts = [];
const verifier = (quoi, vrai, detail = "") => { console.log(`${vrai ? "ok  " : "NON "} ${quoi}${vrai || !detail ? "" : ` : ${detail}`}`); if (!vrai) defauts.push(quoi); };

const ouvrir = async (route, largeur = 1440) => {
  const page = await navigateur.newPage({ viewport: { width: largeur, height: 900 }, locale: "fr-FR", timezoneId: "Europe/Paris", reducedMotion: "reduce" });
  await page.addInitScript(() => {
    const feuille = new CSSStyleSheet();
    feuille.replaceSync("*, *::before, *::after { transition: none !important; }");
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, feuille];
  });
  await page.goto(`${base}#${route}`);
  await page.locator("h1").first().waitFor({ state: "attached" });
  return page;
};
const actif = (page) => page.evaluate(() => { const e = document.activeElement; return (e?.getAttribute("aria-label") || e?.textContent || e?.tagName || "").trim().slice(0, 60); });
const attendre = (page, ms = 350) => page.waitForTimeout(ms);
/** Avance avec Tab jusqu'à l'élément nommé. */
const jusqua = async (page, nom, max = 90) => {
  for (let i = 0; i < max; i += 1) {
    await page.keyboard.press("Tab");
    if ((await actif(page)).startsWith(nom)) return true;
  }
  return false;
};

// 1. Chaque écran : tout élément atteint par Tab est visible et montre qu'il a le focus.
for (const route of ["/", "/moniteurs", "/moniteurs/2", "/moniteurs/nouveau?type=http", "/incidents/41", "/incidents/nouveau", "/maintenances", "/pages/1", "/pages/1/apparence", "/collecteurs/2", "/notifications", "/membres", "/membres/roles/r-support", "/jetons", "/reglages", "/plateforme/utilisateurs", "/plateforme/mises-a-jour?montrer=maj", "/assistant", "/connexion"]) {
  const page = await ouvrir(route);
  const sans = [];
  let premier = null;
  let n = 0;
  for (; n < 120; n += 1) {
    await page.keyboard.press("Tab");
    const e = await page.evaluate(() => {
      const x = document.activeElement;
      if (!x || x === document.body) return null;
      const r = x.getBoundingClientRect();
      // L'anneau est parfois porté par le parent (champ groupé) ou par un pseudo-élément (ligne entière cliquable).
      const ombre = (s) => s.boxShadow.split(/,(?![^(]*\))/).some((o) => !/rgba\([^)]*, 0\)|\/ 0\)|transparent/.test(o) && / 0px 0px 0px [1-9]/.test(o));
      const marque = (y, p) => { const s = getComputedStyle(y, p); return (s.outlineStyle !== "none" && s.outlineWidth !== "0px") || ombre(s); };
      const visible = marque(x) || marque(x, "::after") || (x.parentElement && marque(x.parentElement)) || (x.parentElement?.parentElement && marque(x.parentElement.parentElement)) || x.tagName === "IFRAME";
      x.dataset.vu ??= String(Math.random());
      return { cle: x.dataset.vu, nom: (x.getAttribute("aria-label") || x.textContent || x.getAttribute("name") || x.tagName).trim().slice(0, 40), visible, taille: r.width > 0 && r.height > 0 };
    });
    if (!e) break;
    if (premier === e.cle) break;
    premier ??= e.cle;
    if (!e.visible || !e.taille) sans.push(e.nom);
  }
  verifier(`${route} : ${n} arrêts, focus toujours visible`, sans.length === 0, [...new Set(sans)].join(" | "));
  await page.close();
}

// 2. Aller au contenu, recherche rapide, repli du menu.
{
  const page = await ouvrir("/");
  await page.keyboard.press("Tab");
  verifier("le premier arrêt est « Aller au contenu »", (await actif(page)).startsWith("Aller au contenu"), await actif(page));
  await page.keyboard.press("Enter");
  await page.keyboard.press("Tab");
  verifier("il saute le menu", await page.evaluate(() => document.getElementById("contenu")?.contains(document.activeElement) ?? false), await actif(page));
  await page.keyboard.press("Meta+k");
  await attendre(page);
  await page.keyboard.type("serveur de");
  await attendre(page);
  await page.keyboard.press("Enter");
  await attendre(page);
  verifier("⌘K puis Entrée ouvre le résultat", page.url().endsWith("#/moniteurs/7"), page.url().split("#")[1]);
  await page.keyboard.press("Meta+k");
  await attendre(page);
  await page.keyboard.press("Escape");
  await attendre(page);
  verifier("Échap ferme la recherche", (await page.getByRole("dialog").count()) === 0);
  const largeur = () => page.evaluate(() => Math.round(document.querySelector("nav, aside")?.getBoundingClientRect().width ?? 0));
  const avant = await largeur();
  await page.keyboard.press("Meta+b");
  await attendre(page, 600);
  verifier("⌘B réduit le menu", (await largeur()) < avant, `${avant} px puis ${await largeur()} px`);
  await page.close();
}

// 3. Menu déroulant et fenêtre : le focus entre, reste, puis revient d'où il vient.
{
  const page = await ouvrir("/collecteurs/2");
  await jusqua(page, "Autres actions");
  await page.keyboard.press("Enter");
  await attendre(page);
  verifier("le menu d'actions s'ouvre et prend le focus", await page.evaluate(() => document.activeElement?.closest('[role="menu"]') !== null));
  await page.keyboard.press("End");
  await page.keyboard.press("Enter");
  await attendre(page);
  const dedans = () => page.evaluate(() => document.activeElement?.closest('[role="alertdialog"], [role="dialog"]') !== null);
  verifier("« Supprimer… » ouvre une fenêtre qui prend le focus", await dedans(), await actif(page));
  for (let i = 0; i < 6; i += 1) { await page.keyboard.press("Tab"); await attendre(page, 80); }
  verifier("Tab reste dans la fenêtre", await dedans(), await actif(page));
  await page.keyboard.press("Escape");
  await attendre(page);
  verifier("Échap la ferme et rend le focus au bouton", (await actif(page)).startsWith("Autres actions"), await actif(page));
  await page.close();
}

// 4. L'ordre des composants se change sans glisser-déposer.
{
  const page = await ouvrir("/pages/1");
  const ordre = () => page.evaluate(() => document.getElementById("contenu").innerText.indexOf("Connexion") < document.getElementById("contenu").innerText.indexOf("Site web"));
  const avant = await ordre();
  await jusqua(page, "Monter Connexion");
  await page.keyboard.press("Enter");
  await attendre(page);
  verifier("un composant monte avec son bouton", !avant && (await ordre()));
  await page.close();
}

// 5. L'assistant, d'un bout à l'autre, par les deux chemins.
{
  const page = await ouvrir("/assistant");
  await jusqua(page, "Serveur");
  await page.keyboard.press("Enter");
  await attendre(page);
  await page.getByLabel("Collez le code").focus();
  await page.keyboard.type("exemple");
  await page.keyboard.press("Enter");
  await attendre(page);
  await page.getByLabel("Votre adresse e-mail").focus();
  await page.keyboard.type("admin@example.com");
  await page.keyboard.press("Tab");
  await page.keyboard.type("exemple-de-mot-de-passe");
  await page.getByLabel("Nom de votre organisation").focus();
  await page.keyboard.type("Exemple Services");
  await page.keyboard.press("Enter");
  await attendre(page);
  verifier("assistant serveur : arrivée à la vérification", page.url().includes("/assistant/serveur/verification"), page.url().split("#")[1]);
  await jusqua(page, "Terminer l’installation");
  await page.keyboard.press("Enter");
  await attendre(page, 1900);
  verifier("assistant serveur : terminé", page.url().includes("/assistant/serveur/termine"), page.url().split("#")[1]);
  await page.close();
}
{
  const page = await ouvrir("/assistant");
  await jusqua(page, "Collecteur");
  await page.keyboard.press("Enter");
  await attendre(page);
  await page.getByLabel("Collez le code").focus();
  await page.keyboard.type("exemple");
  await page.keyboard.press("Enter");
  await attendre(page);
  await page.getByLabel("Adresse du serveur").focus();
  await page.keyboard.type("https://status.example.com");
  await page.getByLabel("Code d’appairage").first().focus();
  await page.keyboard.type("exemple");
  await page.keyboard.press("Enter");
  await attendre(page);
  await jusqua(page, "Relier");
  await page.keyboard.press("Enter");
  await attendre(page, 2200);
  verifier("assistant collecteur : relié", page.url().includes("/assistant/collecteur/relie"), page.url().split("#")[1]);
  await page.close();
}

await navigateur.close();
console.log(defauts.length ? `${defauts.length} défaut(s)` : "Aucun défaut.");
process.exitCode = defauts.length ? 1 : 0;
