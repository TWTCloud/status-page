import { Banner, Button, Input, InputArea, LinkButton, Loader } from "@cloudflare/kumo";
import { ArrowLeftIcon, CheckCircleIcon, HardDrivesIcon, StackIcon, WarningIcon } from "@phosphor-icons/react";
import { useEffect, useState, type FormEvent, type ReactNode } from "react";
import { Cadrage, CarteChoix, Choix, Repere } from "../cadrage.tsx";
import { Cadre, Commande, Confirmation, Copiable, Depliable, Details, erreur, ChampSecret } from "../composants.tsx";
import { leverSituation, montrerSituations, useMaquette, type Situation } from "../magasin.ts";
import { aller, lien, remplacer, useRoute } from "../route.ts";
import { ChampFuseau } from "./organisation.tsx";

/**
 * Quatre étapes, le rôle d'abord. Chaque étape a son adresse : le bouton « précédent » du navigateur marche aussi.
 *   serveur    : rôle, code de démarrage, compte et organisation, vérification
 *   collecteur : rôle, code de démarrage, serveur à rejoindre, vérification
 */
type Role = "serveur" | "collecteur";
const ORDRE: Record<Role, string[]> = { serveur: ["code", "compte", "verification", "termine"], collecteur: ["code", "liaison", "verification", "relie"] };
const TITRES: Record<Role, string[]> = { serveur: ["Rôle", "Code de démarrage", "Compte et organisation", "Vérification"], collecteur: ["Rôle", "Code de démarrage", "Serveur à rejoindre", "Vérification"] };

const VIDE = { code: "", email: "", mdp: "", organisation: "", fuseau: "Europe/Paris", proxys: "", adresse: "", appairage: "" };
/** Une étape ouverte directement par son adresse montre des valeurs d'exemple au lieu d'un récapitulatif vide. */
const EXEMPLE = { code: "exemple-de-code-de-demarrage", email: "admin@example.com", mdp: "exemple-1234", organisation: "Exemple Services", fuseau: "Europe/Paris", proxys: "", adresse: "https://status.example.com", appairage: "sp_pair_exemple_non_valide" };
const ADRESSE_ICI = "https://192.0.2.10:8787";

