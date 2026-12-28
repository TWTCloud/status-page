/** The public JSON, as `src/public_json/dto.rs` writes it. */
import type { Language } from "./i18n.ts";

export type ComponentState = "operational" | "degraded_performance" | "partial_outage" | "major_outage" | "under_maintenance" | "unknown";
export type EventState =
  | "investigating" | "identified" | "monitoring" | "resolved"
  | "scheduled" | "in_progress" | "verifying" | "completed";

export interface Page {
  id: string;
  name: string;
  url: string;
  description: string;
  updated_at: string;
  locale: Language;
  logo_url?: string;
  favicon_url?: string;
  accent_color?: string;
  footer_links?: { label: string; url: string }[];
  bar_style?: string;
  layout?: string;
  theme?: string;
  powered_by?: boolean;
  github_link?: boolean;
  email_subscriptions?: boolean;
  browser_subscriptions?: boolean;
  response_times?: boolean;
}

export interface Component {
  id: string;
  name: string;
  description: string;
  status: ComponentState;
  group: boolean;
  group_id: string | null;
  position: number;
  updated_at: string;
  data_delayed: boolean;
  /** The state comes from a supplier's own status page: nothing is measured here. */
  supplier?: { name: string; read_at: string | null };
}

export interface Update {
  id: string;
  body: string;
  status: EventState;
  display_at: string;
  automatic?: boolean;
}

export interface Report {
  what_happened: string;
  impact: string;
  cause: string;
  follow_up: string;
  duration_seconds: number;
}

/** An incident, or a maintenance when `scheduled_for` is set. */
export interface PublicEvent {
  id: string;
  name: string;
  status: EventState;
  impact: "none" | "minor" | "major" | "critical";
  created_at: string;
  updated_at: string;
  resolved_at?: string;
  scheduled_for?: string;
  scheduled_until?: string;
  components: { id: string; name: string; status: ComponentState }[];
  incident_updates: Update[];
  report?: Report;
}

export interface Summary {
  page: Page;
  status: { indicator: "none" | "unknown" | "maintenance" | "minor" | "major" | "critical"; description: string };
  components: Component[];
  incidents: PublicEvent[];
  scheduled_maintenances: PublicEvent[];
}

export interface Day {
  date: string;
  status: ComponentState;
  uptime_percent: number | null;
  downtime_minutes: number | null;
  incidents: { id: string; name: string }[];
}
export interface Series {
  id: string;
  uptime_percent: number | null;
  days: Day[];
}
export interface History {
  page: Page;
  components: Series[];
}
export interface Archive {
  page: Page;
  incidents: PublicEvent[];
  scheduled_maintenances: PublicEvent[];
  next_cursor: string | null;
}
export interface Detail {
  page: Page;
  incident: PublicEvent;
}
export interface ResponseTimes {
  page_id: string;
  hourly_start: number;
  daily_start: number;
  components: Record<string, { hourly: (number | null)[]; daily: (number | null)[] }>;
}
