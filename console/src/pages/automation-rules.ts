/** The rules of the automatic messages, as the API reads and writes them. */

export type Mode = "off" | "manual" | "delayed" | "immediate";
export type Kind = "outage" | "slowdown";

export interface ServiceRule {
  mode: Mode;
  delay_seconds: number;
}

export interface PageRule extends ServiceRule {
  title: string | null;
  body_markdown: string | null;
}

interface ComponentRules {
  component_id: number;
  outage: ServiceRule | null;
  slowdown: ServiceRule | null;
}

export interface Rules {
  outage: PageRule;
  slowdown: PageRule;
  components: ComponentRules[];
}

/** What the API answers: the rules, and the texts used where the page has none. */
export interface Automation extends Rules {
  defaults: Record<Kind, { title: string; body_markdown: string }>;
}

export const DEFAULT_DELAY = 300;
export const DELAYS = [60, 120, 300, 600, 900, 1800, 3600];
/** The choice of a service that follows its page. */
export const SAME = "page";

export const rulesOf = ({ outage, slowdown, components }: Automation): Rules => ({ outage, slowdown, components });

/** Set the rule of one service, or give it back to its page with `null`. */
export function withRule(rules: Rules, component: number, kind: Kind, rule: ServiceRule | null): Rules {
  const current = rules.components.find((item) => item.component_id === component) ?? { component_id: component, outage: null, slowdown: null };
  const next = { ...current, [kind]: rule };
  const others = rules.components.filter((item) => item.component_id !== component);
  return { ...rules, components: next.outage || next.slowdown ? [...others, next].sort((a, b) => a.component_id - b.component_id) : others };
}
