import { Badge, Button, Collapsible, Empty, LayerCard, LayerDialog, LinkButton, Loader, SkeletonLine, Tabs, Tooltip, cn, InputGroup } from "@cloudflare/kumo";
import { CaretRightIcon, CheckIcon, CloudSlashIcon, CopyIcon, LockSimpleIcon, QuestionIcon, EyeIcon, EyeSlashIcon } from "@phosphor-icons/react";
import { useState, type ReactNode } from "react";
import { ETATS_COMPOSANT, ETATS_INCIDENT, type EtatCollecteur, type EtatComposant, type EtatIncident, type EtatMoniteur } from "./donnees.ts";
import { montrerSituations, useMaquette } from "./magasin.ts";
import { aller, lien, remplacer, useRoute } from "./route.ts";

/* -------------------------------------------------------------------- Mise en page */

export function Page({ children, className, etroite }: { children: ReactNode; className?: string; etroite?: boolean }) {
  return <div className={cn("mx-auto w-full px-4 py-6 md:px-8 md:py-8", etroite ? "max-w-[860px]" : "max-w-[1200px]", className)}>{children}</div>;
}

export function EnTete({ titre, etiquette, texte, actions }: { titre: ReactNode; etiquette?: ReactNode; texte?: ReactNode; actions?: ReactNode }) {
  return (
    <header className="en-tete mb-6 flex flex-wrap items-start justify-between gap-x-6 gap-y-4">
      <div className="min-w-0 max-w-[720px]">
        <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
          <h1 className="m-0 font-heading text-[28px] leading-9 font-semibold tracking-[-0.02em] text-balance break-words text-kumo-default">{titre}</h1>
          {etiquette}
        </div>
        {texte && <div className="mt-1.5 text-base text-pretty text-kumo-subtle">{texte}</div>}
      </div>
      {actions && <div className="actions flex flex-wrap items-center gap-2 max-sm:w-full max-sm:[&>a]:flex-auto max-sm:[&>a]:whitespace-nowrap max-sm:[&>a]:justify-center max-sm:[&>button:not([data-petit])]:flex-auto max-sm:[&>button:not([data-petit])]:whitespace-nowrap max-sm:[&>button:not([data-petit])]:justify-center">{actions}</div>}
    </header>
  );
}

/** Carte à bandeau : titre discret et commande au-dessus, contenu en dessous. */
export function Carte({ titre, texte, commande, children, className, corps, pied, id }: { titre: ReactNode; texte?: ReactNode; commande?: ReactNode; children: ReactNode; className?: string; corps?: string; pied?: ReactNode; id?: string }) {
  return (
    <section id={id} className={cn("min-w-0 scroll-mt-6", className)}>
      <LayerCard>
        <LayerCard.Secondary className={cn("flex min-h-[56px] items-center justify-between gap-3", texte ? "py-5" : "py-3")}>
          <div className="min-w-0">
            <h2 className="m-0 min-w-0 text-sm font-medium text-kumo-default">{titre}</h2>
            {texte && <p className="mt-0.5 mb-0 text-sm font-normal text-pretty text-kumo-subtle">{texte}</p>}
          </div>
          {commande && <div className="flex shrink-0 items-center gap-2">{commande}</div>}
        </LayerCard.Secondary>
        <LayerCard.Primary className={cn("gap-0 p-4", corps)}>{children}</LayerCard.Primary>
        {pied && <LayerCard.Secondary className="min-h-[60px] py-4 text-sm font-normal text-kumo-subtle">{pied}</LayerCard.Secondary>}
      </LayerCard>
    </section>
  );
}

