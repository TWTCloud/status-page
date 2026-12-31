/** Response time over a period, drawn in SVG from the server's measurement intervals. */
import { Button, Table, cn } from "@cloudflare/kumo";
import { useId, useState } from "react";
import { date, dateTime, dayMonth, milliseconds, number, percent, time } from "../format.ts";
import { t } from "../i18n.ts";

export type Period = "24h" | "7d" | "30d" | "1y";

export interface Bucket {
  timestamp: number;
  up: number;
  down: number;
  maintenance: number;
  /** A ratio between 0 and 1. */
  uptime: number | null;
  ping_avg: number | null;
  ping_min: number | null;
  ping_max: number | null;
}

export interface Summary {
  period: Period;
  uptime: number | null;
  average: number | null;
  peak: number | null;
}

export interface ShortHistory {
  since_creation: boolean;
  checks: number;
}

export const historyName = (history: ShortHistory): string => history.since_creation
  ? t("Depuis la création", "Since creation")
  : t("Mesures disponibles", "Available measurements");

export const periodName = (period: Period): string =>
  ({ "24h": t("24 heures", "24 hours"), "7d": t("7 jours", "7 days"), "30d": t("30 jours", "30 days"), "1y": t("Un an", "One year") })[period];

export const latency = (ms: number | null): string => (ms !== null && ms >= 1000 ? `${number(ms / 1000, 1)} s` : milliseconds(ms));

export const ratio = (value: number | null | undefined): string => percent(value === null || value === undefined ? null : value * 100);

const WIDTH = 720;
const HEIGHT = 200;
const TOP = 8;
const BOTTOM = 2;
const RIGHT = 4;
const BASE = HEIGHT - BOTTOM;
const MAX_POINTS = 360;

interface Point {
  at: number;
  ms: number | null;
  down: boolean;
}

/** Neighbouring intervals are merged: the drawing has no room for one point per minute. */
function toPoints(buckets: Bucket[]): Point[] {
  const size = Math.max(1, Math.ceil(buckets.length / MAX_POINTS));
  const points: Point[] = [];
  for (let start = 0; start < buckets.length; start += size) {
    const slice = buckets.slice(start, start + size);
    let sum = 0;
    let weight = 0;
    for (const bucket of slice) {
      if (bucket.ping_avg === null) continue;
      const checks = bucket.up || 1;
      sum += bucket.ping_avg * checks;
      weight += checks;
    }
    points.push({ at: (slice[0] as Bucket).timestamp, ms: weight ? sum / weight : null, down: slice.some((bucket) => bucket.down > 0) });
  }
  return points;
}

/** A round scale above the highest value. */
function ceiling(max: number): number {
  const magnitude = 10 ** Math.floor(Math.log10(max / 4));
  const step = [1, 2, 2.5, 5, 10].map((k) => k * magnitude).find((candidate) => candidate * 4 >= max) ?? max / 4;
  return step * 4;
}

