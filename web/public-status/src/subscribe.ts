import type { Component } from "./types.ts";

/** Matches the limit of the server for one subscription. */
export const maxComponents = 50;

/** The token in the link of a confirmation. Opening it changes nothing: a press does. */
export function confirmationToken(hash: string): string | null {
  return hash.match(/^#subscribe=([A-Za-z0-9_-]{16,4096})$/)?.[1] ?? null;
}

interface Choices {
  email: string;
  wholePage: boolean;
  components: string[];
  everyUpdate: boolean;
}

export function subscriptionRequest({ email, wholePage, components, everyUpdate }: Choices) {
  const request = { email: email.trim(), every_update: everyUpdate };
  return wholePage ? request : { ...request, components };
}

/** The services a visitor may choose, named with their group. */
export function serviceChoices(components: Pick<Component, "id" | "name" | "group" | "group_id" | "position">[]) {
  const ordered = [...components].sort((a, b) => a.position - b.position);
  const groups = new Map(ordered.filter((entry) => entry.group).map((entry) => [entry.id, entry.name]));
  return ordered
    .filter((entry) => !entry.group)
    .map(({ id, name, group_id: group }) => ({ id, name: group !== null && groups.has(group) ? `${groups.get(group)} · ${name}` : name }));
}
