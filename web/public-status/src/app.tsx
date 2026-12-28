import { useErrorBoundary, useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import type { ComponentChildren } from "preact";
import { browserSupport, type BrowserOffer } from "./browser.ts";
import { accent } from "./accent.ts";
import { appearance } from "./appearance.ts";
import { ProvidePage, type PageContext } from "./context.ts";
import { Detail, History } from "./events.tsx";
import { formatters } from "./format.ts";
import { Feeds, Footer, Header, Loading, Unavailable } from "./frame.tsx";
import { strings, type Language, type Strings } from "./i18n.ts";
import { Surface } from "./kit.tsx";
import { Overview } from "./overview.tsx";
import { follow, frozenOf, pageOf, send, type Reading } from "./reader.ts";
import { dateFilter, withQuery, type ArchiveFilter, type Route } from "./route.ts";
import { pageAsset, publicId, type Source } from "./source.ts";
import { confirmationToken } from "./subscribe.ts";
import { SubscriptionForm } from "./subscription.tsx";
import type { Component, Page } from "./types.ts";

/** What `theme.js` offers. It runs first, so that the right theme is painted before the data arrive. */
export interface Theme {
  shown: () => "light" | "dark";
  receive: (theme: string) => void;
  toggle: () => void;
  onBrowserChange: (callback: () => void) => void;
}

/** What the page knows before it reads anything. The build has its own, for the page as it is served. */
export interface Start {
  route: Route;
  filter: ArchiveFilter;
  source: Source | null;
  language: Language;
  /** The token of a confirmation link. */
  token: string | null;
  narrow: MediaQueryList | null;
  theme: Theme;
}

interface State {
  reading: Reading;
  language: Language;
  news: string;
  announcement: string;
}

const noScript = { __html: "<p>Activez JavaScript pour consulter l’état des services. Enable JavaScript to view service status.</p>" };

export function App({ start }: { start: Start }) {
  const { route, filter, source, theme } = start;
  const [{ reading, language, announcement }, setState] = useState<State>({ reading: { screen: "loading" }, language: start.language, news: "", announcement: "" });
  const [token, setToken] = useState(start.token);
  const [narrow, setNarrow] = useState(start.narrow?.matches ?? false);
  const [, repaint] = useState(0);
  const kept = useRef(new Map<string, unknown>()).current;
  const place = useRef<ReturnType<typeof readerPlace>>(undefined);
  const reader = useRef<ReturnType<typeof follow>>(undefined);

  // The data, the address, the theme and the width of the window live outside the page.
  useEffect(() => {
    reader.current = follow({
      route, filter, source, hideFromSearch, hidden: () => document.hidden,
      show(next, announce) {
        const page = pageOf(next);
        if (page) theme.receive(appearance(page).theme);
        place.current = readerPlace();
        setState((before) => {
          const language = page ? (page.locale === "fr" ? "fr" : "en") : before.language;
          const news = next.screen === "loading" ? before.news : newsOf(next, strings[language]);
          return { reading: next, language, news, announcement: announce && news !== before.news ? news : before.announcement };
        });
      },
    });
    if (route.screen === "missing") hideFromSearch();
    const { resume, stop } = reader.current;
    const resize = () => { place.current = readerPlace(); setNarrow(start.narrow?.matches ?? false); };
    const readToken = () => setToken((before) => confirmationToken(location.hash) ?? before);
    theme.onBrowserChange(() => repaint((count) => count + 1));
    start.narrow?.addEventListener("change", resize);
    document.addEventListener("visibilitychange", resume);
    for (const event of ["pageshow", "focus"]) addEventListener(event, resume);
    addEventListener("hashchange", readToken);
    void reader.current.start();
    return stop;
  }, []);

  // Reading position and focus belong to the browser, and only the new layout tells how far they moved.
  useLayoutEffect(() => restorePlace(place.current), [reading, narrow]);

  const page = pageOf(reading);
  const frozen = frozenOf(reading);
  const live = page && !frozen;
  const copy = strings[language];
  const screenTitle = { summary: copy.statusTitle, archive: copy.archiveTitle, detail: copy.detailTitle, missing: copy.statusTitle }[route.screen];
  const title = reading.screen === "detail" ? reading.event.name : screenTitle;
  const assetOrigin = source?.origin || globalThis.location?.origin;
  const address = (endpoint = "") => `${route.scope}/${endpoint}`;
  const feed = (format: "rss" | "atom") => (source ? `${source.origin}${route.scope || source.scope}/${format}.xml` : undefined);
  const ready = reading.screen !== "loading";
  const offered = live && page.email_subscriptions === true;
  const browserMode = live && source && page.browser_subscriptions && route.screen === "summary" &&
    page.url.startsWith(location.origin + "/") && browserSupport({
      protocol: location.protocol,
      embedded: window.top !== window,
      worker: "serviceWorker" in navigator,
      push: "PushManager" in window && "Notification" in window,
      ios: /iPhone|iPad|iPod/.test(navigator.userAgent) || (navigator.platform === "MacIntel" && navigator.maxTouchPoints > 1),
      standalone: matchMedia("(display-mode: standalone)").matches || "standalone" in navigator && navigator.standalone === true,
    });
  const browserPage = browserMode ? page!.url : null;
  useEffect(() => {
    if (!browserPage) return;
    const manifest = Object.assign(document.createElement("link"), { rel: "manifest", href: browserPage + "manifest.webmanifest" });
    document.head.append(manifest);
    return () => manifest.remove();
  }, [browserPage]);
  const browser: BrowserOffer | null = browserPage ? {
    page: browserPage, install: browserMode === "install",
    send: (body) => send(source!, route.scope, "subscriptions/browser", body, "strict-origin"),
  } : null;


  // The head of the document is outside the page. It changes with the content, before the browser paints the wrong colour.
  useLayoutEffect(() => {
    document.documentElement.lang = language;
    document.title = page ? `${title} · ${page.name}` : title;
    document.querySelector<HTMLMetaElement>('meta[name="description"]')!.content = page?.description ?? "";
    for (const link of document.querySelectorAll<HTMLLinkElement>("link[data-feed]")) {
      const format = link.dataset.feed as "rss" | "atom";
      link.title = copy[format];
      if (source) link.href = feed(format)!;
    }
    paintAccent(page?.accent_color);
    showFavicon(pageAsset(page?.favicon_url, assetOrigin));
  }, [language, title, page?.name, page?.description, page?.accent_color, page?.favicon_url]);

  // The browser looks for the target of the address before the data bring it.
  useEffect(() => {
    const target = ready && document.getElementById(location.hash.slice(1));
    if (!target) return;
    target.scrollIntoView();
    target.focus({ preventScroll: true });
  }, [ready]);

  const format = useMemo(() => formatters(language), [language]);
  const context: PageContext = {
    language, copy, format, screenTitle, narrow, kept,
    now: live ? Date.now() : null,
    theme: { dark: theme.shown() === "dark", offered: page !== null && appearance(page).theme === "auto", toggle: () => { theme.toggle(); repaint((count) => count + 1); } },
    link: {
      home: address(),
      history: address("history"),
      subscribe: `${address()}#${offered ? "email-subscription" : browser ? "browser-subscription" : "subscriptions"}`,
      archive: (next) => withQuery(address("history"), { ...next }),
      event: (id) => (publicId.test(id) ? address(`incidents/${id}`) : null),
      feed,
    },
    filterArchive: (from, to) => location.assign(withQuery(address("history"), { ...dateFilter(from, to) })),
    send: async (endpoint, body) => (await send(source!, route.scope, endpoint, body)).status,
    retry: () => { document.getElementById("main")!.focus({ preventScroll: true }); void reader.current!.start(); },
  };
  // A logo from another origin than the data is refused.
  const shownPage = page && { ...page, logo_url: pageAsset(page.logo_url, assetOrigin) ?? undefined } as Page;
  const summary = reading.screen === "summary" ? reading.summary : null;
  return (
    <ProvidePage value={context}>
      <a class="skip" href="#main">{copy.skip}</a>
      <Header page={shownPage} archive={route.screen === "archive"} />
      <main id="main" tabIndex={-1}>
        <noscript dangerouslySetInnerHTML={noScript} />
        <Guard onFailure={() => setState((before) => ({ ...before, reading: { screen: "unavailable" } }))}>
          <div id="view" aria-busy={!ready}>
            {reading.screen === "loading" && <Loading />}
            {reading.screen === "unavailable" && <Unavailable />}
            {reading.screen === "summary" && <Overview {...reading} token={token} />}
            {reading.screen === "archive" && <History {...reading} filter={filter} />}
            {reading.screen === "detail" && <Detail {...reading} />}
          </div>
          {route.screen === "summary" && <Subscriptions components={offered && summary ? summary.components : null} feeds={summary !== null} browser={browser} browserComponents={summary?.components ?? []} />}
        </Guard>
        <p id="status-announcement" class="sr-only" aria-live="polite">{announcement}</p>
      </main>
      <Footer page={shownPage} feeds={route.screen === "summary" && reading.screen === "unavailable"} />
    </ProvidePage>
  );
}

/** Data that the page cannot draw count as missing data. */
function Guard({ onFailure, children }: { onFailure: () => void; children: ComponentChildren }) {
  useErrorBoundary(onFailure);
  return <>{children}</>;
}

/** Stays in the document once offered, hidden during an outage: a visitor may have started to type. */
function Subscriptions({ components, feeds, browser, browserComponents }: {
  components: Component[] | null; feeds: boolean; browser: BrowserOffer | null; browserComponents: Component[];
}) {
  const last = useRef(components);
  if (components) last.current = components;
  const services = last.current;
  return (
    <div class="wrap subscriptions" hidden={!components && !feeds}>
      {services && (
        <section id="email-subscription" data-key="subscription" tabIndex={-1} aria-labelledby="subscription-title" hidden={!components}>
          <Surface><SubscriptionForm components={services} feeds={components && <Feeds />} /></Surface>
        </section>
      )}
      {browser && (
        <section id="browser-subscription" tabIndex={-1} aria-labelledby="browser-subscription-title">
          <Surface><SubscriptionForm key={browser.page} components={browserComponents} feeds={null} browser={browser} /></Surface>
        </section>
      )}
      {feeds && !components && <Feeds />}
    </div>
  );
}

function newsOf(reading: Reading, copy: Strings): string {
  if (reading.screen === "unavailable") return copy.unavailable;
  const state = reading.screen === "summary" ? reading.summary.status.description : reading.screen === "detail" ? copy.event[reading.event.status] : "";
  return [frozenOf(reading) ? copy.frozen : copy.live, state].filter(Boolean).join(" · ");
}

// A static host serves this document for every path and sends no X-Robots-Tag.
function hideFromSearch(): void {
  if (document.querySelector('meta[name="robots"]')) return;
  document.head.append(Object.assign(document.createElement("meta"), { name: "robots", content: "noindex, nofollow" }));
}

function paintAccent(color: unknown): void {
  const { style } = document.documentElement;
  const chosen = accent(color);
  for (const name of ["--accent-fill", "--accent-ink", "--accent-light", "--accent-dark"]) {
    if (chosen) style.setProperty(name, chosen[name]!);
    else style.removeProperty(name);
  }
}

function showFavicon(address: string | null): void {
  document.querySelector('link[rel="icon"]')?.remove();
  if (address) document.head.append(Object.assign(document.createElement("link"), { rel: "icon", href: address }));
}

/** The first block that starts in sight, or the one that fills the screen, and what has the focus: elements keep their identity when the data change. */
function readerPlace() {
  const main = document.getElementById("main")!;
  const drawn = [...main.querySelectorAll("[data-key]")].filter((block) => !block.closest("[hidden], details:not([open])"));
  const blocks = scrollY > 0 ? drawn.map((block) => ({ block, top: block.getBoundingClientRect().top })) : [];
  const anchor = blocks.find(({ top }) => top >= 0 && top < innerHeight) ?? blocks.findLast(({ top }) => top < 0);
  const focused = main.contains(document.activeElement) ? document.activeElement : null;
  return { anchor, focused };
}

function restorePlace(place: ReturnType<typeof readerPlace> | undefined): void {
  if (!place) return;
  const { anchor, focused } = place;
  // The element may have left the page, or a group may have folded around it.
  if (focused && !focused.isConnected) document.getElementById("main")!.focus({ preventScroll: true });
  for (let fold = focused?.closest("details"); fold; fold = fold.parentElement!.closest("details")) {
    const summary = fold.querySelector("summary")!;
    if (!fold.open && !summary.contains(focused)) summary.focus({ preventScroll: true });
  }
  if (anchor?.block.isConnected) scrollBy({ top: anchor.block.getBoundingClientRect().top - anchor.top, behavior: "instant" });
}