export function ResponseChart({ buckets, period, average, peak }: { buckets: Bucket[]; period: Period; average: number | null; peak: number | null }) {
  const [aimed, setAimed] = useState<number | null>(null);
  const caption = useId();
  const points = toPoints(buckets);
  const measured = points.filter((point) => point.ms !== null);
  if (measured.length === 0)
    return <p className="m-0 py-8 text-center text-base text-kumo-subtle">{t("Aucune mesure du temps de réponse sur cette période.", "No response time was measured over this period.")}</p>;

  const first = points[0]?.at ?? 0;
  const span = Math.max(1, (points.at(-1)?.at ?? 0) - first);
  const max = ceiling(Math.max(4, ...measured.map((point) => point.ms ?? 0)));
  const x = (at: number) => ((at - first) / span) * (WIDTH - RIGHT);
  const y = (ms: number) => TOP + (1 - ms / max) * (BASE - TOP);

  // Checks may be rarer than the intervals: the line breaks only on a gap well above their usual spacing.
  const spacings = measured.slice(1).map((point, i) => point.at - (measured[i] as Point).at).sort((a, b) => a - b);
  const limit = (spacings[Math.floor(spacings.length / 2)] ?? span) * 2.5;
  let path = "";
  let previous: Point | undefined;
  let broken = true;
  for (const point of points) {
    if (point.ms === null) {
      if (point.down) broken = true;
      continue;
    }
    const move = broken || !previous || point.at - previous.at > limit;
    // `h0` leaves a dot where a measure has no neighbour to join.
    path += `${move ? "M" : "L"}${x(point.at).toFixed(1)} ${y(point.ms).toFixed(1)}${move ? "h0" : ""}`;
    previous = point;
    broken = false;
  }

  const aim = (clientX: number, zone: SVGSVGElement) => {
    const box = zone.getBoundingClientRect();
    const at = first + (((clientX - box.left) / box.width) * WIDTH * span) / (WIDTH - RIGHT);
    let nearest = 0;
    points.forEach((point, i) => {
      if (Math.abs(point.at - at) < Math.abs((points[nearest] as Point).at - at)) nearest = i;
    });
    setAimed(nearest);
  };
  const focus = aimed === null ? undefined : points[aimed];
  const marks = [0, 1, 2, 3, 4];

  return (
    <figure className="m-0">
      <div className="relative ml-13 h-40 sm:h-48">
        <svg
          viewBox={`0 0 ${WIDTH} ${HEIGHT}`}
          className="block h-full w-full touch-pan-y rounded focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none"
          preserveAspectRatio="none"
          role="img"
          aria-labelledby={caption}
          tabIndex={0}
          onPointerMove={(event) => aim(event.clientX, event.currentTarget)}
          onPointerLeave={() => setAimed(null)}
          onBlur={() => setAimed(null)}
          onKeyDown={(event) => {
            if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
            event.preventDefault();
            const step = event.key === "ArrowLeft" ? -1 : 1;
            setAimed((value) => Math.min(points.length - 1, Math.max(0, (value ?? points.length - 1) + step)));
          }}
        >
          {marks.map((i) => (
            <line key={i} x1={0} x2={WIDTH - RIGHT} y1={y((max / 4) * i)} y2={y((max / 4) * i)} className={i === 0 ? "stroke-kumo-line" : "stroke-kumo-hairline"} vectorEffect="non-scaling-stroke" />
          ))}
          {points.map((point) => point.down && <rect key={point.at} x={x(point.at) - 2} width={4} y={TOP} height={BASE - TOP} className="fill-kumo-danger/25" />)}
          <path d={path} fill="none" className="stroke-kumo-contrast" strokeWidth={1.75} strokeLinejoin="round" strokeLinecap="round" vectorEffect="non-scaling-stroke" />
          {focus && <line x1={x(focus.at)} x2={x(focus.at)} y1={TOP} y2={BASE} className="stroke-kumo-line" strokeWidth={1.5} vectorEffect="non-scaling-stroke" />}
        </svg>
        {marks.slice(1).map((i) => (
          <span key={i} className="chiffres pointer-events-none absolute -left-13 w-11 -translate-y-1/2 text-right text-xs whitespace-nowrap text-kumo-subtle" style={{ top: `${(y((max / 4) * i) / HEIGHT) * 100}%` }}>{latency((max / 4) * i)}</span>
        ))}
        {focus && (
          <>
            {focus.ms !== null && <span className="pointer-events-none absolute size-2.5 -translate-1/2 rounded-full bg-kumo-contrast ring-2 ring-kumo-base" style={{ left: `${(x(focus.at) / WIDTH) * 100}%`, top: `${(y(focus.ms) / HEIGHT) * 100}%` }} />}
            <span role="status" className={cn("pointer-events-none absolute top-0 z-1 rounded-md bg-kumo-base px-2.5 py-1.5 text-xs whitespace-nowrap shadow-sm ring ring-kumo-line", focus.at - first > span / 2 ? "-translate-x-[calc(100%+10px)]" : "translate-x-2.5")} style={{ left: `${(x(focus.at) / WIDTH) * 100}%` }}>
              <span className="chiffres block text-sm font-medium text-kumo-default">
                {focus.ms !== null ? latency(focus.ms) : focus.down ? t("En panne", "Down") : t("Pas de mesure", "No measure")}
                {focus.ms !== null && focus.down ? t(", avec des échecs", ", with failures") : ""}
              </span>
              <span className="text-kumo-subtle">{period === "1y" ? date(focus.at) : dateTime(focus.at)}</span>
            </span>
          </>
        )}
      </div>
      <div aria-hidden="true" className="relative mt-1.5 ml-13 h-4 text-xs text-kumo-subtle">
        {marks.map((i) => {
          const at = first + (span * i) / 4;
          return (
            <span key={i} className={cn("chiffres absolute whitespace-nowrap", i === 4 ? "-translate-x-full" : i > 0 && "-translate-x-1/2", i % 2 === 1 && "max-sm:hidden")} style={{ left: `${(x(at) / WIDTH) * 100}%` }}>
              {(period === "24h" ? time : dayMonth)(at)}
            </span>
          );
        })}
      </div>
      <figcaption id={caption} className="mt-3 text-sm text-kumo-subtle">
        {t("Temps de réponse moyen ", "Average response time ")}<span className="chiffres text-kumo-default">{latency(average)}</span>
        {t(", maximum ", ", maximum ")}<span className="chiffres text-kumo-default">{latency(peak)}</span>.
      </figcaption>
    </figure>
  );
}