/** Une ligne de liste ou de réglage : intitulé et explication à gauche, commande à droite. */
export function Ligne({ titre, texte, icone, children, vers }: { titre: ReactNode; texte?: ReactNode; icone?: ReactNode; children?: ReactNode; vers?: string }) {
  return (
    <div className="relative flex flex-wrap items-center gap-x-4 gap-y-3 border-t border-kumo-hairline px-4 py-3.5 first:border-t-0">
      {icone}
      <div className="min-w-0 flex-1 basis-52">
        <div className="text-base font-medium break-words text-kumo-default">
          {vers ? <a href={lien(vers)} className="text-kumo-default no-underline hover:underline focus-visible:rounded focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none">{titre}</a> : titre}
        </div>
        {texte && <div className="mt-0.5 text-sm text-pretty text-kumo-subtle">{texte}</div>}
      </div>
      {children && <div className="flex flex-wrap items-center gap-2">{children}</div>}
    </div>
  );
}

export function Touche({ children }: { children: ReactNode }) {
  return <kbd className="inline-flex h-5 min-w-5 items-center justify-center rounded border border-kumo-line bg-kumo-base px-1.5 font-sans text-xs text-kumo-subtle">{children}</kbd>;
}

export function Details({ lignes, className }: { lignes: { libelle: ReactNode; valeur: ReactNode }[]; className?: string }) {
  return (
    <dl className={cn("m-0 grid grid-cols-[minmax(0,2fr)_minmax(0,3fr)] gap-x-4 gap-y-3 text-sm", className)}>
      {lignes.map((ligne, i) => (
        <div key={i} className="contents">
          <dt className="text-kumo-subtle">{ligne.libelle}</dt>
          <dd className="m-0 min-w-0 wrap-anywhere text-kumo-default">{ligne.valeur}</dd>
        </div>
      ))}
    </dl>
  );
}

export function Aide({ children, sujet }: { children: ReactNode; sujet: string }) {
  return (
    <Tooltip
      content={<span className="block max-w-64 text-pretty">{children}</span>}
      render={
        <button type="button" aria-label={`Aide : ${sujet}`} className="inline-flex size-6 shrink-0 cursor-help items-center justify-center rounded text-kumo-subtle hover:text-kumo-default focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none">
          <QuestionIcon size={15} />
        </button>
      }
    />
  );
}

/** Une valeur à recopier : entière, avec son bouton toujours visible. */
export function Copiable({ valeur }: { valeur: string }) {
  const [copie, copier] = useCopie(valeur);
  return (
    <span className="inline-flex max-w-full items-center gap-1">
      <span className="donnee min-w-0 break-all">{valeur}</span>
      <Button size="xs" variant="ghost" shape="square" icon={copie ? CheckIcon : CopyIcon} aria-label={copie ? "Copié" : `Copier ${valeur}`} onClick={copier} />
    </span>
  );
}

function useCopie(texte: string) {
  const [copie, setCopie] = useState(false);
  const copier = () => {
    void navigator.clipboard?.writeText(texte).catch(() => undefined);
    setCopie(true);
    window.setTimeout(() => setCopie(false), 2500);
  };
  return [copie, copier] as const;
}

export function CopierTexte({ texte, libelle, principal }: { texte: string; libelle: string; principal?: boolean | undefined }) {
  const [copie, copier] = useCopie(texte);
  return <Button size="sm" variant={principal ? "primary" : "secondary"} icon={copie ? CheckIcon : CopyIcon} onClick={copier}>{copie ? "Copié" : libelle}</Button>;
}

/** Une commande à coller dans un terminal : un seul bouton la copie en entier. */
export function Commande({ texte, libelle = "Copier la commande", principal }: { texte: string; libelle?: string; principal?: boolean }) {
  return (
    <div className="overflow-hidden rounded-lg bg-kumo-canvas ring ring-kumo-line">
      <pre tabIndex={0} aria-label={libelle.replace("Copier ", "")} className="m-0 p-4 whitespace-pre-wrap [overflow-wrap:anywhere] font-mono text-[12.5px] leading-[1.65] text-kumo-default focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none focus-visible:ring-inset">{texte}</pre>
      <div className="flex justify-end border-t border-kumo-hairline bg-kumo-base px-3 py-2.5">
        <CopierTexte texte={texte} libelle={libelle} principal={principal} />
      </div>
    </div>
  );
}

