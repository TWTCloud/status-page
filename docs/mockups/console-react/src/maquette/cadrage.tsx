/** Les écrans sans menu : assistant de première configuration et connexion. */
import { Button, DropdownMenu, cn } from "@cloudflare/kumo";
import { CaretRightIcon, CheckIcon, FlaskIcon } from "@phosphor-icons/react";
import { useEffect, useRef, type ReactNode } from "react";
import { Marque, Signature } from "./composants.tsx";
import { SITUATIONS_ENTREE, montrerSituations, useMaquette, type Situation } from "./magasin.ts";
import { lien, remplacer, useRoute } from "./route.ts";

/** Trois colonnes : le sujet, le choix du moment, l'avancement. */
export function Cadrage({ titre, sousTitre, etapes, pied, situations, children }: { titre: ReactNode; sousTitre?: ReactNode; etapes?: ReactNode; pied?: ReactNode; situations: (keyof typeof SITUATIONS_ENTREE)[]; children: ReactNode }) {
  return (
    <div className="flex h-dvh flex-col overflow-x-clip overflow-y-auto bg-kumo-canvas" id="contenu">
      <header className="relative z-1 flex h-[58px] shrink-0 items-center justify-between px-4 md:px-7">
        <span className="flex items-center gap-2.5 text-kumo-default"><Marque taille={24} /><span className="font-heading text-[15px] font-semibold tracking-[-0.01em]">Status Page</span></span>
        <Langue />
      </header>
      <main className="relative mx-auto grid w-full max-w-[1440px] flex-1 content-start gap-x-14 px-4 pt-4 pb-10 lg:grid-cols-[1fr_540px_1fr] lg:px-7 lg:pt-[58px]">
        <Guides />
        <div className="relative pb-5 lg:pt-7 lg:pb-0 lg:text-right">
          <h1 className="m-0 text-base font-medium text-kumo-default">{titre}</h1>
          {sousTitre && <div className="mt-0.5 text-sm text-kumo-subtle">{sousTitre}</div>}
        </div>
        <div className="relative min-w-0 lg:pt-7">
          {children}
          {pied && <div className="mt-5 px-2 text-center text-sm text-pretty text-kumo-subtle">{pied}</div>}
        </div>
        <div className="relative max-lg:order-first max-lg:pb-3 lg:pt-7">{etapes}</div>
      </main>
      <MenuMaquette situations={situations} />
      <footer className="relative z-1 shrink-0 px-4 pb-4 text-center text-sm text-kumo-subtle"><Signature /></footer>
    </div>
  );
}

function Langue() {
  return (
    <DropdownMenu>
      <DropdownMenu.Trigger render={<Button variant="ghost" size="sm">Français</Button>} />
      <DropdownMenu.Content align="end" className="min-w-36">
        <DropdownMenu.CheckboxItem checked onCheckedChange={() => undefined}>Français</DropdownMenu.CheckboxItem>
        <DropdownMenu.CheckboxItem checked={false} disabled onCheckedChange={() => undefined}>English</DropdownMenu.CheckboxItem>
      </DropdownMenu.Content>
    </DropdownMenu>
  );
}

/** Ce qui n'appartient qu'à la maquette : pointillés, comme dans le pied de l'administration. */
function MenuMaquette({ situations: proposees }: { situations: (keyof typeof SITUATIONS_ENTREE)[] }) {
  const { situations } = useMaquette();
  const { chemin } = useRoute();
  const basculer = (s: Situation) => {
    const suite = situations.includes(s) ? [] : [s];
    montrerSituations(suite);
    remplacer(suite.length ? `${chemin}?montrer=${suite.join(",")}` : chemin);
  };
  return (
    <div className="relative z-1 flex justify-center px-4 pb-3">
      <DropdownMenu>
        <DropdownMenu.Trigger
          render={<button type="button" className="inline-flex cursor-pointer items-center gap-1.5 rounded-md border border-dashed border-kumo-line bg-kumo-canvas px-2 py-1 text-xs text-kumo-subtle hover:text-kumo-default focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none"><FlaskIcon size={13} />Maquette</button>}
        />
        <DropdownMenu.Content align="center" className="min-w-72">
          <DropdownMenu.Group>
            <DropdownMenu.Label>Situations à montrer</DropdownMenu.Label>
            {proposees.map((s) => <DropdownMenu.CheckboxItem key={s} checked={situations.includes(s)} onCheckedChange={() => basculer(s)}>{SITUATIONS_ENTREE[s]}</DropdownMenu.CheckboxItem>)}
          </DropdownMenu.Group>
          <DropdownMenu.Separator />
          <DropdownMenu.LinkItem href={lien("/")}>Aller à l’administration</DropdownMenu.LinkItem>
        </DropdownMenu.Content>
      </DropdownMenu>
    </div>
  );
}

