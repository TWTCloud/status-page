import { cn } from "@cloudflare/kumo";
import { useId, useState } from "react";
import type { Mesure, Periode } from "./donnees.ts";

const L = 720;
const H = 200;
const MARGE = { haut: 8, bas: 2, gauche: 0, droite: 4 };

const heure = new Intl.DateTimeFormat("fr-FR", { hour: "2-digit", minute: "2-digit", timeZone: "Europe/Paris" });
const jour = new Intl.DateTimeFormat("fr-FR", { day: "numeric", month: "short", timeZone: "Europe/Paris" });
const complet = new Intl.DateTimeFormat("fr-FR", { day: "numeric", month: "long", hour: "2-digit", minute: "2-digit", timeZone: "Europe/Paris" });

/** Une graduation ronde au-dessus du maximum. */
function plafond(max: number) {
  const pas = [1, 2, 2.5, 5, 10].map((k) => k * 10 ** Math.floor(Math.log10(max / 4)));
  const p = pas.find((x) => x * 4 >= max) ?? max / 4;
  return p * 4;
}

export const duree = (ms: number) => (ms >= 1000 ? `${(ms / 1000).toLocaleString("fr-FR", { maximumFractionDigits: 1 })} s` : `${ms} ms`);

/** Temps de réponse. La ligne est à l'encre du texte : le bleu est réservé aux actions, le rouge aux pannes. */
export function CourbeReponse({ mesures, periode }: { mesures: Mesure[]; periode: Periode }) {
  const [vise, setVise] = useState<number | null>(null);
  const id = useId();
  const valeurs = mesures.flatMap((m) => (m.ms === null ? [] : [m.ms]));
  const max = plafond(Math.max(4, ...valeurs));
  const x = (i: number) => MARGE.gauche + (i / (mesures.length - 1)) * (L - MARGE.gauche - MARGE.droite);
  const y = (ms: number) => MARGE.haut + (1 - ms / max) * (H - MARGE.haut - MARGE.bas);
  const base = H - MARGE.bas;
  let trace = "";
  mesures.forEach((m, i) => {
    if (m.ms !== null) trace += `${i === 0 || mesures[i - 1]?.ms === null ? "M" : "L"}${x(i).toFixed(1)} ${y(m.ms).toFixed(1)}`;
  });
  const reperes = [0, 1, 2, 3, 4].map((i) => Math.round((i / 4) * (mesures.length - 1)));
  const m = vise === null ? undefined : mesures[vise];
  const moyenne = valeurs.length ? Math.round(valeurs.reduce((a, b) => a + b, 0) / valeurs.length) : null;
  const viser = (clientX: number, zone: SVGSVGElement) => {
    const r = zone.getBoundingClientRect();
    const part = (((clientX - r.left) / r.width) * L - MARGE.gauche) / (L - MARGE.gauche - MARGE.droite);
    setVise(Math.min(mesures.length - 1, Math.max(0, Math.round(part * (mesures.length - 1)))));
  };
  return (
    <figure className="m-0">
      <div className="relative ml-13 h-40 sm:h-48">
        <svg
          viewBox={`0 0 ${L} ${H}`}
          className="block h-full w-full touch-pan-y rounded focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none"
          preserveAspectRatio="none"
          role="img"
          aria-labelledby={id}
          tabIndex={0}
          onPointerMove={(e) => viser(e.clientX, e.currentTarget)}
          onPointerLeave={() => setVise(null)}
          onBlur={() => setVise(null)}
          onKeyDown={(e) => {
            if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
            e.preventDefault();
            setVise((v) => Math.min(mesures.length - 1, Math.max(0, (v ?? mesures.length - 1) + (e.key === "ArrowLeft" ? -1 : 1))));
          }}
        >
          {[0, 1, 2, 3, 4].map((i) => (
            <line key={i} x1={MARGE.gauche} x2={L - MARGE.droite} y1={y((max / 4) * i)} y2={y((max / 4) * i)} className={i === 0 ? "stroke-kumo-line" : "stroke-kumo-hairline"} vectorEffect="non-scaling-stroke" />
          ))}
          {mesures.map((p, i) => p.panne && <rect key={i} x={x(i) - 4} width={8} y={MARGE.haut} height={base - MARGE.haut} className="fill-kumo-danger/25" />)}
          <path d={trace} fill="none" className="stroke-kumo-contrast" strokeWidth={1.75} strokeLinejoin="round" strokeLinecap="round" vectorEffect="non-scaling-stroke" />
          {vise !== null && <line x1={x(vise)} x2={x(vise)} y1={MARGE.haut} y2={base} className="stroke-kumo-line" strokeWidth={1.5} vectorEffect="non-scaling-stroke" />}
        </svg>
        {[1, 2, 3, 4].map((i) => (
          <span key={i} className="chiffres pointer-events-none absolute -left-13 w-11 -translate-y-1/2 text-right text-xs whitespace-nowrap text-kumo-subtle" style={{ top: `${(y((max / 4) * i) / H) * 100}%` }}>{duree((max / 4) * i)}</span>
        ))}
        {m && vise !== null && (
          <>
            {m.ms !== null && <span className="pointer-events-none absolute size-2.5 -translate-1/2 rounded-full bg-kumo-contrast ring-2 ring-kumo-base" style={{ left: `${(x(vise) / L) * 100}%`, top: `${(y(m.ms) / H) * 100}%` }} />}
            <span role="status" className={cn("pointer-events-none absolute top-0 z-1 rounded-md bg-kumo-base px-2.5 py-1.5 text-xs whitespace-nowrap shadow-sm ring ring-kumo-line", vise > mesures.length / 2 ? "-translate-x-[calc(100%+10px)]" : "translate-x-2.5")} style={{ left: `${(x(vise) / L) * 100}%` }}>
              <span className="chiffres block text-sm font-medium text-kumo-default">{m.panne ? "En panne" : m.ms === null ? "Pas de mesure" : duree(m.ms)}</span>
              <span className="text-kumo-subtle">{complet.format(m.t)}</span>
            </span>
          </>
        )}
      </div>
      <div aria-hidden="true" className="relative mt-1.5 ml-13 h-4 text-xs text-kumo-subtle">
          {reperes.map((r, i) => <span key={r} className={cn("chiffres absolute whitespace-nowrap", i === reperes.length - 1 ? "-translate-x-full" : i > 0 && "-translate-x-1/2", i % 2 === 1 && "max-sm:hidden")} style={{ left: `${(x(r) / L) * 100}%` }}>{(periode === "24h" ? heure : jour).format(mesures[r]!.t)}</span>)}
      </div>
      <figcaption id={id} className="mt-3 text-sm text-kumo-subtle">
        {moyenne === null ? "Aucune mesure sur cette période." : <>Moyenne <span className="chiffres text-kumo-default">{duree(moyenne)}</span>, maximum <span className="chiffres text-kumo-default">{duree(Math.max(...valeurs))}</span>.</>}
      </figcaption>
    </figure>
  );
}
