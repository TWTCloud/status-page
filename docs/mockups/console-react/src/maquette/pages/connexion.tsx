import { Banner, Button, Input } from "@cloudflare/kumo";
import { WarningIcon } from "@phosphor-icons/react";
import { useState, type FormEvent, type ReactNode } from "react";
import { Cadrage, CarteChoix } from "../cadrage.tsx";
import { erreur, ChampSecret } from "../composants.tsx";
import { leverSituation, useMaquette } from "../magasin.ts";
import { aller, lien, useRoute } from "../route.ts";

const EMAIL = /^\S+@\S+\.\S+$/;
const Lien = ({ vers, children }: { vers: string; children: ReactNode }) => <a href={lien(vers)} className="font-medium text-kumo-default underline">{children}</a>;

/** Connexion et ses variantes : `/connexion`, `/connexion/code`, `/e-mail`, `/oubli`, `/invitation`. */
export function Connexion() {
  const { segments } = useRoute();
  const e = useMaquette();
  const [email, setEmail] = useState("");
  const ecran = segments[1];
  // La situation choisie avant de se connecter (instance vide…) suit la personne jusqu'à l'accueil.
  const accueil = () => aller(e.situations.length ? `/?montrer=${e.situations.join(",")}` : "/");
  return (
    <Cadrage titre="Administration" sousTitre={e.plateforme.adresse.replace("https://", "") || "192.0.2.10:8787"} situations={["mdp-refuse", "entreprise"]} pied={ecran ? <Lien vers="/connexion">Revenir à la connexion</Lien> : <>Vous avez reçu une invitation ? <Lien vers="/connexion/invitation">Saisir le code</Lien></>}>
      {ecran === "code" ? <DeuxiemeCode suite={accueil} /> : ecran === "e-mail" ? <ParCode key="e-mail" email={email} setEmail={setEmail} suite={accueil} /> : ecran === "oubli" ? <ParCode key="oubli" oubli email={email} setEmail={setEmail} suite={() => aller("/connexion")} /> : ecran === "invitation" ? <Invitation /> : <MotDePasse email={email} setEmail={setEmail} suite={() => (e.deuxFacteurs ? aller("/connexion/code") : accueil())} />}
    </Cadrage>
  );
}

const Bouton = ({ children, attente }: { children: string; attente?: boolean }) => <Button type="submit" variant="primary" className="w-full justify-center" loading={attente ?? false}>{children}</Button>;

function MotDePasse({ email, setEmail, suite }: { email: string; setEmail: (v: string) => void; suite: () => void }) {
  const { situations, plateforme } = useMaquette();
  const [mdp, setMdp] = useState("");
  const [essaye, setEssaye] = useState(false);
  const [attente, setAttente] = useState(false);
  const refus = situations.includes("mdp-refuse");
  const envoyer = (x: FormEvent) => {
    x.preventDefault();
    setEssaye(true);
    if (!EMAIL.test(email) || !mdp) return;
    setAttente(true);
    window.setTimeout(() => { if (refus) leverSituation("mdp-refuse"); suite(); }, 700);
  };
  return (
    <CarteChoix titre="Connexion">
      <form noValidate onSubmit={envoyer} className="flex flex-col gap-5">
        {refus && <Banner variant="error" size="sm" icon={<WarningIcon size={16} weight="fill" />} description="L’adresse ou le mot de passe ne correspond pas. Vérifiez votre saisie, puis réessayez." />}
        {plateforme.oidc && (
          <>
            <Button variant="secondary" className="w-full justify-center" onClick={suite}>Se connecter avec Compte Exemple Services</Button>
            <div className="flex items-center gap-3 text-sm text-kumo-subtle before:h-px before:flex-1 before:bg-kumo-line after:h-px after:flex-1 after:bg-kumo-line">ou</div>
          </>
        )}
        <Input type="email" label="Adresse e-mail" autoComplete="username" value={email} onChange={(x) => setEmail(x.target.value)} {...erreur(essaye && !EMAIL.test(email) && "Saisissez votre adresse e-mail complète.")} />
        <ChampSecret label="Mot de passe" autoComplete="current-password" value={mdp} onValueChange={setMdp} {...(essaye && !mdp ? { error: "Saisissez votre mot de passe." } : {})} />
        <Bouton attente={attente}>Se connecter</Bouton>
        <div className="flex flex-wrap justify-between gap-x-4 gap-y-2 text-sm"><a className="text-kumo-link" href={lien("/connexion/oubli")}>Mot de passe oublié</a><a className="text-kumo-link" href={lien("/connexion/e-mail")}>Recevoir un code par e-mail</a></div>
      </form>
    </CarteChoix>
  );
}

