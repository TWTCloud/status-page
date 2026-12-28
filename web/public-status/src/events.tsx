/** Incidents and maintenances: in the overview, in the history and on their own page. */
import { useState } from "preact/hooks";
import { usePage } from "./context.ts";
import { elapsed } from "./format.ts";
import { FrozenNotice, Hero, Time } from "./frame.tsx";
import { Button, Chevron, DateField, Empty, Icon, Surface, Tag } from "./kit.tsx";
import type { Reading } from "./reader.ts";
import type { ArchiveFilter } from "./route.ts";
import { eventLook, eventTone, steps } from "./states.ts";
import type { EventState, PublicEvent } from "./types.ts";

function EventTag({ status }: { status: EventState }) {
  const { copy } = usePage();
  return <Tag><i class="tag-dot" data-tone={eventLook[status][0]} aria-hidden="true" />{copy.event[status]}</Tag>;
}

function EventLink({ event }: { event: PublicEvent }) {
  const href = usePage().link.event(event.id);
  return href ? <a href={href}>{event.name}</a> : <span>{event.name}</span>;
}

/** When it happened, or when it is planned: the day once if it starts and ends the same day. */
function EventWhen({ event: { created_at: created, scheduled_for: from, scheduled_until: until } }: { event: PublicEvent }) {
  const { copy } = usePage();
  if (!from || !until) return <Time value={created} />;
  if (from.slice(0, 10) !== until.slice(0, 10)) return <span>{copy.from} <Time value={from} /> {copy.to.toLowerCase()} <Time value={until} /></span>;
  return <span><Time value={from.slice(0, 10)} as="yearDate" utc={false} />{copy.timeOn}<Time value={from} as="clock" />{copy.until}<Time value={until} as="clock" /></span>;
}

function Affected({ event, states }: { event: PublicEvent; states?: boolean }) {
  const { copy } = usePage();
  if (!event.components.length) return null;
  const names = event.components.map(({ name, status }) => (states ? `${name} (${copy.component[status]})` : name));
  return <p class="affected"><strong>{copy.affected}</strong> · {names.join(", ")}</p>;
}

/** Incidents and maintenances of the moment, with their latest message. */
export function EventCards({ title, events }: { title: string; events: PublicEvent[] }) {
  if (!events.length) return null;
  return <section class="page-section"><h2>{title}</h2>{events.map((event) => <Surface key={event.id}><EventCard event={event} /></Surface>)}</section>;
}

function EventCard({ event }: { event: PublicEvent }) {
  const { copy, format, link, now } = usePage();
  const latest = event.incident_updates[0];
  const href = link.event(event.id);
  return (
    <article class="event-card" data-key={`event:${event.id}`}>
      <div class="event-heading"><h3><EventLink event={event} /></h3><EventTag status={event.status} /></div>
      {event.scheduled_for && <p class="event-dates"><EventWhen event={event} /></p>}
      {latest && <p class="event-excerpt prose">{latest.body}</p>}
      {latest && <p class="meta">{copy.updatedAt} <Time value={latest.display_at} />{now !== null && <> · <span class="unbroken">{format.ago(latest.display_at, now)}</span></>}</p>}
      {event.status !== "scheduled" && <Steps event={event} />}
      <div class="event-footer">
        <Affected event={event} />
        {href && <a class="more" href={href}>{copy.timeline}<span class="sr-only"> · {event.name}</span><Chevron /></a>}
      </div>
    </article>
  );
}

/** How far it is, and since when: the time each step was first announced. */
function Steps({ event }: { event: PublicEvent }) {
  const { copy } = usePage();
  const order = steps[event.scheduled_for ? "maintenance" : "incident"];
  const current = order.indexOf(event.status);
  const latestDay = event.incident_updates[0]?.display_at.slice(0, 10);
  return (
    <ol class="steps" role="list" data-step={current}>
      {order.map((step, index) => {
        const first = index <= current && event.incident_updates.findLast((update) => update.status === step);
        const sameDay = first && first.display_at.slice(0, 10) === latestDay;
        return (
          <li key={step} data-done={index <= current ? "" : undefined} aria-current={index === current ? "step" : undefined}>
            <span>{copy.event[step]}</span>
            {first && <Time value={first.display_at} as={sameDay ? "clock" : "shortDate"} utc={sameDay} />}
          </li>
        );
      })}
    </ol>
  );
}

/** The published messages, newest first. */
function Timeline({ event, heading: Heading }: { event: PublicEvent; heading: "h3" | "h4" }) {
  const { copy } = usePage();
  return (
    <ol class="timeline" role="list" aria-label={copy.updateOrder}>
      {event.incident_updates.map((update) => {
        const [tone, icon] = eventLook[update.status];
        return (
          <li key={update.id} class="timeline-step" data-key={`update:${update.id}`}>
            <span class="timeline-marker" data-tone={tone} aria-hidden="true"><Icon name={icon} /></span>
            <Heading>{copy.event[update.status]}</Heading>
            <div class="meta"><Time value={update.display_at} />{update.automatic && <> · {copy.automatic}</>}</div>
            <p class="prose">{update.body}</p>
          </li>
        );
      })}
    </ol>
  );
}