export function Depliable({ titre, resume, children, ouvert: initial = false }: { titre: string; resume?: ReactNode; children: ReactNode; ouvert?: boolean }) {
  const [ouvert, setOuvert] = useState(initial);
  return (
    <Collapsible.Root open={ouvert} onOpenChange={setOuvert}>
      <div className="flex flex-wrap items-center gap-x-2">
        <Collapsible.Trigger render={<Button variant="ghost" size="sm" className="-ml-2.5"><CaretRightIcon size={12} className={cn("transition-transform duration-200", ouvert && "rotate-90")} />{titre}</Button>} />
        {resume && !ouvert && <span className="text-sm text-kumo-subtle">{resume}</span>}
      </div>
      <Collapsible.Panel><div className="flex flex-col gap-4 pt-3 pb-1">{children}</div></Collapsible.Panel>
    </Collapsible.Root>
  );
}

/** Onglets d'une fiche : chacun a son adresse. */
export function Onglets({ base, onglets }: { base: string; onglets: { id: string; titre: string }[] }) {
  const { chemin } = useRoute();
  const actif = onglets.find((o) => o.id && (chemin === `${base}/${o.id}` || chemin.startsWith(`${base}/${o.id}/`)))?.id ?? "";
  return (
    <Tabs
      variant="segmented"
      className="w-fit"
      tabs={onglets.map((o) => ({ value: o.id || "defaut", label: o.titre }))}
      value={actif || "defaut"}
      onValueChange={(v) => remplacer(v === "defaut" ? base : `${base}/${v}`)}
    />
  );
}

/** Le nom de l'outil, sa version et son éditeur, en bas de chaque écran de l'administration. */
export function Signature({ vers }: { vers?: string | undefined }) {
  const { version } = useMaquette();
  const nom = `Status Page ${version}`;
  const classe = "rounded text-kumo-subtle hover:text-kumo-default focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none";
  return (
    <span className="chiffres">
      {vers ? <a className={cn(classe, "no-underline hover:underline")} href={lien(vers)}>{nom}</a> : nom}
      {" · Édité par "}
      <a className={cn(classe, "underline underline-offset-2")} href="https://www.twtcloud.com" target="_blank" rel="noopener noreferrer">TWT Cloud<span className="sr-only"> (nouvel onglet)</span></a>
    </span>
  );
}

export function Cadre({ children, taille = "base", className }: { children: ReactNode; taille?: "sm" | "base"; className?: string }) {
  return <span className={cn("cadre inline-flex shrink-0 items-center justify-center bg-kumo-base text-kumo-subtle ring ring-kumo-hairline", taille === "sm" ? "size-7 rounded-md" : "size-9 rounded-lg", className)}>{children}</span>;
}

/* ------------------------------------------------------------------------- États */

type Ton = "success" | "error" | "warning" | "neutral";

export function Pastille({ ton, actif, children }: { ton: Ton; actif?: boolean | undefined; children: ReactNode }) {
  if (actif)
    return (
      <Badge variant="outline" className="whitespace-nowrap">
        <span className="inline-flex items-center gap-1.5"><Loader size={11} aria-hidden="true" />{children}</span>
      </Badge>
    );
  return <Badge variant={ton} appearance="dot" className="whitespace-nowrap">{children}</Badge>;
}

export const ETATS_MONITEUR: Record<EtatMoniteur, { libelle: string; ton: Ton; actif?: boolean }> = {
  up: { libelle: "Disponible", ton: "success" },
  down: { libelle: "En panne", ton: "error" },
  pending: { libelle: "En attente", ton: "warning", actif: true },
  maintenance: { libelle: "En maintenance", ton: "neutral" },
  paused: { libelle: "En pause", ton: "neutral" },
  unknown: { libelle: "Sans données", ton: "warning" },
};
export const BadgeMoniteur = ({ etat }: { etat: EtatMoniteur }) => <Pastille ton={ETATS_MONITEUR[etat].ton} actif={ETATS_MONITEUR[etat].actif}>{ETATS_MONITEUR[etat].libelle}</Pastille>;

