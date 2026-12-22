/**
 * Captures et contrôles de la maquette, avec le Chrome installé, sans interface.
 *
 *   npm run build && npm run captures              → tous les scénarios, dans .travail/captures/
 *   npm run captures -- --seulement=moniteurs      → ceux dont l'identifiant commence ainsi
 *   npm run captures -- --pages=1                  → un seul onglet par largeur, sur une machine chargée
 *   npm run captures -- --base=http://127.0.0.1:5173/ --sortie=.travail/essai
 *
 * Chaque image est aussi contrôlée : erreur de console, débordement horizontal, bouton sans nom, texte manquant.
 */
import { mkdir, writeFile } from "node:fs/promises";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { chromium } from "playwright-core";
import { SCENARIOS } from "./scenarios.mjs";

const ici = dirname(fileURLToPath(import.meta.url));
const options = Object.fromEntries(process.argv.slice(2).map((a) => a.replace(/^--/, "").split(/=(.*)/s)));
const base = options.base ?? pathToFileURL(resolve(ici, "../maquette.html")).href;
const sortie = resolve(options.sortie ?? join(ici, "../.travail/captures"));
const choisis = SCENARIOS.filter((s) => !options.seulement || options.seulement.split(",").some((x) => s.id.startsWith(x)));

const LARGEURS = { 1440: 900, 390: 844 };
const MODES = { clair: "light", sombre: "dark" };
/** L'heure des données d'exemple : les dates ne bougent pas d'une capture à l'autre. */
const MAINTENANT = new Date("2026-12-22T10:14:00+01:00");

const debordement = () => {
  const zone = document.getElementById("contenu");
  return zone ? zone.scrollHeight - zone.clientHeight : document.documentElement.scrollHeight - window.innerHeight;
};

const sansTransitions = () => {
  const feuille = new CSSStyleSheet();
  feuille.replaceSync("*, *::before, *::after { transition: none !important; }");
  document.adoptedStyleSheets = [...document.adoptedStyleSheets, feuille];
};

const figer = () => {
  for (const animation of document.getAnimations()) {
    if (animation.effect?.getComputedTiming().endTime === Infinity) {
      animation.pause();
      animation.currentTime = 0;
    } else animation.finish();
  }
};

const controler = () => {
  const defauts = [];
  const large = Math.max(document.documentElement.scrollWidth - window.innerWidth, 0);
  if (large > 0) defauts.push(`débordement horizontal de ${large} px`);
  const zone = document.getElementById("contenu");
  if (zone && zone.scrollWidth > zone.clientWidth + 1) defauts.push(`le contenu déborde de ${zone.scrollWidth - zone.clientWidth} px`);
  for (const b of document.querySelectorAll("button, a[href]")) {
    const nom = (b.getAttribute("aria-label") ?? "") + (b.getAttribute("aria-labelledby") ?? "") + b.textContent + [...b.querySelectorAll("img")].map((i) => i.alt).join("");
    if (!nom.trim()) defauts.push(`sans nom : ${b.outerHTML.slice(0, 90)}`);
  }
  if (/\b(undefined|NaN|\[object)/.test(document.body.innerText)) defauts.push("texte manquant (undefined, NaN)");
  if (/[a-zA-Zéèà]'[a-zA-Zéèàê]/.test(document.body.innerText.replace(/'[^'\n]*'/g, ""))) defauts.push(`apostrophe droite : ${document.body.innerText.match(/.{0,20}[a-zé]'[a-zé].{0,20}/i)?.[0]}`);
  if (document.querySelectorAll("h1").length !== 1) defauts.push(`${document.querySelectorAll("h1").length} titres h1`);
  return defauts;
};