export function Assistant() {
  const { segments } = useRoute();
  const { situations } = useMaquette();
  const role: Role | null = segments[1] === "serveur" || segments[1] === "collecteur" ? segments[1] : null;
  const rang = role ? Math.max(0, ORDRE[role].indexOf(segments[2] ?? "code")) : -1;
  const [f, setF] = useState(rang > 0 ? { ...EXEMPLE, ...(rang === 1 ? { email: "", mdp: "", organisation: "", adresse: "", appairage: "" } : {}) } : VIDE);
  const [recommencer, setRecommencer] = useState(false);
  const mettre = (x: Partial<typeof f>) => setF((y) => ({ ...y, ...x }));
  const a = (s: Situation) => situations.includes(s);
  const base = `/assistant/${role}`;
  const etapes = role && [
    { titre: "Rôle", chemin: "/assistant", valeur: role === "serveur" ? "Serveur" : "Collecteur" },
    { titre: TITRES[role][1]!, chemin: `${base}/code`, valeur: "Accepté" },
    role === "serveur" ? { titre: TITRES.serveur[2]!, chemin: `${base}/compte`, valeur: f.organisation } : { titre: TITRES.collecteur[2]!, chemin: `${base}/liaison`, valeur: f.adresse.replace("https://", "") },
    { titre: "Vérification", chemin: `${base}/verification` },
  ];
  const effacer = () => { setF(VIDE); montrerSituations([]); aller("/assistant"); };
  const fini = rang === 3;
  const enChemin = rang >= 0 && !fini;

  let ecran: ReactNode;
  if (a("sans-https")) ecran = <SansHttps />;
  else if (a("autre-navigateur")) ecran = <CodeDemarrage repris f={f} mettre={mettre} suite={() => { leverSituation("autre-navigateur"); remplacer(role ? `${base}/${ORDRE[role][1]}` : "/assistant/serveur/compte"); }} />;
  else if (!role) ecran = <ChoixRole />;
  else if (rang === 0) ecran = <CodeDemarrage f={f} mettre={mettre} retour="/assistant" suite={() => aller(`${base}/${ORDRE[role][1]}`)} />;
  else if (role === "serveur") ecran = rang === 1 ? <CompteEtOrganisation f={f} mettre={mettre} /> : rang === 2 ? <VerifierServeur f={f} mettre={mettre} /> : <ServeurPret f={f} />;
  else ecran = rang === 1 ? <Liaison f={f} mettre={mettre} /> : rang === 2 ? <VerifierCollecteur f={f} /> : <CollecteurRelie f={f} />;

  return (
    <Cadrage
      titre={role === "collecteur" ? "Installer un collecteur" : "Installer Status Page"} sousTitre="Première configuration"
      etapes={a("sans-https") || a("autre-navigateur") ? null : <Repere etapes={etapes || TITRES.serveur.map((titre) => ({ titre: titre === "Compte et organisation" ? "Compte ou serveur à rejoindre" : titre, chemin: "/assistant" }))} etape={rang < 0 ? 0 : fini ? 4 : rang + 1} />}
      pied={enChemin && !a("sans-https") ? <button type="button" onClick={() => setRecommencer(true)} className="cursor-pointer rounded text-kumo-subtle underline hover:text-kumo-default focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none">Recommencer depuis le début</button> : undefined}
      situations={role === "collecteur" ? ["code-refuse", "code-expire", "trop-essais", "autre-navigateur", "sans-https", "serveur-injoignable", "appairage-refuse"] : ["code-refuse", "code-expire", "trop-essais", "autre-navigateur", "sans-https", "proxy"]}
    >
      {ecran}
      <Confirmation ouvert={recommencer} fermer={() => setRecommencer(false)} titre="Recommencer depuis le début ?" texte="Ce que vous avez saisi est effacé. Rien n’a encore été installé." action="Recommencer" retour="Continuer ici" surAction={effacer} />
    </Cadrage>
  );
}

type Champs = typeof VIDE;
interface Etape { f: Champs; mettre: (x: Partial<Champs>) => void }

function Boutons({ retour, action, attente }: { retour?: string | undefined; action: string; attente?: boolean }) {
  return (
    <div className="mt-7 flex items-center justify-between gap-2">
      {retour ? <LinkButton href={lien(retour)} variant="ghost" icon={ArrowLeftIcon} className="-ml-3">Retour</LinkButton> : <span />}
      <Button type="submit" variant="primary" loading={attente ?? false}>{action}</Button>
    </div>
  );
}

/* --------------------------------------------------------------------------- Rôle */

function ChoixRole() {
  return (
    <CarteChoix titre="Que doit faire cette machine ?" texte="Pour une première installation, choisissez « Serveur ».">
      <ul className="m-0 flex list-none flex-col gap-2.5 p-0">
        <Choix icone={<Cadre><StackIcon size={18} /></Cadre>} titre="Serveur" texte="L’administration et les pages de statut. Il fait aussi des vérifications." surClic={() => aller("/assistant/serveur/code")} />
        <Choix icone={<Cadre><HardDrivesIcon size={18} /></Cadre>} titre="Collecteur" texte="Une machine de plus pour un serveur déjà installé, qui vérifie depuis un autre réseau." surClic={() => aller("/assistant/collecteur/code")} />
      </ul>
    </CarteChoix>
  );
}

/* ------------------------------------------------------------- Code de démarrage */

