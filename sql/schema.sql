-- status-page database schema, version status-delivery-v2.
--
-- One database for every tenant: each table carries the tenant. Apply it
-- once, as the owner, in a single transaction:
--
--   psql "$OWNER_URI" -v ON_ERROR_STOP=1 -f sql/schema.sql
--
-- Collisions stop the script (no IF NOT EXISTS). The collector checks the
-- schema comment (the marker) before every write and refuses any other
-- schema. Only PostgreSQL core features are used: no extension is needed.
BEGIN;
CREATE SCHEMA status;
COMMENT ON SCHEMA status IS 'status-delivery-v2';
SET LOCAL search_path TO status, pg_catalog;

-- Written by the collector from its configuration (insert or rename only).
CREATE TABLE status_tenants (
    slug text PRIMARY KEY CHECK (
        slug ~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$'
        AND slug NOT IN ('api', 'admin', 'data', 'status', 'index', 'pages')
        AND slug !~ '-history$'
    ),
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 100)
);

CREATE TABLE status_services (
    tenant_slug text NOT NULL REFERENCES status_tenants(slug),
    service_id text NOT NULL CHECK (service_id ~ '^[a-z0-9_-]{1,64}$'),
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    display_order integer NOT NULL CHECK (display_order BETWEEN 0 AND 999),
    PRIMARY KEY (tenant_slug, service_id)
);

-- State changes only: one row per outage. An open outage has ended_at NULL.
CREATE TABLE status_outages (
    tenant_slug text NOT NULL,
    service_id text NOT NULL,
    started_at timestamptz NOT NULL,
    ended_at timestamptz,
    duration_seconds bigint GENERATED ALWAYS AS (
        CASE WHEN ended_at IS NULL THEN NULL
             ELSE floor(extract(epoch FROM (ended_at - started_at)))::bigint END
    ) STORED,
    PRIMARY KEY (tenant_slug, service_id, started_at),
    FOREIGN KEY (tenant_slug, service_id) REFERENCES status_services(tenant_slug, service_id),
    CHECK (ended_at IS NULL OR ended_at >= started_at)
);
CREATE UNIQUE INDEX status_outages_one_open_idx ON status_outages (tenant_slug, service_id) WHERE ended_at IS NULL;
CREATE INDEX status_outages_ended_idx ON status_outages (ended_at) WHERE ended_at IS NOT NULL;

-- One summary per UTC day and service, upserted by the collector.
CREATE TABLE status_daily (
    tenant_slug text NOT NULL,
    service_id text NOT NULL,
    day date NOT NULL,
    checks integer NOT NULL CHECK (checks BETWEEN 0 AND 86400),
    up_checks integer NOT NULL CHECK (up_checks >= 0),
    unknown_checks integer NOT NULL CHECK (unknown_checks >= 0),
    down_seconds integer NOT NULL CHECK (down_seconds BETWEEN 0 AND 86400),
    PRIMARY KEY (tenant_slug, service_id, day),
    FOREIGN KEY (tenant_slug, service_id) REFERENCES status_services(tenant_slug, service_id),
    CHECK (up_checks + unknown_checks <= checks)
);
CREATE INDEX status_daily_day_idx ON status_daily (day);

-- Incidents and maintenances, written by an administration tool (not part
-- of the collector) and never purged.
CREATE TABLE status_events (
    event_id uuid PRIMARY KEY,
    tenant_slug text NOT NULL REFERENCES status_tenants(slug),
    kind text NOT NULL CHECK (kind IN ('incident', 'maintenance')),
    title text NOT NULL CHECK (length(title) BETWEEN 1 AND 160),
    state text NOT NULL CHECK (state IN ('investigating', 'identified', 'monitoring', 'resolved', 'scheduled', 'in_progress', 'completed')),
    starts_at timestamptz,
    ends_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    published boolean NOT NULL DEFAULT false,
    CHECK ((kind = 'incident' AND state IN ('investigating', 'identified', 'monitoring', 'resolved')) OR
           (kind = 'maintenance' AND state IN ('scheduled', 'in_progress', 'completed'))),
    CHECK (ends_at IS NULL OR starts_at IS NOT NULL AND ends_at > starts_at)
);
CREATE TABLE status_event_updates (
    update_id uuid PRIMARY KEY,
    event_id uuid NOT NULL REFERENCES status_events(event_id) ON DELETE CASCADE,
    state text NOT NULL,
    message text NOT NULL CHECK (length(message) BETWEEN 1 AND 4000),
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX status_event_updates_event_idx ON status_event_updates (event_id, created_at DESC);
COMMIT;
