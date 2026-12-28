import type { IconName } from "./kit.tsx";
import type { Strings } from "./i18n.ts";
import type { Component, ComponentState, EventState, PublicEvent, Summary } from "./types.ts";

export type Tone = "ok" | "warn" | "partial" | "outage" | "info" | "unknown";

export const componentTone: Record<ComponentState, Tone> = {
  operational: "ok",
  degraded_performance: "warn",
  partial_outage: "partial",
  major_outage: "outage",
  under_maintenance: "info",
  unknown: "unknown",
};
export const componentStates = Object.keys(componentTone) as ComponentState[];

const indicators: Record<Summary["status"]["indicator"], ComponentState> = {
  none: "operational",
  minor: "degraded_performance",
  major: "partial_outage",
  critical: "major_outage",
  maintenance: "under_maintenance",
  unknown: "unknown",
};
export const pageTone = ({ status }: Summary): Tone => componentTone[indicators[status.indicator] ?? "unknown"];

export const eventLook: Record<EventState, [Tone, IconName]> = {
  investigating: ["info", "search"],
  identified: ["warn", "target"],
  monitoring: ["info", "pulse"],
  resolved: ["ok", "ok"],
  scheduled: ["info", "clock"],
  in_progress: ["info", "clock"],
  verifying: ["info", "search"],
  completed: ["ok", "ok"],
};

const worstFirst: ComponentState[] = ["major_outage", "partial_outage", "degraded_performance"];
/** While an incident lasts, its page has the colour of its most affected service, like the overview. */
export function eventTone({ status, scheduled_for, components }: PublicEvent): Tone {
  const worst = worstFirst.find((state) => components.some((component) => component.status === state));
  return status === "resolved" || scheduled_for || !worst ? eventLook[status][0] : componentTone[worst];
}

export const steps: Record<"incident" | "maintenance", EventState[]> = {
  incident: ["investigating", "identified", "monitoring", "resolved"],
  maintenance: ["scheduled", "in_progress", "verifying", "completed"],
};

export function stateName(component: Component, copy: Strings): string {
  const name = component.supplier && component.status === "unknown" ? copy.supplierUnknown : copy.component[component.status];
  return component.data_delayed ? `${name} · ${copy.delayed}` : name;
}

export const healthy = (component: Component) => component.status === "operational" && !component.data_delayed;

/** The services in the order chosen by the owner of the page, each under its group. */
export function sections(components: Component[]): { group: Component | null; services: Component[] }[] {
  const ordered = [...components].sort((a, b) => a.position - b.position);
  return ordered
    .filter((entry) => entry.group_id === null)
    .map((entry) => (entry.group
      ? { group: entry, services: ordered.filter((service) => service.group_id === entry.id) }
      : { group: null, services: [entry] }));
}
