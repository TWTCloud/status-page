CREATE TABLE collector_pairing_code (
    collector_id INTEGER PRIMARY KEY REFERENCES location(id) ON DELETE CASCADE,
    installation TEXT NOT NULL,
    hash         BLOB UNIQUE CHECK (length(hash) = 32),
    issued_by    INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    expires_at   INTEGER NOT NULL,
    key_hash     BLOB CHECK (length(key_hash) = 32),
    connected    INTEGER NOT NULL DEFAULT 0 CHECK (connected IN (0, 1))
);
