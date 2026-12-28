export interface Subscriber {
  id: number;
  email: string;
  every_update: boolean;
  /** Null for the whole page. */
  component_ids: number[] | null;
  created_at: number;
}

/** Visitors choose their address: a spreadsheet must not run it as a formula. */
const cell = (value: string): string => `"${(/^[=+\-@\t\r]/.test(value) ? `'${value}` : value).replaceAll('"', '""')}"`;

export function subscribersCsv(subscribers: Subscriber[], names: Map<number, string>): string {
  const rows = subscribers.map(({ email, component_ids: ids, every_update, created_at }) => [
    email,
    ids === null ? "*" : ids.map((id) => names.get(id) ?? String(id)).join("; "),
    every_update ? "every" : "start_end",
    new Date(created_at * 1000).toISOString(),
  ]);
  return [["email", "services", "messages", "subscribed_at"], ...rows].map((row) => row.map(cell).join(",")).join("\r\n") + "\r\n";
}
