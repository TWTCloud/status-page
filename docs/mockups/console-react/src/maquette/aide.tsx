import { Banner, Input, LayerDialog } from "@cloudflare/kumo";
import { useState } from "react";
import { Copiable, CopierTexte, Fenetre, Touche, erreur, ChampSecret } from "./composants.tsx";
import { modifier, useMaquette } from "./magasin.ts";
import { useRoute } from "./route.ts";

const MOTS = [
  ["Moniteur", "Une vérification répétée : un site répond, une machine est joignable, un certificat n’expire pas bientôt."],
  ["Collecteur", "La machine qui fait les vérifications. Le serveur en a déjà un. Ajoutez-en un ailleurs pour surveiller un réseau privé."],
  ["Notification", "Le message envoyé à votre équipe quand un moniteur tombe en panne, puis quand il revient."],
  ["Page de statut", "La page que vous montrez à vos utilisateurs. Vous choisissez ce qui y figure, et sous quel nom."],
  ["Incident", "Ce que vous écrivez sur la page de statut pour expliquer une panne et son avancement."],
] as const;

export function AidePremiersPas({ ouvert, fermer }: { ouvert: boolean; fermer: () => void }) {
  return (
    <Fenetre ouvert={ouvert} fermer={fermer} titre="Comprendre Status Page" texte="Cinq mots suffisent.">
      <dl className="m-0 flex flex-col gap-4 text-base">
        {MOTS.map(([mot, sens]) => (
          <div key={mot}>
            <dt className="font-medium text-kumo-default">{mot}</dt>
            <dd className="m-0 mt-0.5 text-pretty text-kumo-subtle">{sens}</dd>
          </div>
        ))}
      </dl>
    </Fenetre>
  );
}

const RACCOURCIS = [["Recherche rapide", ["⌘", "K"]], ["Réduire ou ouvrir le menu", ["⌘", "B"]], ["Fermer une fenêtre", ["Échap"]]] as const;

export function AideRaccourcis({ ouvert, fermer }: { ouvert: boolean; fermer: () => void }) {
  return (
    <Fenetre ouvert={ouvert} fermer={fermer} titre="Raccourcis clavier" texte="Sous Windows et Linux, Ctrl remplace ⌘.">
      <ul className="m-0 list-none p-0 text-base">
        {RACCOURCIS.map(([quoi, touches]) => (
          <li key={quoi} className="flex items-center justify-between gap-4 border-t border-kumo-hairline py-2.5 first:border-t-0">
            {quoi}
            <span className="flex gap-1">{touches.map((t) => <Touche key={t}>{t}</Touche>)}</span>
          </li>
        ))}
      </ul>
    </Fenetre>
  );
}

const SIX = /^\d{6}$/;
const net = (code: string) => code.replaceAll(" ", "");
const AIDE_CODE = "Six chiffres. Un code change toutes les 30 secondes.";
export const CODES_SECOURS = ["7Q2M-4XKD-91PA", "B8RT-0WNE-5HJC", "3LVF-8YGS-26UD", "K1ZP-6AQM-0TRX", "9DWH-2CNB-7EJF", "5SGY-3PLK-8VMA", "X4UE-7RTQ-1ZWD", "0HNC-9FJB-6KSG"];

export const avertissementMaquette = <Banner variant="secondary" size="sm" description="Maquette : un texte et six chiffres quelconques conviennent." />;

/**
 * Demandée avant les actions sensibles, puis plus pendant cinq minutes. L'action reprend ensuite toute seule.
 * Un compte sans vérification en deux étapes la met en place ici : le moteur refuserait l'action sans elle.
 */
