-- The release a platform administrator asked a collector to install, kept until it runs it.
CREATE TABLE collector_update (
    collector_id INTEGER PRIMARY KEY REFERENCES location(id) ON DELETE CASCADE,
    version      TEXT NOT NULL,
    requested_at INTEGER NOT NULL,
    failed_at    INTEGER,
    reason       TEXT
);
