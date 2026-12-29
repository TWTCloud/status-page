import { get } from "../api.ts";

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
}

const PAGE_SIZE = 50;
const MAX_RULES = 200;

export async function loadWeek(week: string | null, limit = MAX_RULES): Promise<Week> {
  const entries: Entry[] = [];
  let monday = week;
  let zone = "UTC";
  let dates: string[] = [];
  let cursor: string | null = null;
  let pageSize = PAGE_SIZE;
  while (entries.length < limit) {
    const query = new URLSearchParams({ limit: String(Math.min(pageSize, limit - entries.length)) });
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
    if (!cursor) break;
  }
  return { monday: monday ?? "", zone, dates, entries };
}
