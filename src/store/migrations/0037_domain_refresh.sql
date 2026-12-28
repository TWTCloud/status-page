ALTER TABLE monitor_domain_check ADD COLUMN refresh_pending INTEGER NOT NULL DEFAULT 0 CHECK (refresh_pending IN (0, 1));
ALTER TABLE monitor_domain_check ADD COLUMN refresh_attempted_at INTEGER;