function EventReport({ event: { report, resolved_at: resolved } }: { event: PublicEvent }) {
  const { copy } = usePage();
  if (!report || !resolved) return null;
  const fields = Object.keys(copy.report.fields) as (keyof typeof copy.report.fields)[];
  return (
    <section class="event-report" aria-labelledby="report-title">
      <div>
        <h2 id="report-title">{copy.report.title}</h2>
        <p class="meta"><span>{copy.report.ended} <Time value={resolved} /></span><span>{copy.report.duration} · {elapsed(report.duration_seconds, copy)}</span></p>
      </div>
      <dl>{fields.filter((field) => report[field]).map((field) => <div key={field}><dt>{copy.report.fields[field]}</dt><dd class="prose">{report[field]}</dd></div>)}</dl>
    </section>
  );
}

/** Once the incident is over, its report answers in full: it comes before the timeline. */
export function Detail({ event, frozen }: Extract<Reading, { screen: "detail" }>) {
  const { copy, link } = usePage();
  return (
    <>
      <Hero tone={eventTone(event)}>
        {frozen && <FrozenNotice frozen={frozen} />}
        <a class="back" href={link.history}><Chevron back />{copy.archiveTitle}</a>
        <h1 class="title">{event.name}</h1>
        <p class="event-facts"><EventTag status={event.status} /><EventWhen event={event} /><span>{copy.impact[event.impact]}</span></p>
        <Affected event={event} states />
      </Hero>
      <div class="wrap body">
        {event.report && event.resolved_at && <Surface><EventReport event={event} /></Surface>}
        <section class="event-timeline"><h2>{copy.timeline}</h2><Timeline event={event} heading="h3" /></section>
      </div>
    </>
  );
}

/* ---------------------------------------------------------------------- History */

const eventDate = (event: PublicEvent) => event.scheduled_for ?? event.created_at;

function byDay(events: PublicEvent[], from: string, to: string): [string, PublicEvent[]][] {
  const days = new Map<string, PublicEvent[]>();
  for (const event of events.sort((a, b) => Date.parse(eventDate(b)) - Date.parse(eventDate(a)))) {
    const day = eventDate(event).slice(0, 10);
    if ((from && day < from) || (to && day > to)) continue;
    days.set(day, [...(days.get(day) ?? []), event]);
  }
  return [...days];
}

export function History({ archive, ongoing, frozen, filter }: Extract<Reading, { screen: "archive" }> & { filter: ArchiveFilter }) {
  const { copy, link } = usePage();
  const { from, to, cursor } = filter;
  const next = archive.next_cursor;
  const days = byDay([...archive.incidents, ...archive.scheduled_maintenances], from, to);
  const nothing = from && to && from > to ? copy.invalidRange : next || cursor ? copy.emptyPage : copy.emptyPeriod;
  return (
    <div class="wrap body">
      {frozen && <FrozenNotice frozen={frozen} />}
      <div class="heading-row"><h1 class="title">{copy.archiveTitle}</h1><DateFilter from={from} to={to} /></div>
      <EventCards title={copy.activeIncidents} events={ongoing} />
      {days.length > 0 && (
        <div class="archive">
          {days.map(([day, events]) => (
            <section key={day} class="day-group" data-key={`day:${day}`}>
              <h2 class="day-heading"><Time value={day} as="yearDate" utc={false} /></h2>
              <div class="events">
                {events.map((event) => (
                  <Surface key={event.id}>
                    <article class="timeline-card" data-key={`event:${event.id}`}>
                      <div class="event-heading"><h3><EventLink event={event} /></h3><EventTag status={event.status} /></div>
                      <p class="meta"><EventWhen event={event} /></p>
                      <Affected event={event} />
                      <Timeline event={event} heading="h4" />
                    </article>
                  </Surface>
                ))}
              </div>
            </section>
          ))}
        </div>
      )}
      {!days.length && <Surface><div class="archive-empty" role="status"><Empty title={nothing} /></div></Surface>}
      {(cursor || next) && (
        <nav class="archive-pager" aria-label={copy.pagination}>
          {cursor && <Button href={link.archive({ ...filter, cursor: "" })}>{copy.firstPage}</Button>}
          {next && <Button class="archive-next" href={link.archive({ ...filter, cursor: next })}>{copy.nextPage}</Button>}
        </nav>
      )}
    </div>
  );
}

/** The browser keeps what is typed: the dates are read when the form is sent. */
function DateFilter({ from, to }: { from: string; to: string }) {
  const { copy, filterArchive } = usePage();
  const [refused, refuse] = useState(false);
  const submit = (event: SubmitEvent) => {
    event.preventDefault();
    const dates = new FormData(event.currentTarget as HTMLFormElement);
    const [start, end] = [String(dates.get("from")), String(dates.get("to"))];
    if (start && end && start > end) refuse(true);
    else filterArchive(start, end);
  };
  const invalid = refused && { "aria-invalid": true, "aria-describedby": "filter-error" };
  return (
    <form class="history-filter" aria-label={copy.dateFilter} onSubmit={submit} onInput={() => refuse(false)}>
      <DateField label={copy.from} name="from" defaultValue={from} />
      <DateField label={copy.to} name="to" defaultValue={to} {...invalid} />
      <Button submit>{copy.applyFilter}</Button>
      <p id="filter-error" role="alert">{refused && copy.invalidRange}</p>
    </form>
  );
}