function CodeDemarrage({ f, mettre, retour, suite, repris }: Etape & { retour?: string; suite: () => void; repris?: boolean }) {
  const { situations } = useMaquette();
  const [essaye, setEssaye] = useState(false);
  const refus = situations.find((s) => s === "code-expire" || s === "trop-essais" || s === "code-refuse");
  const [attente, setAttente] = useState(32);
  // Compte les secondes que le serveur impose avant un nouvel essai : une horloge, donc un système externe.
  useEffect(() => {
    if (refus !== "trop-essais") return;
    const horloge = window.setInterval(() => setAttente((n) => (n > 1 ? n - 1 : 0)), 1000);
    return () => window.clearInterval(horloge);
  }, [refus]);
  const bloque = refus === "trop-essais" && attente > 0;
  const envoyer = (x: FormEvent) => {
    x.preventDefault();
    setEssaye(true);
    if (!f.code.trim() || bloque) return;
    if (refus) leverSituation(refus);
    suite();
  };
  return (
    <CarteChoix titre={repris ? "La configuration a commencé dans un autre navigateur" : "Saisissez le code de démarrage"} texte={repris ? "Saisissez le code de démarrage pour la reprendre ici, là où elle en était." : "Il prouve que cette machine est à vous. Il est écrit dans les journaux du conteneur."}>
      <form noValidate onSubmit={envoyer}>
        <div className="flex flex-col gap-5">
          {refus === "code-expire" && (
            <>
              <Banner variant="error" icon={<WarningIcon size={18} weight="fill" />} title="Ce code a expiré" description="Il ne valait que 30 minutes. Redémarrez Status Page pour en obtenir un nouveau, puis relisez les journaux." />
              <Commande texte="docker restart status-page" />
            </>
          )}
          <div>
            <div className="mb-1.5 text-base font-medium">1. Lancez cette commande sur la machine</div>
            <Commande texte="docker logs status-page" />
            <p className="mt-2 mb-0 text-sm text-pretty text-kumo-subtle">Ou ouvrez les journaux du conteneur dans Docker Desktop.</p>
          </div>
          <div>
            <div className="mb-1.5 text-base font-medium">2. Trouvez la ligne qui contient <span className="donnee">setup_code</span></div>
            <pre className="donnee m-0 rounded-lg bg-kumo-canvas px-3.5 py-3 break-words whitespace-pre-wrap text-kumo-subtle ring ring-kumo-line" tabIndex={0} aria-label="Exemple de ligne">{"…\"event\":\"setup_code\",\"code\":\""}<span className="font-semibold text-kumo-default underline decoration-kumo-line underline-offset-4">le code est ici</span>{"\",…"}</pre>
          </div>
          <Input label="3. Collez le code" className="font-mono" autoComplete="off" spellCheck={false} value={f.code} onChange={(x) => { mettre({ code: x.target.value }); if (refus === "code-refuse") leverSituation(refus); }}
            {...erreur(bloque ? `Trop d’essais. Réessayez dans ${attente} s.` : refus === "code-refuse" ? "Ce n’est pas le bon code. Copiez-le sans les guillemets, depuis la ligne la plus récente." : essaye && !f.code.trim() && "Collez le code lu dans les journaux.")} />
        </div>
        <Boutons retour={retour} action={repris ? "Reprendre ici" : "Continuer"} />
      </form>
    </CarteChoix>
  );
}

function SansHttps() {
  return (
    <CarteChoix titre="Ouvrez cette page en HTTPS" texte="Vous allez saisir un mot de passe : l’assistant refuse une adresse qui ne le protège pas.">
      <div className="flex flex-col gap-5">
        <LinkButton href={lien("/assistant")} variant="primary" className="w-fit" onClick={() => montrerSituations([])}>Ouvrir {ADRESSE_ICI}</LinkButton>
        <p className="m-0 text-sm text-pretty text-kumo-subtle">Le port 8787 est celui de la commande d’installation. Si vous l’avez changé, prenez le vôtre. Derrière un proxy, ouvrez son adresse publique.</p>
        <Depliable titre="Le navigateur affiche un avertissement"><Certificat /></Depliable>
      </div>
    </CarteChoix>
  );
}