export function FenetreIdentite() {
  const { apresIdentite, deuxFacteurs, enrolement } = useMaquette();
  const { chemin } = useRoute();
  const [etape, setEtape] = useState<"mdp" | "cle" | "secours">("mdp");
  const [mdp, setMdp] = useState("");
  const [code, setCode] = useState("");
  const [essaye, setEssaye] = useState(false);
  const enrole = !deuxFacteurs || enrolement || etape === "secours";
  const demandeCode = etape === "cle" || (etape === "mdp" && deuxFacteurs);
  const vider = () => { setMdp(""); setCode(""); setEssaye(false); setEtape("mdp"); };
  const terminer = () => {
    const suite = apresIdentite;
    vider();
    modifier({ identiteConfirmee: true, enrolement: false, apresIdentite: null });
    // La fenêtre se ferme d'abord : deux fenêtres superposées se voleraient le clavier.
    window.setTimeout(() => suite?.(), 180);
  };
  const confirmer = () => {
    setEssaye(true);
    if (etape === "secours") return terminer();
    if (etape === "mdp" && !mdp) return;
    if (demandeCode && !SIX.test(net(code))) return;
    if (!enrole) return terminer();
    setEssaye(false);
    setCode("");
    if (etape === "mdp") setEtape("cle");
    else { modifier({ deuxFacteurs: true }); setEtape("secours"); }
  };
  const champCode = <Input label={etape === "cle" ? "Code affiché par l’application" : "Code de votre application d’authentification"} inputMode="numeric" autoComplete="one-time-code" placeholder="123456" className="font-mono" value={code} onChange={(e) => setCode(e.target.value)} {...erreur(essaye && !SIX.test(net(code)) && AIDE_CODE)} />;
  const [titre, texte, action] = !enrole
    ? ["Confirmez votre identité", "Cette action est sensible. La confirmation vaut cinq minutes, puis l’action reprend là où vous en étiez.", "Confirmer"]
    : etape === "mdp" && enrolement ? ["Changer de téléphone", "Confirmez d’abord que c’est vous. L’ancienne application cessera de fonctionner à la fin.", "Continuer"]
    : etape === "mdp" && chemin === "/compte" ? ["Activer la vérification en deux étapes", "Il vous faut une application d’authentification sur votre téléphone.", "Continuer"]
    : etape === "mdp" ? ["Protégez d’abord votre compte", "Cette action est sensible : elle demande un mot de passe et un code à usage unique. Il vous faut une application d’authentification sur votre téléphone.", "Continuer"]
    : etape === "cle" ? ["Ajoutez Status Page à l’application", "Créez un compte dans l’application avec cette clé, puis recopiez le code qu’elle affiche.", "Activer"]
    : ["Gardez ces codes de secours", "Chacun remplace une fois le code de l’application, si vous perdez votre téléphone. Ils ne seront plus affichés.", "J’ai gardé les codes"];
  return (
    <LayerDialog.Root open={apresIdentite !== null} onOpenChange={(o) => { if (!o) { vider(); modifier({ enrolement: false, apresIdentite: null }); } }}>
      <LayerDialog.Content closeLabel="Fermer">
        <LayerDialog.Title>{titre}</LayerDialog.Title>
        <LayerDialog.Description>{texte}</LayerDialog.Description>
        <LayerDialog.Body>
          <form className="flex flex-col gap-5" onSubmit={(e) => { e.preventDefault(); confirmer(); }}>
            {etape === "mdp" && <ChampSecret label="Mot de passe" value={mdp} onValueChange={setMdp} autoComplete="current-password" {...(essaye && !mdp ? { error: "Saisissez votre mot de passe." } : {})} />}
            {etape === "cle" && <div><div className="mb-1.5 text-base font-medium">Clé de configuration</div><Copiable valeur="JBSW Y3DP EHPK 3PXP" /></div>}
            {etape === "secours" && <CodesSecours />}
            {demandeCode && champCode}
            {etape !== "secours" && avertissementMaquette}
            <button type="submit" aria-hidden="true" className="sr-only" tabIndex={-1}>{action}</button>
          </form>
        </LayerDialog.Body>
        <LayerDialog.Actions dismissLabel={enrole && etape === "secours" ? "Fermer" : "Annuler"}>
          <LayerDialog.Action onClick={confirmer}>{action}</LayerDialog.Action>
        </LayerDialog.Actions>
      </LayerDialog.Content>
    </LayerDialog.Root>
  );
}

export function CodesSecours() {
  return (
    <div className="rounded-lg bg-kumo-canvas p-4 ring ring-kumo-line">
      <ul className="donnee m-0 grid list-none gap-x-6 gap-y-1.5 p-0 sm:grid-cols-2">{CODES_SECOURS.map((c) => <li key={c}>{c}</li>)}</ul>
      <div className="mt-3 border-t border-kumo-hairline pt-3"><CopierTexte texte={CODES_SECOURS.join("\n")} libelle="Copier les codes" /></div>
    </div>
  );
}
