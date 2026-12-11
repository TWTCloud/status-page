-- Example grants, for databases where you can create roles. Review and
-- adapt before use; nothing here runs automatically. Many managed offers
-- give a single role: then the collector uses it, and these grants serve as
-- documentation of what it needs.
--
-- CREATE ROLE status_collector LOGIN PASSWORD '...';   -- set outside Git
-- CREATE ROLE status_admin LOGIN PASSWORD '...';       -- future admin tool

GRANT USAGE ON SCHEMA status TO status_collector, status_admin;

-- Collector: catalog from its configuration, outages and daily summaries,
-- read-only access to events. It never needs DDL.
GRANT SELECT, INSERT, UPDATE ON status.status_tenants, status.status_services TO status_collector;
GRANT SELECT, INSERT, UPDATE, DELETE ON status.status_outages, status.status_daily TO status_collector;
GRANT SELECT ON status.status_events, status.status_event_updates TO status_collector;

-- Administration (incidents and maintenance): events only.
GRANT SELECT ON status.status_tenants, status.status_services TO status_admin;
GRANT SELECT, INSERT, UPDATE, DELETE ON status.status_events, status.status_event_updates TO status_admin;
