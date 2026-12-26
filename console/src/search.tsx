/** Quick search: actions, monitors, status pages, collectors and menu entries. */
import { CommandPalette } from "@cloudflare/kumo";
import { BroadcastIcon, HardDrivesIcon, PlusIcon, PulseIcon, type Icon } from "@phosphor-icons/react";
import { useEffect, useState } from "react";
import { get, getAll, type Paginated } from "./api.ts";
import { useCombined } from "./data.ts";
import { t } from "./i18n.ts";
import { visibleMenu } from "./menu.ts";
import { go } from "./route.ts";
import { useSession } from "./session.ts";
import { Kbd, monitorStatus, type MonitorStatus } from "./ui.tsx";

interface Result { id: string; title: string; note?: string; words: string; to: string; classic?: string; icon: Icon }
interface Section { id: string; title: string; items: Result[] }

const simplify = (text: string) => text.toLowerCase().normalize("NFD").replace(/[\u0300-\u036f]/g, "").replaceAll("’", "'");

interface Found {
  monitors: { id: number; name: string; status: MonitorStatus; target: string; tags: string[] }[];
  pages: { id: number; title: string; slug: string }[];
  collectors: { id: number; name: string }[];
}

async function load(): Promise<Found> {
  // A list the role cannot read, or a feature that is off, is simply left out.
  const [monitors, pages, collectors] = await Promise.all([
    get<Paginated<Found["monitors"][number]>>("/api/v1/monitors?limit=100").then((page) => page.items, () => []),
    getAll<Found["pages"][number]>("/api/v1/pages").catch(() => []),
    get<{ locations: { id: number; name?: string }[] }>("/api/v1/collectors").then(
      // The built-in collector has no name of its own.
      (answer) => answer.locations.flatMap((location) => (location.name ? [{ id: location.id, name: location.name }] : [])),
      () => [],
    ),
  ]);
  return { monitors, pages, collectors };
}

export function QuickSearch({ open, setOpen }: { open: boolean; setOpen: (open: boolean) => void }) {
  const { me, organisation } = useSession();
  const [text, setText] = useState("");
  const found = useCombined(open ? `search:${organisation?.slug}` : null, load);

  // A shortcut for the whole window: only a window listener can hear it.
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
        event.preventDefault();
        setOpen(!open);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, setOpen]);

  const rights = organisation?.permissions ?? [];
  const actions: Result[] = [
    ...(rights.includes("manage_monitors") ? [{ id: "a-monitor", title: t("Ajouter un moniteur", "Add a monitor"), words: "new", to: "/monitors/new", icon: PlusIcon }] : []),
    ...(rights.includes("manage_incidents") ? [{ id: "a-incident", title: t("Déclarer un incident", "Report an incident"), words: "new", to: "/incidents/new", icon: PlusIcon }] : []),
    ...(rights.includes("manage_maintenance") ? [{ id: "a-maintenance", title: t("Planifier une maintenance", "Schedule maintenance"), words: "new", to: "/maintenances/new", icon: PlusIcon }] : []),
  ];
  const all: Section[] = [
    { id: "actions", title: "Actions", items: actions },
    { id: "monitors", title: t("Moniteurs", "Monitors"), items: (found.data?.monitors ?? []).map((m) => ({ id: `m-${m.id}`, title: m.name, note: monitorStatus(m.status).label, words: `${m.target} ${m.tags.join(" ")}`, to: `/monitors/${m.id}`, icon: PulseIcon })) },
    { id: "pages", title: t("Pages de statut", "Status pages"), items: (found.data?.pages ?? []).map((p) => ({ id: `p-${p.id}`, title: p.title, words: p.slug, to: `/pages/${p.id}`, icon: BroadcastIcon })) },
    { id: "collectors", title: t("Collecteurs", "Collectors"), items: (found.data?.collectors ?? []).map((c) => ({ id: `c-${c.id}`, title: c.name, words: "", to: `/collectors/${c.id}`, icon: HardDrivesIcon })) },
    { id: "menu", title: t("Aller à", "Go to"), items: visibleMenu(rights, me.platform_admin).flatMap((group) => group.entries.map((entry) => ({ id: `n-${entry.id}`, title: entry.title, ...(group.title ? { note: group.title } : {}), words: entry.words ?? "", to: entry.path, ...(entry.classic ? { classic: entry.classic } : {}), icon: entry.icon }))) },
  ];
  const needle = simplify(text.trim());
  const sections = needle
    ? all.map((section) => ({ ...section, items: section.items.filter((item) => needle.split(/\s+/).every((word) => simplify(`${item.title} ${item.words} ${section.title} ${item.note ?? ""}`).includes(word))) })).filter((section) => section.items.length > 0)
    : all.map((section) => (section.id === "monitors" ? { ...section, items: section.items.slice(0, 4) } : section)).filter((section) => ["actions", "monitors", "menu"].includes(section.id) && section.items.length > 0);

  const close = () => { setOpen(false); setText(""); };
  const choose = (result: Result) => {
    close();
    if (result.classic) window.location.assign(result.classic);
    else go(result.to);
  };

  return (
    <CommandPalette.Root
      open={open}
      onOpenChange={(next: boolean) => (next ? setOpen(true) : close())}
      items={sections}
      value={text}
      onValueChange={setText}
      itemToStringValue={(section: Section) => section.title}
      onSelect={(result: Result) => choose(result)}
      getSelectableItems={(list: Section[]) => list.flatMap((section) => section.items)}
    >
      <CommandPalette.Input placeholder={t("Moniteur, page, réglage…", "Monitor, page, setting…")} aria-label={t("Recherche rapide", "Quick search")} />
      <CommandPalette.List>
        <CommandPalette.Results>
          {(section: Section) => (
            <CommandPalette.Group key={section.id} items={section.items}>
              <CommandPalette.GroupLabel>{section.title}</CommandPalette.GroupLabel>
              <CommandPalette.Items>
                {(result: Result) => (
                  <CommandPalette.Item key={result.id} value={result} onClick={() => choose(result)}>
                    <span className="flex w-full items-center gap-3">
                      <result.icon size={16} className="shrink-0 text-kumo-subtle" />
                      <span className="min-w-0 flex-1 truncate">{result.title}</span>
                      {result.note && <span className="shrink-0 text-sm text-kumo-subtle">{result.note}</span>}
                    </span>
                  </CommandPalette.Item>
                )}
              </CommandPalette.Items>
            </CommandPalette.Group>
          )}
        </CommandPalette.Results>
        <CommandPalette.Empty>{t(`Aucun résultat pour « ${text} »`, `Nothing matches “${text}”`)}</CommandPalette.Empty>
      </CommandPalette.List>
      <CommandPalette.Footer>
        <span className="flex items-center gap-2"><Kbd>↑↓</Kbd> {t("Parcourir", "Move")}</span>
        <span className="flex items-center gap-2"><Kbd>↵</Kbd> {t("Ouvrir", "Open")}</span>
      </CommandPalette.Footer>
    </CommandPalette.Root>
  );
}
