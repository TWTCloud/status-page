/** What surrounds every screen: the header, the footer, and the page without its data. */
import type { ComponentChildren } from "preact";
import { useState } from "preact/hooks";
import { appearance } from "./appearance.ts";
import { usePage } from "./context.ts";
import type { Formatters } from "./format.ts";
import { Button, Empty, Icon, Surface } from "./kit.tsx";
import type { Frozen } from "./reader.ts";
import { safeHttpUrl } from "./route.ts";
import type { Page } from "./types.ts";

const repository = "https://github.com/TWTCloud/twt-status";

export function Time({ value, as = "dateTime", utc = true }: { value: string; as?: "dateTime" | "fullDate" | "shortDate" | "yearDate" | "clock"; utc?: boolean }) {
  const format: Formatters = usePage().format;
  return <time dateTime={value}>{format[as](value)}{utc && "\u00a0UTC"}</time>;
}

export function Header({ page, archive }: { page: Page | null; archive: boolean }) {
  const { copy, link, theme } = usePage();
  return (
    <header class="site-header">
      <div class="wrap site-header-inner">
        <Brand page={page} />
        <nav class="site-actions" aria-label={copy.navigation}>
          <span class="icon-actions">
            {theme.offered && <Button id="theme-toggle" icon={theme.dark ? { name: "sun", label: copy.lightTheme } : { name: "moon", label: copy.darkTheme }} onClick={theme.toggle} />}
            {page && appearance(page).githubLink && <Button id="github-link" icon={{ name: "github", label: copy.sourceCode }} href={repository} rel="noreferrer" />}
          </span>
          <span class="text-actions">
            <Button id="screen-link" href={archive ? link.home : link.history}>{archive ? copy.statusTitle : copy.history}</Button>
            <Button id="subscribe-link" primary href={link.subscribe}>{copy.subscribe}</Button>
          </span>
        </nav>
      </div>
    </header>
  );
}

function Brand({ page }: { page: Page | null }) {
  const { copy, link, language } = usePage();
  const [broken, setBroken] = useState<string>();
  const name = page?.name ?? copy.statusTitle;
  const logo = page?.logo_url;
  return (
    <a class="brand" id="home-link" href={link.home}>
      <span class="brand-mark" aria-hidden="true">
        {logo && logo !== broken ? <img src={logo} alt="" onError={() => setBroken(logo)} /> : [...name.trim()][0]?.toLocaleUpperCase(language)}
      </span>
      <span data-brand>{name}</span>
    </a>
  );
}

export function Feeds() {
  const { copy, link } = usePage();
  return (
    <nav class="feeds" id="subscriptions" aria-label={copy.subscribeUpdates} tabIndex={-1}>
      <span><Icon name="rss" />{copy.subscribeUpdates}</span>
      <a data-feed="rss" href={link.feed("rss")} aria-label={copy.rss}>RSS</a>
      <a data-feed="atom" href={link.feed("atom")} aria-label={copy.atom}>Atom</a>
    </nav>
  );
}

export function Footer({ page, feeds }: { page: Page | null; feeds: boolean }) {
  const { copy } = usePage();
  if (!page && !feeds) return null;
  const links = (page?.footer_links ?? []).flatMap(({ label, url }) => {
    const href = safeHttpUrl(url)?.href;
    return href ? [{ label, href }] : [];
  });
  return (
    <footer class="site-footer wrap">
      <div class="footer-inner">
        {page && <span data-public-host>{safeHttpUrl(page.url)?.host}</span>}
        {feeds && <Feeds />}
        {page && appearance(page).poweredBy && (
          <p id="powered-by"><a href={repository} rel="noreferrer">TWT Status</a> · {copy.poweredBy} <a href="https://www.twtcloud.com" rel="noreferrer">TWT Cloud</a></p>
        )}
        {links.length > 0 && <nav class="footer-links" aria-label={copy.footerLinks}>{links.map(({ label, href }) => <a key={label + href} href={href} rel="noreferrer">{label}</a>)}</nav>}
      </div>
    </footer>
  );
}

/** The top of the page, in the colour of what happens now. */
export const Hero = ({ tone, children }: { tone: string; children: ComponentChildren }) => (
  <div class="hero" data-tone={tone}><div class="wrap">{children}</div></div>
);

export function FrozenNotice({ frozen }: { frozen: Frozen }) {
  const { copy } = usePage();
  return (
    <div class="frozen" role="status">
      <Icon name="clock" />
      <p><strong>{copy.frozen}</strong> · {copy.frozenAt} <Time value={frozen.capturedAt} /></p>
    </div>
  );
}

export function Unavailable() {
  const { copy, retry, screenTitle } = usePage();
  return (
    <Hero tone="unknown">
      <h1 class="sr-only">{screenTitle}</h1>
      <div class="unavailable">
        <div role="status"><Empty icon="offline" title={copy.unavailable} text={copy.failure} /></div>
        <Button onClick={retry}>{copy.retry}</Button>
      </div>
    </Hero>
  );
}

/** Also the page as it is served, before its script runs. */
export function Loading() {
  const { copy, screenTitle } = usePage();
  return (
    <div class="loading-card">
      <Hero tone="unknown"><h1 class="sr-only">{screenTitle}</h1><div class="loading-status" /></Hero>
      <div class="wrap body" role="status">
        <span class="sr-only">{copy.loading}</span>
        <Surface>{[0, 1, 2, 3, 4].map((row) => <div key={row} class="loading-row"><div class="skeleton-line" /><div class="loading-bars" /></div>)}</Surface>
      </div>
    </div>
  );
}
