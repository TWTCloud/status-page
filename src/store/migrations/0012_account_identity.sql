-- Identities from an identity provider or a trusted proxy, linked to accounts.
-- An account is found by (issuer, subject), never by email alone.
CREATE TABLE account_identity (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    provider   TEXT NOT NULL,
    issuer     TEXT NOT NULL,
    subject    TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE (issuer, subject),
    UNIQUE (account_id, issuer)
);

-- The provider named by identity events, a configured name made of a-z, 0-9 and -.
ALTER TABLE audit_event ADD COLUMN provider TEXT;