function Certificat() {
  return <p className="m-0 text-sm text-pretty text-kumo-subtle">C’est normal la première fois : Status Page a créé son propre certificat. Pour vérifier que c’est bien lui, comparez son empreinte SHA-256 avec celle de la ligne <span className="donnee">setup_certificate</span> des journaux.</p>;
}

/* ------------------------------------------------------------------ Chemin serveur */

function CompteEtOrganisation({ f, mettre }: Etape) {
  const [essaye, setEssaye] = useState(false);
  const fautes = { email: !/^\S+@\S+\.\S+$/.test(f.email.trim()) && "Saisissez une adresse e-mail complète.", mdp: f.mdp.length < 12 && `12 caractères au moins${f.mdp ? ` : encore ${12 - f.mdp.length}` : ""}.`, organisation: !f.organisation.trim() && "Donnez un nom, celui de votre entreprise par exemple." };
  return (
    <CarteChoix titre="Créez votre compte" texte="Il administre la plateforme. Vous inviterez les autres ensuite.">
      <form noValidate onSubmit={(x) => { x.preventDefault(); setEssaye(true); if (!Object.values(fautes).some(Boolean)) aller("/assistant/serveur/verification"); }}>
        <div className="flex flex-col gap-5">
          <Input type="email" label="Votre adresse e-mail" autoComplete="username" placeholder="prenom@example.com" value={f.email} onChange={(x) => mettre({ email: x.target.value })} {...erreur(essaye && fautes.email)} />
          <ChampSecret label="Mot de passe" autoComplete="new-password" value={f.mdp} onValueChange={(v) => mettre({ mdp: v })} {...(essaye && fautes.mdp ? { error: fautes.mdp } : { description: "12 caractères au moins." })} />
          <Input label="Nom de votre organisation" placeholder="Mon entreprise" value={f.organisation} onChange={(x) => mettre({ organisation: x.target.value })} {...(essaye && fautes.organisation ? erreur(fautes.organisation) : { description: "Elle regroupe vos moniteurs, vos pages et votre équipe." })} />
          <Depliable titre="Fuseau horaire" resume={f.fuseau}><ChampFuseau libelle="Fuseau horaire" valeur={f.fuseau} changer={(v) => mettre({ fuseau: v })} /></Depliable>
        </div>
        <Boutons retour="/assistant/serveur/code" action="Continuer" />
      </form>
    </CarteChoix>
  );
}

const Modifier = ({ vers, quoi }: { vers: string; quoi: string }) => <a href={lien(vers)} aria-label={`Modifier ${quoi}`} className="text-sm text-kumo-link">Modifier</a>;

function Resume({ titre, vers, lignes }: { titre: string; vers?: string; lignes: { libelle: ReactNode; valeur: ReactNode }[] }) {
  return (
    <div className="border-t border-kumo-hairline py-4 first:border-t-0 first:pt-0">
      <div className="mb-2.5 flex items-baseline justify-between gap-3"><h3 className="m-0 text-base font-medium">{titre}</h3>{vers && <Modifier vers={vers} quoi={titre.toLowerCase()} />}</div>
      <Details lignes={lignes} />
    </div>
  );
}

