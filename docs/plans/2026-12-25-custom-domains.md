# Custom domains by CNAME: implementation plan

Implements section 9.3 of the [design](../design/all-in-one.md) and nothing else of phase 6: no
sign-up, no plan, no quota. The API and the new console carry it; the current administration does
not change.

## 1. Choices

| Question | Choice | Why |
| --- | --- | --- |
| Certificates | The `reverse-proxy` provider, with Caddy's on-demand TLS | One proxy, no account, no cost per host name or request, renewal included. The application only answers "is this host allowed?" |
| `cloudflare-saas` | Not built | It needs an account, a zone and a token. An "active" flag set after an API call would be its only addition to the store |
| Turning it on | `custom_domains.target` in the settings file, or `STATUS_PAGE_CUSTOM_DOMAINS_TARGET` | Off by default: without it nothing changes for an existing instance |
| Proof of ownership | `TXT` record `_status-page.{host}` holding a random value, unique per domain entry | The `CNAME` alone proves nothing: it may be a leftover |
| `CNAME` | Checked and shown, never required | An `ALIAS`, a flattened or a proxied record is valid and cannot be seen |

## 2. Rules

- **Entry.** The host name is parsed as an IDNA domain, then restricted to letters, digits and
  hyphens, two labels at least. IP addresses, ports, wildcards, and the instance's own hosts are
  refused. Ten domains per page, a technical bound on DNS work, not a quota.
- **Claims.** Several organisations may claim the same name; a claim gives nothing and blocks
  nobody. Only one can be active (unique index). Each claim has its own `TXT` value, so publishing
  one organisation's record never helps another.
- **Checks.** Pending domains every 5 minutes for 7 days, then on request only. Active domains
  every hour. When the record has been gone for 48 hours, the domain is released and its new owner
  can activate it. A DNS failure is not an absence: it changes nothing.
- **Serving.** A domain is served when it is active, its page published and its organisation not
  suspended, all read at each request: removal, page deletion and suspension act at once.
- **Isolation.** The host is sorted before any route. A customer domain reaches the public router
  only (`GET` and `HEAD`); the administration, the API, the assistant, `/healthz` and the collector
  routes do not exist there. With custom domains on, any other name that is not one of the
  instance's own gets the same `404`. IP addresses and single-label names (`localhost`, a container
  name) stay accepted: they can never be claimed.
- **Certificate question.** `GET /custom-domains/allowed?domain=…` answers `200` or `404`, on the
  instance's own hosts only, from the condition used for serving. It makes no DNS query.

## 3. Pieces

| Piece | File |
| --- | --- |
| Table `page_domain` | `src/store/migrations/0026_page_domains.sql` (after 0025, already on `main`) |
| Scoped reads and writes, checks to do, host binding | `src/store/pages/domains.rs` |
| Name rules, DNS, checks, worker | `src/page_domains.rs` |
| Sorting by host, certificate question | `src/http/custom_domains.rs` |
| `/api/v1/pages/{page}/domains` | `src/http/manage_domains.rs` |
| Console, page settings | `console/src/pages/page-domains.tsx` |
| Operation guide | `docs/operations/custom-domains.md` |

The host binding uses `HostBindings`, which the public projection already had.

## 4. Checks

`tests/page_domains.rs` with a fake DNS: activation, wrong and missing record, DNS failure, two
organisations on one name, release after 48 hours, page deletion, unpublication, suspension, roles,
other organisation's identifiers, refused names, administration unreachable from a customer
domain, unknown host, certificate question. The proof is the CI of the pull request.

## 5. Not done here

- A real run: DNS records, Caddy and a certificate authority.
- `cloudflare-saas`, and serving a custom domain from the external shell or the frozen copy: a
  custom domain is served by the server itself.
- Allowing custom domains per plan.