/** Filets de guidage et petits carrés aux croisements. */
function Guides() {
  const carre = "absolute size-2 rounded-[2px] bg-kumo-canvas ring ring-kumo-line";
  return (
    <div aria-hidden="true" className="pointer-events-none absolute inset-0 max-lg:hidden">
      <div className="absolute top-[58px] left-1/2 h-px w-screen -translate-x-1/2 border-t border-dashed border-kumo-line" />
      <div className="absolute top-[-58px] left-[calc(50%-298px)] h-[max(100%,100dvh)] border-l border-dashed border-kumo-line" />
      <div className="absolute top-[-58px] left-[calc(50%+298px)] h-[max(100%,100dvh)] border-l border-dashed border-kumo-line" />
      <span className={cn(carre, "top-[54px] left-[calc(50%-302px)]")} />
      <span className={cn(carre, "top-[54px] left-[calc(50%+294px)]")} />
    </div>
  );
}

export function CarteChoix({ titre, texte, children }: { titre: ReactNode; texte?: ReactNode; children?: ReactNode }) {
  const reference = useRef<HTMLHeadingElement>(null);
  // Place le lecteur d'écran et le clavier au début de la nouvelle étape : le focus appartient au navigateur.
  useEffect(() => { reference.current?.focus({ preventScroll: true }); }, [titre]);
  return (
    <section className="rounded-2xl bg-kumo-base p-5 ring ring-kumo-line sm:p-7">
      <h2 ref={reference} tabIndex={-1} className="m-0 text-lg leading-6 font-semibold text-kumo-default outline-none">{titre}</h2>
      {texte && <p className="mt-1 mb-0 text-base text-pretty text-kumo-subtle">{texte}</p>}
      {children && <div className="mt-6">{children}</div>}
    </section>
  );
}

export function Choix({ icone, titre, texte, choisi, surClic }: { icone: ReactNode; titre: ReactNode; texte?: ReactNode; choisi?: boolean; surClic: () => void }) {
  return (
    <li>
      <button
        type="button" aria-current={choisi ? "true" : undefined} onClick={surClic}
        className={cn("group flex w-full cursor-pointer items-center gap-3.5 rounded-xl bg-kumo-base px-3.5 py-3.5 text-left ring ring-kumo-line transition-colors hover:bg-kumo-tint focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none", choisi && "ring-2 ring-kumo-contrast")}
      >
        {icone}
        <span className="min-w-0 flex-1">
          <span className="block text-base font-medium text-kumo-default">{titre}</span>
          {texte && <span className="mt-0.5 block text-sm text-pretty text-kumo-subtle">{texte}</span>}
        </span>
        <CaretRightIcon size={14} className="shrink-0 text-kumo-subtle transition-transform group-hover:translate-x-0.5" />
      </button>
    </li>
  );
}

export function Repere({ etapes, etape }: { etapes: { titre: string; valeur?: string | undefined; chemin: string }[]; etape: number }) {
  return (
    <>
      <p className="m-0 text-sm text-kumo-subtle lg:hidden">{etape < etapes.length ? `Étape ${etape + 1} sur ${etapes.length} : ${etapes[etape]!.titre.toLowerCase()}` : "Terminé"}</p>
      <ol aria-label="Étapes" className="m-0 hidden list-none flex-col gap-3.5 p-0 text-sm lg:flex">
        {etapes.map((e, i) => {
          const faite = i < etape;
          const contenu = (
            <>
              <span className="mt-[5px] flex size-2.5 shrink-0 items-center justify-center">
                {faite ? <CheckIcon size={12} weight="bold" className="text-kumo-subtle" /> : <span className={cn("size-1.5 rounded-full", i === etape ? "bg-kumo-contrast" : "bg-kumo-fill")} />}
              </span>
              <span className="min-w-0">
                <span className={cn("block leading-5", i === etape ? "font-medium text-kumo-default" : "text-kumo-subtle", faite && "group-hover:underline")}>{e.titre}</span>
                {faite && e.valeur && <span className="block break-words text-kumo-default">{e.valeur}</span>}
              </span>
            </>
          );
          return (
            <li key={e.titre} aria-current={i === etape ? "step" : undefined}>
              {faite && etape < etapes.length ? <a href={lien(e.chemin)} className="group flex gap-2.5 rounded no-underline focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none">{contenu}</a> : <span className="flex gap-2.5">{contenu}</span>}
            </li>
          );
        })}
      </ol>
    </>
  );
}
