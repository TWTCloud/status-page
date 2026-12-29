/** The overview: what happens now at the top, then every service. */
import { appearance, lastDays, responseSeries } from "./appearance.ts";
import { DailyBars, ResponseTime } from "./charts.tsx";
import { useKept, usePage } from "./context.ts";
import { EventCards } from "./events.tsx";
import { FrozenNotice, Hero, Time } from "./frame.tsx";
import { Chevron, Empty, Fold, Icon, Surface, popover } from "./kit.tsx";
import type { Reading } from "./reader.ts";
import { componentStates, componentTone, healthy, pageTone, sections, stateName } from "./states.ts";
import { ConfirmSubscription } from "./subscription.tsx";
import type { Component, ResponseTimes, Series } from "./types.ts";

/** Beyond that, the list of affected services would push the explanation off the screen. */
const affectedShown = 6;

type Layout = ReturnType<typeof appearance>["layout"];
interface Measured {
  layout: Layout;
  series: Map<string, Series>;
  responseTimes: ResponseTimes | null;
}

export function Overview({ summary, history, responseTimes, frozen, token }: Extract<Reading, { screen: "summary" }> & { token: string | null }) {
  const { copy, link, narrow } = usePage();
  const { page, components, incidents, scheduled_maintenances: maintenances } = summary;
  const { barStyle, layout } = appearance(page);
  const series = (history ?? []).map((entry) => lastDays(entry, narrow ? 45 : 90));
  const days = series[0]?.days;
  const measured: Measured = { layout, series: new Map(series.map((entry) => [entry.id, entry])), responseTimes };
  // `page.updated_at` is the last edit of the page. The components hold the time of the checks.
  const checkedAt = components.map((component) => component.updated_at).sort().at(-1);
  const tone = pageTone(summary);
  return (
    <>
      <Hero tone={tone}>
        {frozen && <FrozenNotice frozen={frozen} />}
        {token && !frozen && <ConfirmSubscription key={token} token={token} page={page.name} />}
        <div class="status-banner">
          <h1 class="status-line"><Icon name={tone} filled /><span>{summary.status.description}</span></h1>
          <AffectedNow components={components} />
          {!frozen && checkedAt && <p class="checked-at">{copy.updatedAt} <Time value={checkedAt} /></p>}
        </div>
        <EventCards title={copy.activeIncidents} events={incidents} />
        <EventCards title={copy.upcomingMaintenance} events={maintenances.filter(({ status }) => status !== "scheduled")} />
      </Hero>
      <div class="wrap body">
        <EventCards title={copy.upcomingMaintenance} events={maintenances.filter(({ status }) => status === "scheduled")} />
        <section class="system-panel" data-bars={barStyle} data-layout={layout} aria-labelledby="system-title">
          <div class="system-heading">
            <h2 id="system-title">{copy.system}</h2>
            {days ? <DaysShown first={days[0]!.date} last={days.at(-1)!.date} /> : components.some(({ group, supplier }) => !group && !supplier) && <p class="meta history-unavailable">{copy.historyUnavailable}</p>}
          </div>
          <Services components={components} measured={measured} />
          <div class="system-footer">
            {days && <Legend />}
            <a class="more" href={link.history}>{copy.archiveTitle}<Chevron /></a>
          </div>
        </section>
      </div>
    </>
  );
}

/** Which services, right away: the question that follows "does it work?". */
function AffectedNow({ components }: { components: Component[] }) {
  const { copy } = usePage();
  const affected = components.filter(({ group, status }) => !group && status !== "operational");
  if (!affected.length) return null;
  const rest = affected.length - affectedShown;
  return (
    <ul class="affected-now" role="list" aria-label={copy.affected}>
      {affected.slice(0, affectedShown).map((component) => (
        <li key={component.id}><i class="state-dot" data-tone={componentTone[component.status]} aria-hidden="true" /><strong>{component.name}</strong> <span>{stateName(component, copy)}</span></li>
      ))}
      {rest > 0 && <li><span>+ {copy.componentCount(rest)}</span></li>}
    </ul>
  );
}

function DaysShown({ first, last }: { first: string; last: string }) {
  const { copy } = usePage();
  return <p class="meta period"><span class="sr-only">{copy.utcPeriod} · </span><Time value={first} as={first.slice(0, 4) === last.slice(0, 4) ? "shortDate" : "yearDate"} utc={false} />{copy.until}<Time value={last} as="yearDate" utc={false} /></p>;
}

function Legend() {
  const { copy } = usePage();
  return <ul class="legend" role="list" aria-label={copy.legend}>{componentStates.map((state) => <li key={state}><i data-tone={componentTone[state]} aria-hidden="true" />{copy.component[state]}</li>)}</ul>;
}

