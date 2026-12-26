import type { StatusPage } from "./status-pages.tsx";

/** What the settings tab edits; the other fields go back to the server as it sent them. */
export const settingsOf = ({ title, slug, description, locale, visibility, powered_by, github_link }: StatusPage) => ({ title, slug, description, locale, visibility, powered_by, github_link });
