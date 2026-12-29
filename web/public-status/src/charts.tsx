/** The two drawings of a service: one bar per day, and its response times. */
import type { CSSProperties } from "preact";
import { responseLine, responseValues, type Period, type ResponseSeries } from "./appearance.ts";
import { useKept, usePage } from "./context.ts";
import { Chevron, Choice, Fold } from "./kit.tsx";
import { useScrubber } from "./scrubber.ts";
import { componentTone } from "./states.ts";
import type { Day } from "./types.ts";

/** Where a tooltip points. Set by script, so the CSP allows it. */
const place = (percent: number) => ({ "--place": `${percent}%` }) as CSSProperties;

/** Shapes, sizes and colours: `docs/plans/2026-12-23-public-page-appearance.md`. */
export function DailyBars({ name, days }: { name: string; days: Day[] }) {
  const { copy, format } = usePage();
  const { index, open, area, input } = useScrubber(days.length);
  const day = days[index]!;
  const uptime = day.uptime_percent == null ? copy.unknownAvailability : copy.measuredAvailability(format.percent(day.uptime_percent));
  // Old days keep their availability but not the duration of their outages.
  const failed = day.downtime_minutes == null ? (day.uptime_percent ?? 100) < 100 : day.downtime_minutes > 0;
  const duration = day.downtime_minutes == null ? copy.unknownDuration : `${day.downtime_minutes} min`;
  const measures = failed ? [uptime, `${copy.downtime} · ${duration}`] : [uptime];
  const date = format.fullDate(day.date);
  const state = copy.component[day.status];
  const incidents = day.incidents.map((incident) => incident.name).join(", ") || copy.noEvents;
  return (
    <div class="scrubber" {...area}>
      <div class={open ? "daily-bars is-open" : "daily-bars"} aria-hidden="true">
        {days.map((each, position) => (
          <span key={each.date} data-tone={componentTone[each.status]} class={["day-bar", each.incidents.length && "has-incident", open && position === index && "is-selected"].filter(Boolean).join(" ")} />
        ))}
      </div>
      <input {...input} class="day-input" aria-label={`${copy.dailyAvailability} · ${name}`} aria-valuetext={[date, state, ...measures, incidents].join(". ")} />
      {open && (
        <div class="tooltip day-tooltip" aria-hidden="true" style={place((100 * (index + 0.5)) / days.length)}>
          <strong>{date}</strong>
          <span class="component-state"><i class="state-dot" data-tone={componentTone[day.status]} />{state}</span>
          <span>{measures.join(" · ")}</span>
          <span>{incidents}</span>
        </div>
      )}
    </div>
  );
}

/* --------------------------------------------------------------- Response times */

const plot = { width: 720, height: 160, top: 8, bottom: 158 };
/** A mark every six hours, two days or thirty days. */
const marks: Record<Period, number> = { "24h": 6, "7d": 48, "90d": 30 };
const periods = Object.keys(marks) as Period[];

/** A round scale above the highest measurement, as in the console. */
function ceiling(highest: number): number {
  const magnitude = 10 ** Math.floor(Math.log10(highest / 4));
  return 4 * magnitude * ([1, 2, 2.5, 5, 10].find((step) => step * magnitude * 4 >= highest) ?? 10);
}

export function ResponseTime({ id, name, series }: { id: string; name: string; series: ResponseSeries }) {
  const { copy, format } = usePage();
  const [open, setOpen] = useKept(`response:${id}`, false);
  const [listed, list] = useKept(`measurements:${id}`, false);
  const [period, setPeriod] = useKept<Period>(`period:${id}`, "24h");
  const { start, step, values } = responseValues(series, period);
  const at = (index: number) => (start + index * step) * 1000;
  const label = (index: number) => (period === "90d" ? format.yearDate(at(index)) : `${format.dateTime(at(index))}\u00a0UTC`);
  const read = (value: number | null) => (value === null ? copy.missingResponse : format.milliseconds(value));
  const measured = values.filter((value) => value !== null);
  return (
    <Fold class="response-time" open={open} onToggle={setOpen} summary={<><Chevron /><span>{copy.responseTime}<span class="sr-only"> · {name}</span></span></>}>
      {open && (
        <div class="response-time-body">
          <div class="response-time-heading">
            <Choice joined name={`period-${id}`} legend={`${copy.responsePeriod} · ${name}`} value={period} onChange={setPeriod}
              options={periods.map((value) => ({ value, label: value === "24h" ? copy.hours(24) : copy.days(value === "7d" ? 7 : 90) }))} />
            <p class="meta">{label(0)}{copy.until}<span class="unbroken">{label(values.length - 1)}</span></p>
          </div>
          {measured.length === 0
            ? <p class="meta">{copy.noResponseValues}</p>
            : <ResponseChart key={period} name={name} values={values} highest={ceiling(Math.max(4, ...measured))} label={label} read={read} marks={marks[period]} mark={(index) => format[period === "24h" ? "clock" : "shortDate"](at(index))} />}
          <Fold class="response-time-measurements" open={listed} onToggle={list} summary={<><Chevron /><span>{copy.responseValues}</span></>}>
            {listed && <ul role="list">{values.map((value, index) => <li key={index}><time dateTime={new Date(at(index)).toISOString()}>{label(index)}</time><span>{read(value)}</span></li>)}</ul>}
          </Fold>
        </div>
      )}
    </Fold>
  );
}

interface ResponseChartProps {
  name: string;
  values: (number | null)[];
  highest: number;
  label: (index: number) => string;
  read: (value: number | null) => string;
  marks: number;
  mark: (index: number) => string;
}
function ResponseChart({ name, values, highest, label, read, marks: every, mark }: ResponseChartProps) {
  const { copy, format } = usePage();
  const { index, open, area, input } = useScrubber(values.length);
  // Each measurement stands in the middle of its slot, where the scrubber reads it.
  const across = (position: number) => (position + 0.5) / values.length;
  const y = (value: number) => plot.top + (1 - value / highest) * (plot.bottom - plot.top);
  const value = values[index]!;
  const left = across(index) * 100;
  const line = responseLine(values, (position) => across(position) * plot.width, y);
  return (
    <div class="response-time-chart">
      <div class="scrubber" {...area}>
        <svg viewBox={`0 0 ${plot.width} ${plot.height}`} preserveAspectRatio="none" aria-hidden="true">
          {[0, 1, 2, 3, 4].map((step) => <path key={step} class={step ? "grid" : "axis"} d={`M0 ${y((highest / 4) * step)}H${plot.width}`} />)}
          <path class="line" d={line} />
          {open && <path class="axis" d={`M${across(index) * plot.width} ${plot.top}V${plot.bottom}`} />}
        </svg>
        {open && value !== null && <span class="reading" style={{ left: `${left}%`, top: `${(y(value) / plot.height) * 100}%` }} />}
        <input {...input} class="day-input" aria-label={`${copy.responseTime} · ${name}`} aria-valuetext={`${label(index)}. ${read(value)}`} />
        {open && <div class="tooltip" aria-hidden="true" style={place(left)}><strong>{read(value)}</strong><span>{label(index)}</span></div>}
      </div>
      <div class="scale" aria-hidden="true">{[4, 2, 0].map((step) => <span key={step}>{format.milliseconds((highest / 4) * step)}</span>)}</div>
      <div class="dates" aria-hidden="true">
        {Array.from({ length: Math.ceil(values.length / every) }, (_, position) => <span key={position} style={{ inlineSize: `${(every / values.length) * 100}%` }}>{mark(position * every)}</span>)}
      </div>
    </div>
  );
}
