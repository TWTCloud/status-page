CREATE TABLE platform_settings (
    id              INTEGER PRIMARY KEY CHECK (id = 1),
    revision        INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    setup_completed INTEGER NOT NULL DEFAULT 0 CHECK (setup_completed IN (0, 1)),
    public_url      TEXT,
    trusted_proxies TEXT,
    smtp            BLOB,
    oidc            BLOB,
    telegram_api    TEXT
);

INSERT INTO platform_settings (id) VALUES (1);
