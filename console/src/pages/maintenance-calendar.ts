import { get } from "../api.ts";
import { t } from "../i18n.ts";

export type Schedule =
  | { kind: "manual" }
  | { kind: "single"; starts: string; duration_minutes: number }
  | { kind: "interval"; starts: string; every_days: number; duration_minutes: number }
  | { kind: "weekdays"; days: number[]; time: string; duration_minutes: number }
  | { kind: "monthdays"; days: number[]; time: string; duration_minutes: number }
  | { kind: "cron"; expression: string; duration_minutes: number };

export interface Maintenance {
  id: number;
  name: string;
  description: string | null;
  enabled: boolean;
  started_at: number | null;
  ended_at: number | null;
  monitor_ids: number[];
  schedule: Schedule;
}

export interface Occurrence {
  starts_at: number;
  ends_at: number | null;
}

interface DayMarks {
  active: boolean;
  scheduled: boolean;
}

interface CalendarItem {
  maintenance: Maintenance;
  active: Occurrence | null;
  scheduled: Occurrence | null;
  days?: DayMarks[];
}

interface CalendarAnswer {
  week: string;
  time_zone: string;
  days: (DayMarks & { date: string })[];
  items: CalendarItem[];
  next_cursor: string | null;
}

export interface Entry {
  rule: Maintenance;
  active: Occurrence | null;
  scheduled: Occurrence | null;
  days: DayMarks[];
}

export interface Week {
  monday: string;
  zone: string;
  dates: string[];
  entries: Entry[];
  next: { cursor: string; pageSize: number } | null;
}

const PAGE_SIZE = 50;
const FIRST_BATCH_SIZE = 200;

export const emptyWeekText = (hasMore: boolean): string => hasMore
  ? t("Aucune fenêtre dans les règles affichées.", "No windows in the rules shown.")
  : t("Aucune maintenance prévue cette semaine.", "No maintenance planned this week.");

export async function loadWeek(
  week: string | null,
  { next = null, initialLimit = FIRST_BATCH_SIZE, ruleId }: { next?: Week["next"]; initialLimit?: number; ruleId?: number } = {},
): Promise<Week> {
  const entries: Entry[] = [];
  let monday = week;
  let zone = "UTC";
  let dates: string[] = [];
  let cursor = next?.cursor ?? null;
  let pageSize = next?.pageSize ?? PAGE_SIZE;
  const limit = next ? pageSize : initialLimit;
  while (entries.length < limit) {
    const query = new URLSearchParams({ limit: String(Math.min(pageSize, limit - entries.length)) });
    if (ruleId !== undefined) query.set("rule_id", String(ruleId));
    if (monday) query.set("week", monday);
    if (cursor) query.set("cursor", cursor);
    const answer: CalendarAnswer = await get<CalendarAnswer>(`/api/v1/maintenances/calendar?${query.toString()}`);
    monday = answer.week;
    zone = answer.time_zone;
    dates = answer.days.map((day) => day.date);
    // Older servers only return the aggregate marks. Retry this page one rule at a time.
    if (answer.items.some((item) => item.days === undefined)) {
      pageSize = 1;
      if (answer.items.length > 1) continue;
    }
    entries.push(...answer.items.map((item) => ({
      rule: item.maintenance, active: item.active, scheduled: item.scheduled, days: item.days ?? answer.days,
    })));
    cursor = answer.next_cursor;
    if (!cursor || next) break;
  }
  return { monday: monday ?? "", zone, dates, entries, next: cursor ? { cursor, pageSize } : null };
}

export async function loadMaintenanceRule(id: number | undefined) {
  const first = await loadWeek(null, { initialLimit: 1, ruleId: id });
  let entry = first.entries.find(({ rule }) => rule.id === id);
  // Older servers ignore the filter. Keep their previous detail behaviour.
  if (id !== undefined && !entry && first.next) {
    const week = await loadWeek(first.monday);
    entry = week.entries.find(({ rule }) => rule.id === id);
  }
  const rule = entry?.rule ?? (id === undefined ? undefined : await get<Maintenance>(`/api/v1/maintenances/${id}`));
  return { zone: first.zone, entry, rule };
}