export const ETATS_COLLECTEUR: Record<EtatCollecteur, { libelle: string; ton: Ton; actif?: boolean }> = {
  disponible: { libelle: "Disponible", ton: "success" },
  enligne: { libelle: "En ligne", ton: "success" },
  horsligne: { libelle: "Hors ligne", ton: "error" },
  attente: { libelle: "En attente d’appairage", ton: "warning", actif: true },
  suspendu: { libelle: "Suspendu", ton: "neutral" },
};
export const BadgeCollecteur = ({ etat }: { etat: EtatCollecteur }) => <Pastille ton={ETATS_COLLECTEUR[etat].ton} actif={ETATS_COLLECTEUR[etat].actif}>{ETATS_COLLECTEUR[etat].libelle}</Pastille>;

const TON_INCIDENT: Record<EtatIncident, Ton> = { investigating: "error", identified: "warning", monitoring: "warning", resolved: "success", scheduled: "neutral" };
export const BadgeIncident = ({ etat, publie = true }: { etat: EtatIncident; publie?: boolean }) => (publie ? <Pastille ton={TON_INCIDENT[etat]}>{ETATS_INCIDENT[etat]}</Pastille> : <Badge variant="outline">Brouillon</Badge>);

const TON_COMPOSANT: Record<EtatComposant, Ton> = { operational: "success", degraded_performance: "warning", partial_outage: "warning", major_outage: "error", under_maintenance: "neutral", unknown: "neutral" };
export const BadgeComposant = ({ etat }: { etat: EtatComposant }) => <Pastille ton={TON_COMPOSANT[etat]}>{ETATS_COMPOSANT[etat]}</Pastille>;

export const BadgePage = ({ publiee }: { publiee: boolean }) => (publiee ? <Pastille ton="success">Publiée</Pastille> : <Badge variant="outline">Brouillon</Badge>);

/** Les dernières vérifications, de la plus ancienne à la plus récente. La hauteur double la couleur. */
export function Barres({ etats, className }: { etats: EtatMoniteur[]; className?: string }) {
  const pannes = etats.filter((e) => e === "down").length;
  const style: Record<EtatMoniteur, string> = { up: "h-full bg-kumo-success/55", down: "h-full bg-kumo-danger", pending: "h-3/4 bg-kumo-warning", maintenance: "h-1/2 bg-kumo-fill", paused: "h-1/4 bg-kumo-fill", unknown: "h-1/4 bg-kumo-fill" };
  return (
    <span role="img" aria-label={`${etats.length} dernières vérifications, ${pannes === 0 ? "aucun échec" : pannes === 1 ? "1 échec" : `${pannes} échecs`}`} className={cn("inline-flex h-4 items-end gap-[2px]", className)}>
      {etats.map((e, i) => <span key={i} className={cn("w-[3px] rounded-[1px]", style[e])} />)}
    </span>
  );
}

export const pourcent = (v: number | null) => (v === null ? "–" : `${v.toLocaleString("fr-FR", { maximumFractionDigits: 2 })} %`);

/* ----------------------------------------------------------- Vide, chargement, échec */

export function Vide({ icone, titre, texte, children }: { icone: ReactNode; titre: string; texte: string; children?: ReactNode }) {
  return (
    <LayerCard>
      <LayerCard.Primary className="px-6 py-12">
        <Empty icon={icone} title={titre} description={texte} contents={children ? <div className="flex flex-wrap justify-center gap-2">{children}</div> : undefined} className="border-0 bg-transparent p-0" />
      </LayerCard.Primary>
    </LayerCard>
  );
}