function VerifierServeur({ f, mettre }: Etape) {
  const { situations } = useMaquette();
  const [attente, setAttente] = useState(false);
  const proxy = situations.includes("proxy");
  const proxys = f.proxys || (proxy ? "192.0.2.2/32" : "");
  const bons = proxys.split(/[\s,]+/).filter(Boolean).every((p) => /^[0-9a-f.:]+\/\d{1,3}$/i.test(p));
  return (
    <CarteChoix titre="Tout est bon ?" texte="Rien n’est encore installé. Vous pouvez revenir sur chaque point.">
      <form noValidate onSubmit={(x) => { x.preventDefault(); if (!bons) return; setAttente(true); window.setTimeout(() => aller("/assistant/serveur/termine"), 1400); }}>
        <Resume titre="Compte" vers="/assistant/serveur/compte" lignes={[{ libelle: "Adresse e-mail", valeur: f.email }, { libelle: "Mot de passe", valeur: "Saisi" }, { libelle: "Fuseau horaire", valeur: f.fuseau }]} />
        <Resume titre="Organisation" vers="/assistant/serveur/compte" lignes={[{ libelle: "Nom", valeur: f.organisation }]} />
        <div className="border-t border-kumo-hairline pt-4">
          <h3 className="m-0 mb-2.5 text-base font-medium">Adresse</h3>
          <Details lignes={[{ libelle: "Pour ouvrir Status Page", valeur: <span className="donnee break-all">{proxy ? "https://status.example.com" : ADRESSE_ICI}</span> }]} />
          <p className="mt-2 mb-0 text-sm text-pretty text-kumo-subtle">C’est l’adresse que vous utilisez en ce moment. Elle se change ensuite dans « Réglages du serveur ».</p>
          {proxy && <div className="mt-4"><InputArea label="Proxy de confiance" rows={1} required={false} className="font-mono" value={proxys} onChange={(x) => mettre({ proxys: x.target.value })} {...(!bons ? erreur("Des plages comme 192.0.2.0/24, séparées par des virgules.") : { description: "Votre connexion passe par ce proxy. Gardez-le s’il est à vous, sinon effacez-le." })} /></div>}
        </div>
        <Boutons retour="/assistant/serveur/compte" action="Terminer l’installation" attente={attente} />
      </form>
    </CarteChoix>
  );
}

function ServeurPret({ f }: { f: Champs }) {
  return (
    <CarteChoix titre="Status Page est prêt" texte={<>Connectez-vous avec <span className="font-medium text-kumo-default">{f.email}</span>. L’accueil vous montrera par quoi commencer.</>}>
      <LinkButton href={lien("/connexion?montrer=vide")} variant="primary">Se connecter</LinkButton>
    </CarteChoix>
  );
}

/* --------------------------------------------------------------- Chemin collecteur */