const SHOWN = 50;

/** The figures behind the chart, as tables. */
export function Measures({ summaries, buckets, period, shortHistory }: { summaries: Summary[]; buckets: Bucket[]; period: Period; shortHistory: ShortHistory | null }) {
  const [shown, setShown] = useState(SHOWN);
  const measured = buckets.filter((bucket) => bucket.up > 0 || bucket.down > 0).reverse();
  return (
    <>
      <div className="overflow-x-auto">
        <Table className="tableau">
          <Table.Header variant="compact">
            <Table.Row>
              <Table.Head>{t("Période", "Period")}</Table.Head>
              {shortHistory ? <Table.Head>{t("Vérifications", "Checks")}</Table.Head> : (
                <>
                  <Table.Head>{t("Réponse moyenne", "Average response")}</Table.Head>
                  <Table.Head>{t("Pic", "Peak")}</Table.Head>
                  <Table.Head>{t("Disponibilité", "Uptime")}</Table.Head>
                </>
              )}
            </Table.Row>
          </Table.Header>
          <Table.Body>
            {shortHistory ? (
              <Table.Row>
                <Table.Cell>{historyName(shortHistory)}</Table.Cell>
                <Table.Cell><span className="chiffres">{number(shortHistory.checks)}</span></Table.Cell>
              </Table.Row>
            ) : summaries.map((summary) => (
              <Table.Row key={summary.period}>
                <Table.Cell>{periodName(summary.period)}</Table.Cell>
                <Table.Cell><span className="chiffres">{latency(summary.average)}</span></Table.Cell>
                <Table.Cell><span className="chiffres">{latency(summary.peak)}</span></Table.Cell>
                <Table.Cell><span className="chiffres">{ratio(summary.uptime)}</span></Table.Cell>
              </Table.Row>
            ))}
          </Table.Body>
        </Table>
      </div>
      {measured.length === 0 ? (
        <p className="m-0 text-sm text-kumo-subtle">{t("Aucune mesure enregistrée pour cette période.", "Nothing was measured over this period.")}</p>
      ) : (
        <div className="overflow-x-auto">
          <Table className="tableau">
            <Table.Header variant="compact">
              <Table.Row>
                <Table.Head>{t("Date", "Date")}</Table.Head>
                <Table.Head>{t("Réponse moyenne", "Average response")}</Table.Head>
                <Table.Head>{t("Disponibilité", "Uptime")}</Table.Head>
              </Table.Row>
            </Table.Header>
            <Table.Body>
              {measured.slice(0, shown).map((bucket) => (
                <Table.Row key={bucket.timestamp}>
                  <Table.Cell><span className="chiffres whitespace-nowrap">{period === "1y" ? date(bucket.timestamp) : dateTime(bucket.timestamp)}</span></Table.Cell>
                  <Table.Cell><span className="chiffres">{latency(bucket.ping_avg)}</span></Table.Cell>
                  <Table.Cell><span className="chiffres">{ratio(bucket.uptime)}</span></Table.Cell>
                </Table.Row>
              ))}
            </Table.Body>
          </Table>
        </div>
      )}
      {measured.length > shown && <Button size="sm" variant="ghost" className="self-start" onClick={() => setShown(shown + SHOWN)}>{t("Afficher les précédentes", "Show older ones")}</Button>}
    </>
  );
}