function Squelette({ lignes }: { lignes: number }) {
  return (
    <LayerCard role="status" aria-label="Chargement">
      <LayerCard.Secondary className="flex min-h-[56px] items-center"><SkeletonLine minWidth={18} maxWidth={24} /></LayerCard.Secondary>
      <LayerCard.Primary className="gap-0 p-0">
        {Array.from({ length: lignes }, (_, i) => (
          <div key={i} className="flex items-center gap-4 border-t border-kumo-hairline px-4 py-4 first:border-t-0">
            <span className="size-9 shrink-0 rounded-lg bg-kumo-tint" />
            <div className="flex min-w-0 flex-1 flex-col gap-2"><SkeletonLine minWidth={25} maxWidth={45} /><SkeletonLine minWidth={12} maxWidth={22} /></div>
            <div className="w-24 max-sm:hidden"><SkeletonLine minWidth={70} maxWidth={100} /></div>
          </div>
        ))}
      </LayerCard.Primary>
    </LayerCard>
  );
}

/** Une liste lue sur le serveur : son chargement et son échec ont la même forme partout. */
export function Lecture({ quoi, children, lignes = 6 }: { quoi: string; children: ReactNode; lignes?: number }) {
  const { situations } = useMaquette();
  const { chemin } = useRoute();
  const [essai, setEssai] = useState(false);
  if (situations.includes("chargement") || essai) return <Squelette lignes={lignes} />;
  if (situations.includes("echec"))
    return (
      <Vide icone={<CloudSlashIcon size={40} className="text-kumo-subtle" />} titre={`Impossible de lire ${quoi}`} texte="Le serveur ne répond pas. Les moniteurs continuent peut-être de fonctionner. Vérifiez votre connexion, puis réessayez.">
        <Button
          variant="primary"
          onClick={() => {
            setEssai(true);
            window.setTimeout(() => {
              setEssai(false);
              montrerSituations(situations.filter((s) => s !== "echec"));
              remplacer(chemin);
            }, 1200);
          }}
        >
          Réessayer
        </Button>
      </Vide>
    );
  return children;
}

/** Mot de passe ou secret. Le champ masqué de Kumo garde des libellés anglais que l'on ne peut pas traduire. */
export function ChampSecret({ label, value, onValueChange, error, description, placeholder, autoComplete = "off", required }: { label: ReactNode; value: string; onValueChange: (v: string) => void; error?: string | { message: ReactNode }; description?: ReactNode; placeholder?: string; autoComplete?: string; required?: boolean }) {
  const [visible, setVisible] = useState(false);
  const message = typeof error === "object" ? error.message : error;
  return (
    <InputGroup label={label} className="w-full" {...(required === false ? { required } : {})} {...(message ? { error: { message, match: true } } : description ? { description } : {})}>
      <InputGroup.Input type={visible ? "text" : "password"} value={value} onChange={(e) => onValueChange(e.target.value)} autoComplete={autoComplete} spellCheck={false} {...(placeholder ? { placeholder } : {})} />
      <InputGroup.Button variant="ghost" icon={visible ? EyeSlashIcon : EyeIcon} aria-label={visible ? "Masquer la saisie" : "Afficher la saisie"} onClick={() => setVisible(!visible)} />
    </InputGroup>
  );
}

/** Un écran ouvert par son adresse sans le droit nécessaire : jamais une page blanche. */
export function SansDroit({ titre, texte = "Votre rôle dans cette organisation ne le permet pas. Demandez à un propriétaire ou à un administrateur." }: { titre: string; texte?: string }) {
  return (
    <Page>
      <h1 className="sr-only">Accès refusé</h1>
      <Vide icone={<LockSimpleIcon size={40} className="text-kumo-subtle" />} titre={titre} texte={texte}>
        <LinkButton href={lien("/")} variant="primary">Revenir à l’accueil</LinkButton>
      </Vide>
    </Page>
  );
}

