# Custom domains for status pages

An organisation can serve its status page on its own name, for example
`status.example.com`, with two DNS records and no server of its own. The server
that runs Status Page obtains and renews the certificates through its reverse
proxy. Nothing is charged per domain or per request.

Custom domains are off until the operator names a target.

## What the operator sets up

1. **DNS.** Create `pages.example.net`, the name customers will point to, as an
   `A` and `AAAA` record on the reverse proxy.
2. **Status Page.** Start the server with
   `STATUS_PAGE_CUSTOM_DOMAINS_TARGET=pages.example.net`, or in the settings file:

   ```json
   { "custom_domains": { "target": "pages.example.net" } }
   ```

   The variable wins over the file. Empty, it turns custom domains off.
3. **Reverse proxy.** It must obtain a certificate at the first visit to a new
   name. Caddy does it with
   [on-demand TLS](https://caddyserver.com/docs/automatic-https#on-demand-tls):

   ```caddy
   {
       on_demand_tls {
           ask http://127.0.0.1:8786/custom-domains/allowed
       }
   }

   # The instance itself: administration, API, pages under /p/.
   app.example.net {
       reverse_proxy 127.0.0.1:8786
   }

   # Every other name: customer domains.
   https:// {
       tls {
           on_demand
       }
       reverse_proxy 127.0.0.1:8786
   }
   ```

   `127.0.0.1:8786` is the server's HTTP port on the host. Between containers of
   one network, use the container name, such as `http://status-page:8787`.
   Never leave out `ask`: without it, anyone can make the proxy request
   certificates.
4. **Trusted proxy.** Add the address of the proxy to the
   [trusted proxies](../../README.md#settings-and-storage), or all visitors share
   one request limit.

Caddy keeps the visitor's `Host`, on which everything here depends. Ports 80 and
443 must be reachable from the Internet for the certificate authority.

## What turns on with the target

The server then sorts requests by host name before anything else:

| Host | Reaches |
| --- | --- |
| Host of `public_url` and `public_origin` | everything, as before |
| IP address, or name without a dot (`localhost`, `status-page`) | everything, as before |
| Active custom domain of a published page | that page, its public data and feeds, read only |
| Any other name | the same `404` |

A collector or a script that reaches the server through another internal name
with a dot must switch to the public address, an IP address or a short name.

`GET /custom-domains/allowed?domain=NAME` answers `200` for an active domain of
a published page and `404` otherwise. It reads the database only.

## What the organisation does

In **Status pages → a page → Settings → Custom domains** of the new console, add
the domain, then create the two records shown:

| Type | Name | Value |
| --- | --- | --- |
| `TXT` | `_status-page.status.example.com` | `status-page-verification=…` |
| `CNAME` | `status.example.com` | `pages.example.net` |

The server looks for the `TXT` record every five minutes for seven days, then
when someone presses **Check**. Once found, the domain is active and the first
visit obtains the certificate, which takes a few seconds.

Keep the `TXT` record: it is checked every hour. When it has been gone for
48 hours, the domain is released. This is how a name that changed owner can be
used by its new one. A DNS failure releases nothing.

The root of a domain (`example.com`) cannot hold a `CNAME`. Use the `ALIAS` or
flattened record of the DNS provider. If the domain has `CAA` records, they must
allow the certificate authority of the proxy.

Removing the domain, unpublishing or deleting the page, and suspending the
organisation stop the service at once. The proxy keeps the certificate until it
expires, but the server answers `404`.

## API

`/api/v1/pages/{page}/domains`: `GET`, `POST {"hostname": "…"}`. Then
`DELETE …/domains/{domain}` and `POST …/domains/{domain}/check`. Changes need the
right to manage pages. A page has ten domains at most.

## Limits

- A custom domain is served by the server itself, not by page files hosted
  elsewhere (`shell_origin`) nor by the frozen copy.
- Behind Cloudflare's proxy or a Cloudflare Tunnel, other people's domains need
  Cloudflare for SaaS, which is not built in. Point the target straight to the
  reverse proxy, without Cloudflare's proxy.
- Certificate authorities limit how many certificates they issue. Check those of
  yours before you open this to many customers.
