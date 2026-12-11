// Where the page reads its data. Never put a credential here.
//
// These relative paths match `status-page serve` when it serves the page
// for a host name. For a page hosted elsewhere (a CDN), use the absolute
// URLs of the tenant's files, for example:
//   current: 'https://status-data.example.com/acme.json',
//   history: 'https://status-data.example.com/acme-history.json',
window.STATUS_CONFIG = {
  current: 'api/v1/status.json',
  history: 'api/v1/history.json',
};