async function ouvrir(navigateur, largeur) {
  const contexte = await navigateur.newContext({ viewport: { width: largeur, height: LARGEURS[largeur] }, colorScheme: "light", locale: "fr-FR", timezoneId: "Europe/Paris", reducedMotion: "reduce", ...(largeur === 390 ? { hasTouch: true, isMobile: true, deviceScaleFactor: 2 } : {}) });
  await contexte.addInitScript(sansTransitions);
  const page = await contexte.newPage();
  page.setDefaultTimeout(40000);
  const erreurs = [];
  page.on("pageerror", (e) => erreurs.push(e.message));
  page.on("console", (m) => m.type() === "error" && erreurs.push(m.text()));
  page.on("request", (r) => /^https?:/.test(r.url()) && !r.url().startsWith(base) && erreurs.push(`appel réseau : ${r.url()}`));
  return { page, erreurs, fermer: () => contexte.close() };
}

let visites = 0;

/** Un même onglet sert à plusieurs scénarios : l'adresse change à chaque fois, la page repart donc de zéro. Le thème, lui, change sur place. */
async function capturer({ page, erreurs }, scenario, largeur) {
  const hauteur = LARGEURS[largeur];
  erreurs.length = 0;
  await page.setViewportSize({ width: largeur, height: hauteur });
  await page.emulateMedia({ colorScheme: "light" });
  if (scenario.apres) await page.clock.install({ time: MAINTENANT });
  else await page.clock.setFixedTime(MAINTENANT);
  await page.goto(`${base}?${(visites += 1)}#${scenario.route}`);
  await page.locator("h1").first().waitFor({ state: "attached" });
  await page.evaluate(() => document.fonts.ready);
  if (scenario.gestes) await scenario.gestes(page, largeur);
  if (scenario.apres) await page.clock.runFor(scenario.apres);
  await page.waitForTimeout(300);
  if (!scenario.fenetre) {
    const trop = await page.evaluate(debordement);
    if (trop > 0) await page.setViewportSize({ width: largeur, height: hauteur + trop });
    await page.waitForTimeout(150);
  }
  if (!scenario.survol) await page.mouse.move(0, 0);
  for (const mode of Object.keys(MODES)) {
    await page.emulateMedia({ colorScheme: MODES[mode] });
    await page.waitForFunction((m) => document.documentElement.dataset.mode === m, MODES[mode]);
    await page.waitForTimeout(80);
    await page.evaluate(figer);
    await writeFile(join(sortie, `${scenario.id}--${largeur}-${mode}.png`), await page.screenshot({ scale: "css" }));
  }
  erreurs.push(...(await page.evaluate(controler)));
  await page.evaluate(() => localStorage.clear());
  if (erreurs.length) throw new Error([...new Set(erreurs)].join(" ; "));
}

await mkdir(sortie, { recursive: true });
const navigateur = await chromium.launch({ channel: "chrome", args: ["--disable-gpu"] });
const echecs = [];
let faites = 0;
const LISTES = Object.keys(LARGEURS).map(Number).map((largeur) => ({ largeur, file: choisis.filter((s) => (s.largeurs ?? [1440, 390]).includes(largeur)) }));
try {
  await Promise.all(
    LISTES.flatMap((liste) => Array.from({ length: Number(options.pages ?? 2) }, () => liste)).map(async ({ largeur, file }) => {
      let onglet;
      for (let s = file.shift(); s; s = file.shift()) {
        // Une horloge installée ne se retire pas : ces scénarios ont leur propre onglet.
        const garde = onglet;
        if (s.apres || !onglet) onglet = await ouvrir(navigateur, largeur);
        try {
          await capturer(onglet, s, largeur);
          faites += 2;
        } catch (e) {
          echecs.push(`${s.id} ${largeur} : ${e.message.split("\n").slice(0, 2).join(" ").slice(0, 400)}`);
        }
        if (s.apres) {
          await onglet.fermer();
          onglet = garde;
        }
      }
    }),
  );
} finally {
  await navigateur.close();
}
console.log(`${faites} captures sans défaut, ${echecs.length} à revoir, dans ${sortie}`);
if (echecs.length) {
  console.log(echecs.sort().join("\n"));
  process.exitCode = 1;
}