function Services({ components, measured }: { components: Component[]; measured: Measured }) {
  const { copy } = usePage();
  if (!components.length) return <Surface><Empty title={copy.noComponents} /></Surface>;
  const trouble = components.some((component) => !healthy(component));
  const content = sections(components).map(({ group, services }) => (group
    ? <Group key={group.id} group={group} services={services} folded={trouble && services.every(healthy)} measured={measured} />
    : services.map((service) => <Service key={service.id} service={service} measured={measured} />)));
  return measured.layout === "cards" ? <div class="component-cards">{content}</div> : <Surface>{content}</Surface>;
}

/** While something is wrong, a group where all is well folds. The names of its services stay in sight. */
function Group({ group, services, folded, measured }: { group: Component; services: Component[]; folded: boolean; measured: Measured }) {
  const { copy } = usePage();
  const [chosen, choose] = useKept<boolean | null>(`group:${group.id}`, null);
  const open = chosen ?? !folded;
  const inside = open ? copy.componentCount(services.length) : services.map(({ id, name }, index) => <span key={id} class="unbroken">{name}{index < services.length - 1 && ",\u00a0"}</span>);
  return (
    <Fold class="component-group" open={open} onToggle={choose} summary={<><span class="group-name"><strong>{group.name}</strong> <span class="meta">{inside}</span></span><StateLabel component={group} /><Chevron /></>}>
      {group.description && <p class="meta group-description">{group.description}</p>}
      <div class="group-members">{services.map((service) => <Service key={service.id} service={service} measured={measured} />)}</div>
    </Fold>
  );
}

function StateLabel({ component }: { component: Component }) {
  const { copy } = usePage();
  return <span class="component-state"><i class="state-dot" data-tone={componentTone[component.status]} aria-hidden="true" />{stateName(component, copy)}</span>;
}

function Service({ service, measured: { layout, series: all, responseTimes } }: { service: Component; measured: Measured }) {
  const { copy, format } = usePage();
  const series = all.get(service.id);
  const uptime = series?.uptime_percent;
  const availability = uptime == null ? copy.unknownAvailability : copy.availability(format.percent(uptime));
  const response = responseSeries(responseTimes, service.id);
  // The product measures nothing at a supplier: neither bars nor availability.
  const own = !service.supplier;
  const listed = layout === "list" && own;
  const content = (
    <article class={listed ? "component-row is-listed" : "component-row"} data-component={service.id} data-key={`component:${service.id}`}>
      <div class="component-heading">
        <div class="component-label">
          {listed && <i class="state-dot" data-tone={componentTone[service.status]} aria-hidden="true" />}
          <h3>{service.name}</h3>
          <Information service={service} />
        </div>
        {listed ? <span class={healthy(service) ? "sr-only" : "state-word"}>{stateName(service, copy)}</span> : <StateLabel component={service} />}
        {layout === "cards" && own && (uptime == null
          ? <p class="meta">{availability}</p>
          : <p class="component-measure"><strong><span class="sr-only">{copy.measuredAvailability("")}</span>{format.percent(uptime)}</strong><span>{copy.lastDays(series!.days.length)}</span></p>)}
      </div>
      <div class="component-body">
        {service.supplier && <Supplier supplier={service.supplier} />}
        {series && <DailyBars name={service.name} days={series.days} />}
        {layout === "legend" && own && (series
          ? <p class="chart-footer"><span>{copy.days(series.days.length)}</span><i aria-hidden="true" /><span>{availability}</span><i aria-hidden="true" /><span>{copy.today}</span></p>
          : <p class="meta">{availability}</p>)}
        {response && <ResponseTime id={service.id} name={service.name} series={response} />}
      </div>
      {listed && <p class="meta availability">{availability}</p>}
    </article>
  );
  return layout === "cards" ? <Surface>{content}</Surface> : content;
}

function Supplier({ supplier }: { supplier: NonNullable<Component["supplier"]> }) {
  const { copy } = usePage();
  return <p class="meta">{copy.supplierSource} · {supplier.name} · <span class="unbroken">{supplier.read_at ? <>{copy.supplierRead} <Time value={supplier.read_at} /></> : copy.supplierUnread}</span></p>;
}

/** The browser closes the previous one when another opens, since they share a name. */
function Information({ service }: { service: Component }) {
  const { copy } = usePage();
  const closeOnEscape = (event: KeyboardEvent) => { if (event.key === "Escape") (event.currentTarget as HTMLDetailsElement).open = false; };
  return (
    <details class="component-info" name="component-information" onKeyDown={closeOnEscape}>
      <summary aria-label={copy.details(service.name)}><Icon name="details" /></summary>
      <div class={`${popover} component-popover`}><strong>{stateName(service, copy)}</strong>{service.description && <p>{service.description}</p>}</div>
    </details>
  );
}