const adresseValide = (x: string) => /^https:\/\/[^\s/?#]+\/?$/.test(x.trim());

function Liaison({ f, mettre }: Etape) {
  const { parametres } = useRoute();
  const [essaye, setEssaye] = useState(false);
  // Rempli quand la vérification a échoué : on revient ici, avec l'explication sous le bon champ.
  const [refus, setRefus] = useState(parametres.get("refus"));
  const pbAdresse = refus === "adresse" ? "Ce serveur ne répond pas en HTTPS. Vérifiez l’adresse, et que cette machine peut sortir sur Internet. Un certificat créé par le serveur lui-même est refusé." : essaye && !adresseValide(f.adresse) && "Une adresse qui commence par https://, sans rien après le nom.";
  const pbCode = refus === "code" ? "Le serveur a refusé ce code : il a expiré ou a déjà servi. Demandez-en un autre au même endroit." : essaye && !f.appairage.trim() && "Collez le code donné par le serveur.";
  return (
    <CarteChoix titre="Quel serveur rejoindre ?" texte="Ces deux valeurs se trouvent dans l’administration du serveur.">
      <form noValidate onSubmit={(x) => { x.preventDefault(); setEssaye(true); if (adresseValide(f.adresse) && f.appairage.trim()) aller("/assistant/collecteur/verification"); }}>
        <div className="flex flex-col gap-5">
          <Depliable titre="Où les trouver" ouvert={!f.adresse}>
            <ol className="m-0 flex flex-col gap-1.5 pl-5 text-base text-pretty">
              <li>Sur le serveur, ouvrez « Collecteurs », puis « Ajouter un collecteur ».</li>
              <li>Donnez un nom à cette machine.</li>
              <li>Dépliez « Passer par l’assistant de l’autre machine » et copiez les deux valeurs.</li>
            </ol>
          </Depliable>
          <Input label="Adresse du serveur" className="font-mono" placeholder="https://status.example.com" spellCheck={false} value={f.adresse} onChange={(x) => { mettre({ adresse: x.target.value }); setRefus(null); }} {...erreur(pbAdresse)} />
          <ChampSecret label="Code d’appairage" autoComplete="off" value={f.appairage} onValueChange={(v) => { mettre({ appairage: v }); setRefus(null); }} {...(pbCode ? { error: pbCode } : { description: "Valable une heure, pour une seule machine." })} />
        </div>
        <Boutons retour="/assistant/collecteur/code" action="Continuer" />
      </form>
    </CarteChoix>
  );
}

function VerifierCollecteur({ f }: { f: Champs }) {
  const { situations } = useMaquette();
  const [attente, setAttente] = useState(false);
  const relier = (x: FormEvent) => {
    x.preventDefault();
    setAttente(true);
    window.setTimeout(() => {
      const refus = situations.includes("serveur-injoignable") ? "serveur-injoignable" : situations.includes("appairage-refuse") ? "appairage-refuse" : null;
      if (refus) leverSituation(refus);
      aller(refus ? `/assistant/collecteur/liaison?refus=${refus === "serveur-injoignable" ? "adresse" : "code"}` : "/assistant/collecteur/relie");
    }, 1600);
  };
  return (
    <CarteChoix titre="Relier ce collecteur ?" texte="Il appellera le serveur en HTTPS. Aucun port n’est à ouvrir ici.">
      <form noValidate onSubmit={relier}>
        <Resume titre="Serveur à rejoindre" vers="/assistant/collecteur/liaison" lignes={[{ libelle: "Adresse", valeur: <span className="donnee break-all">{f.adresse}</span> }, { libelle: "Code d’appairage", valeur: "Saisi" }]} />
        <p className="m-0 text-sm text-pretty text-kumo-subtle">Une fois relié, ce collecteur garde ce serveur. Pour en changer, il faudra repartir d’un volume vide.</p>
        <Boutons retour="/assistant/collecteur/liaison" action="Relier" attente={attente} />
      </form>
    </CarteChoix>
  );
}

function CollecteurRelie({ f }: { f: Champs }) {
  const [vu, setVu] = useState(false);
  // Simule le premier contact avec le serveur, que la page réelle attend aussi.
  useEffect(() => {
    const minuterie = window.setTimeout(() => setVu(true), 3500);
    return () => window.clearTimeout(minuterie);
  }, []);
  return (
    <CarteChoix titre={vu ? "Ce collecteur est relié" : "Premier contact avec le serveur…"} texte={vu ? "Vous pouvez fermer cette page. La suite se passe sur le serveur : choisissez ce collecteur dans vos moniteurs." : "Cela prend quelques secondes."}>
      <div role="status" className="flex items-start gap-3.5">
        {vu ? <CheckCircleIcon size={24} weight="fill" className="shrink-0 text-kumo-success" /> : <Loader size={22} aria-hidden="true" />}
        <Details className="min-w-0 flex-1 pt-0.5" lignes={[{ libelle: "Serveur", valeur: <span className="donnee break-all">{f.adresse}</span> }, { libelle: "Dernier contact", valeur: vu ? "à l’instant" : "en attente" }, { libelle: "Moniteurs attribués", valeur: "0" }]} />
      </div>
      <div className="mt-6 border-t border-kumo-hairline pt-4">
        <Depliable titre="S’il perd le contact plus tard"><p className="m-0 text-sm text-pretty text-kumo-subtle">Cette page le dira et expliquera pourquoi. Les vérifications continuent, et leurs résultats partent au retour du serveur. Les journaux : <Copiable valeur="docker logs status-page" /></p></Depliable>
      </div>
    </CarteChoix>
  );
}