function DeuxiemeCode({ suite }: { suite: () => void }) {
  const [secours, setSecours] = useState(false);
  const [code, setCode] = useState("");
  const [essaye, setEssaye] = useState(false);
  const bon = secours ? code.trim().length >= 8 : /^\d{6}$/.test(code.replaceAll(" ", ""));
  return (
    <CarteChoix titre={secours ? "Code de secours" : "Code de votre téléphone"} texte={secours ? "Un des codes gardés quand vous avez activé la vérification en deux étapes. Il ne servira qu’une fois." : "Ouvrez votre application d’authentification et recopiez le code de Status Page."}>
      <form noValidate onSubmit={(x) => { x.preventDefault(); setEssaye(true); if (bon) suite(); }} className="flex flex-col gap-5">
        <Input key={secours ? "s" : "c"} label={secours ? "Code de secours" : "Code à six chiffres"} className="font-mono" autoFocus autoComplete="one-time-code" inputMode={secours ? "text" : "numeric"} value={code} onChange={(x) => setCode(x.target.value)} {...erreur(essaye && !bon && (secours ? "Recopiez le code en entier." : "Six chiffres. Un code change toutes les 30 secondes."))} />
        <Bouton>Continuer</Bouton>
        <button type="button" className="w-fit cursor-pointer rounded text-sm text-kumo-link hover:underline focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none" onClick={() => { setSecours(!secours); setCode(""); setEssaye(false); }}>{secours ? "Utiliser l’application" : "Je n’ai pas mon téléphone"}</button>
      </form>
    </CarteChoix>
  );
}

/** Un code envoyé par e-mail, pour entrer ou pour changer de mot de passe. */
function ParCode({ email, setEmail, suite, oubli }: { email: string; setEmail: (v: string) => void; suite: () => void; oubli?: boolean }) {
  const [envoye, setEnvoye] = useState(false);
  const [code, setCode] = useState("");
  const [mdp, setMdp] = useState("");
  const [essaye, setEssaye] = useState(false);
  const envoyer = (x: FormEvent) => {
    x.preventDefault();
    setEssaye(true);
    if (!envoye) { if (EMAIL.test(email)) { setEnvoye(true); setEssaye(false); } return; }
    if (code.trim() && (!oubli || mdp.length >= 12)) suite();
  };
  return (
    <CarteChoix titre={envoye ? "Regardez vos e-mails" : oubli ? "Mot de passe oublié" : "Recevoir un code par e-mail"} texte={envoye ? <>Si un compte existe pour {email}, un code vient d’y être envoyé. Il est valable 15 minutes.</> : oubli ? "Un code par e-mail vous permettra d’en choisir un nouveau." : "Pour entrer sans mot de passe, cette fois."}>
      <form noValidate onSubmit={envoyer} className="flex flex-col gap-5">
        {!envoye ? <Input key="email" type="email" label="Adresse e-mail" autoComplete="username" value={email} onChange={(x) => setEmail(x.target.value)} {...erreur(essaye && !EMAIL.test(email) && "Saisissez votre adresse e-mail complète.")} /> : (
          <>
            <Input key="code" label="Code reçu" className="font-mono" autoComplete="one-time-code" value={code} onChange={(x) => setCode(x.target.value)} {...erreur(essaye && !code.trim() && "Collez le code de l’e-mail.")} />
            {oubli && <ChampSecret label="Nouveau mot de passe" autoComplete="new-password" value={mdp} onValueChange={setMdp} {...(essaye && mdp.length < 12 ? { error: "12 caractères au moins." } : { description: "12 caractères au moins." })} />}
          </>
        )}
        <Bouton>{!envoye ? "Envoyer le code" : oubli ? "Changer le mot de passe" : "Se connecter"}</Bouton>
        {envoye && <button type="button" className="w-fit cursor-pointer rounded text-sm text-kumo-link hover:underline focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none" onClick={() => { setEnvoye(false); setCode(""); }}>Je n’ai rien reçu</button>}
      </form>
    </CarteChoix>
  );
}

function Invitation() {
  const [f, setF] = useState({ email: "", code: "", mdp: "" });
  const [essaye, setEssaye] = useState(false);
  const mettre = (x: Partial<typeof f>) => setF({ ...f, ...x });
  return (
    <CarteChoix titre="Accepter une invitation" texte={<>L’e-mail d’invitation contient un code, valable 7 jours. Vous avez déjà un compte ? <a className="text-kumo-link" href={lien("/connexion")}>Connectez-vous d’abord</a>.</>}>
      <form noValidate onSubmit={(x) => { x.preventDefault(); setEssaye(true); if (EMAIL.test(f.email) && f.code.trim() && f.mdp.length >= 12) aller("/"); }} className="flex flex-col gap-5">
        <Input type="email" label="Adresse invitée" autoComplete="username" value={f.email} onChange={(x) => mettre({ email: x.target.value })} {...erreur(essaye && !EMAIL.test(f.email) && "L’adresse qui a reçu l’invitation.")} />
        <Input label="Code d’invitation" className="font-mono" autoComplete="off" value={f.code} onChange={(x) => mettre({ code: x.target.value })} {...erreur(essaye && !f.code.trim() && "Collez le code de l’e-mail.")} />
        <ChampSecret label="Choisissez un mot de passe" autoComplete="new-password" value={f.mdp} onValueChange={(v) => mettre({ mdp: v })} {...(essaye && f.mdp.length < 12 ? { error: "12 caractères au moins." } : { description: "12 caractères au moins." })} />
        <Bouton>Créer mon compte</Bouton>
      </form>
    </CarteChoix>
  );
}