export function Introuvable({ titre = "Cette page n’existe pas", retour = "/", libelle = "Revenir à l’accueil" }: { titre?: string; retour?: string; libelle?: string }) {
  return (
    <Page>
      <h1 className="sr-only">Page introuvable</h1>
      <Vide icone={<QuestionIcon size={40} className="text-kumo-subtle" />} titre={titre} texte="L’élément a peut-être été supprimé, ou l’adresse est incomplète.">
        <Button variant="primary" onClick={() => aller(retour)}>{libelle}</Button>
      </Vide>
    </Page>
  );
}

/* --------------------------------------------------------------------- Fenêtres */

export function Confirmation({ ouvert, fermer, titre, texte, action, danger, bloque, surAction, children, retour = "Annuler" }: {
  ouvert: boolean; fermer: () => void; titre: string; texte: ReactNode; action: string; danger?: boolean; bloque?: boolean; surAction: () => void; children?: ReactNode; retour?: string;
}) {
  return (
    <LayerDialog.Alert open={ouvert} onOpenChange={(o) => !o && fermer()}>
      <LayerDialog.Content>
        <LayerDialog.Title>{titre}</LayerDialog.Title>
        {children ? <LayerDialog.Description>{texte}</LayerDialog.Description> : null}
        <LayerDialog.Body>{children ?? <div className="text-base text-pretty text-kumo-default">{texte}</div>}</LayerDialog.Body>
        <LayerDialog.Actions dismissLabel={retour}>
          <LayerDialog.Action {...(danger ? { variant: "destructive" as const } : {})} disabled={bloque ?? false} onClick={() => { surAction(); fermer(); }}>{action}</LayerDialog.Action>
        </LayerDialog.Actions>
      </LayerDialog.Content>
    </LayerDialog.Alert>
  );
}

/** Fenêtre de saisie. `valider` rend `false` pour rester ouverte (champ à corriger). */
export function Fenetre({ ouvert, fermer, titre, texte, action, valider, children, danger }: { ouvert: boolean; fermer: () => void; titre: string; texte?: ReactNode; action?: string; valider?: () => boolean | void; children: ReactNode; danger?: boolean }) {
  return (
    <LayerDialog.Root open={ouvert} onOpenChange={(o) => !o && fermer()}>
      <LayerDialog.Content closeLabel="Fermer">
        <LayerDialog.Title>{titre}</LayerDialog.Title>
        {texte ? <LayerDialog.Description>{texte}</LayerDialog.Description> : null}
        <LayerDialog.Body><div className="flex flex-col gap-5">{children}</div></LayerDialog.Body>
        {action ? (
          <LayerDialog.Actions dismissLabel="Annuler">
            <LayerDialog.Action {...(danger ? { variant: "destructive" as const } : {})} onClick={() => { if (valider?.() !== false) fermer(); }}>{action}</LayerDialog.Action>
          </LayerDialog.Actions>
        ) : null}
      </LayerDialog.Content>
    </LayerDialog.Root>
  );
}

/** Erreur sous un champ, seulement après un essai. */
export const erreur = (message: string | undefined | false) => (message ? { error: message, "aria-invalid": true as const } : {});

/** La marque de Status Page : les trois barres de `assets/admin/admin.css`. */
export function Marque({ taille = 26 }: { taille?: number }) {
  return (
    <svg width={taille} height={taille} viewBox="0 0 27 27" aria-hidden="true" className="shrink-0 text-kumo-default">
      <rect x="0.5" y="0.5" width="26" height="26" rx="6" fill="none" stroke="currentColor" strokeOpacity="0.45" />
      <rect x="7.5" y="10.5" width="2" height="6" rx="1" fill="currentColor" />
      <rect x="12.5" y="7" width="2" height="13" rx="1" fill="currentColor" />
      <rect x="17.5" y="9" width="2" height="9" rx="1" fill="currentColor" />
    </svg>
  );
}
