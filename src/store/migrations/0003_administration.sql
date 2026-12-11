-- Phase 2 schema. Apply after the Phase 1 certificate notice migration.
CREATE TABLE account (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    email              TEXT NOT NULL COLLATE NOCASE UNIQUE,
    password_hash      TEXT NOT NULL,
    created_at         INTEGER NOT NULL,
    email_verified_at  INTEGER,
    disabled_at        INTEGER,
    platform_admin     INTEGER NOT NULL DEFAULT 0 CHECK (platform_admin IN (0, 1)),
    locale             TEXT NOT NULL DEFAULT 'en' CHECK (locale IN ('en', 'fr')),
    time_zone          TEXT NOT NULL DEFAULT 'UTC',
    totp_seed          BLOB,
    last_totp_step     INTEGER
);

CREATE TABLE account_session (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id         INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    token_hash         BLOB NOT NULL UNIQUE CHECK (length(token_hash) = 32),
    authenticated_at   INTEGER NOT NULL,
    created_at         INTEGER NOT NULL,
    last_seen_at       INTEGER NOT NULL,
    revoked_at         INTEGER,
    reauthenticated_at INTEGER,
    preferred_org_id   INTEGER REFERENCES organization(id) ON DELETE SET NULL
);
CREATE INDEX account_session_by_account ON account_session(account_id);
CREATE INDEX account_session_by_activity ON account_session(last_seen_at);

CREATE TABLE pre_session (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    token_hash BLOB NOT NULL UNIQUE CHECK (length(token_hash) = 32),
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL CHECK (expires_at > created_at)
);
CREATE INDEX pre_session_by_expiry ON pre_session(expires_at);

CREATE TABLE account_challenge (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id      INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    pre_session_id  INTEGER REFERENCES pre_session(id) ON DELETE CASCADE,
    kind            TEXT NOT NULL CHECK (kind IN ('verify_email', 'reset_password', 'email_sign_in', 'mfa', 'enrol_totp')),
    token_hash      BLOB NOT NULL CHECK (length(token_hash) = 32),
    sealed_payload  BLOB,
    created_at      INTEGER NOT NULL,
    expires_at      INTEGER NOT NULL CHECK (expires_at > created_at),
    consumed_at     INTEGER,
    UNIQUE (account_id, kind, token_hash)
);
CREATE INDEX account_challenge_by_expiry ON account_challenge(expires_at);

CREATE TABLE recovery_code (
    account_id INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    hash       BLOB NOT NULL CHECK (length(hash) = 32),
    used_at    INTEGER,
    PRIMARY KEY (account_id, hash)
);

CREATE TABLE login_throttle (
    subject_type    TEXT NOT NULL CHECK (subject_type IN ('account', 'address')),
    subject_hash    BLOB NOT NULL CHECK (length(subject_hash) = 32),
    window_start    INTEGER NOT NULL,
    failures        INTEGER NOT NULL CHECK (failures > 0),
    next_attempt_at INTEGER NOT NULL,
    PRIMARY KEY (subject_type, subject_hash)
);
CREATE INDEX login_throttle_by_window ON login_throttle(window_start);

CREATE TABLE membership (
    org_id     INTEGER NOT NULL REFERENCES organization(id) ON DELETE CASCADE,
    account_id INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    role       TEXT NOT NULL CHECK (role IN ('owner', 'admin', 'editor', 'viewer')),
    created_at INTEGER NOT NULL,
    PRIMARY KEY (org_id, account_id)
);
CREATE INDEX membership_by_account ON membership(account_id, org_id);

CREATE TABLE invitation (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id      INTEGER NOT NULL REFERENCES organization(id) ON DELETE CASCADE,
    email       TEXT NOT NULL COLLATE NOCASE,
    role        TEXT NOT NULL CHECK (role IN ('owner', 'admin', 'editor', 'viewer')),
    code_hash   BLOB NOT NULL UNIQUE CHECK (length(code_hash) = 32),
    created_at  INTEGER NOT NULL,
    expires_at  INTEGER NOT NULL CHECK (expires_at > created_at),
    accepted_at INTEGER,
    revoked_at  INTEGER
);
CREATE INDEX invitation_by_org_email ON invitation(org_id, email);

CREATE TABLE organization_preference (
    org_id               INTEGER PRIMARY KEY REFERENCES organization(id) ON DELETE CASCADE,
    time_zone            TEXT NOT NULL DEFAULT 'UTC',
    audit_retention_days INTEGER NOT NULL DEFAULT 365 CHECK (audit_retention_days > 0)
);

-- Preserve the existing hash, binding, expiry and last use of imported push tokens.
ALTER TABLE api_token ADD COLUMN issued_by INTEGER REFERENCES account(id) ON DELETE CASCADE;
ALTER TABLE api_token ADD COLUMN created_at INTEGER;
ALTER TABLE api_token ADD COLUMN revoked_at INTEGER;

CREATE TABLE audit_event (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id      INTEGER NOT NULL REFERENCES organization(id) ON DELETE CASCADE,
    actor_kind  TEXT NOT NULL CHECK (actor_kind IN ('account', 'token')),
    actor_id    INTEGER NOT NULL,
    resource    TEXT NOT NULL,
    resource_id INTEGER,
    action      TEXT NOT NULL,
    occurred_at INTEGER NOT NULL
);
CREATE INDEX audit_event_by_org_id ON audit_event(org_id, id);
CREATE INDEX audit_event_by_org_time ON audit_event(org_id, occurred_at);

CREATE TABLE idempotency_record (
    org_id       INTEGER NOT NULL REFERENCES organization(id) ON DELETE CASCADE,
    actor_kind   TEXT NOT NULL CHECK (actor_kind IN ('account', 'token')),
    actor_id     INTEGER NOT NULL,
    method       TEXT NOT NULL,
    path         TEXT NOT NULL,
    key_hash     BLOB NOT NULL CHECK (length(key_hash) = 32),
    fingerprint  BLOB NOT NULL CHECK (length(fingerprint) = 32),
    status       INTEGER NOT NULL CHECK (status BETWEEN 200 AND 399),
    response_json TEXT CHECK (response_json IS NULL OR json_valid(response_json)),
    one_time     INTEGER NOT NULL CHECK (one_time IN (0, 1)),
    created_at   INTEGER NOT NULL,
    CHECK (one_time = 0 OR response_json IS NULL),
    PRIMARY KEY (org_id, actor_kind, actor_id, method, path, key_hash)
);

CREATE TABLE monitor_tag (
    org_id     INTEGER NOT NULL REFERENCES organization(id) ON DELETE CASCADE,
    monitor_id INTEGER NOT NULL,
    tag        TEXT NOT NULL CHECK (length(tag) > 0),
    PRIMARY KEY (org_id, monitor_id, tag),
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE
);
CREATE INDEX monitor_tag_by_tag ON monitor_tag(org_id, tag, monitor_id);

CREATE TABLE maintenance (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id      INTEGER NOT NULL REFERENCES organization(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    description TEXT,
    kind        TEXT NOT NULL CHECK (kind IN ('manual', 'single', 'interval', 'weekdays', 'monthdays', 'cron')),
    schedule    TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(schedule)),
    enabled     INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    started_at  INTEGER,
    ended_at    INTEGER,
    created_at  INTEGER NOT NULL,
    UNIQUE (org_id, id)
);

CREATE TABLE maintenance_monitor (
    org_id         INTEGER NOT NULL REFERENCES organization(id) ON DELETE CASCADE,
    maintenance_id INTEGER NOT NULL,
    monitor_id     INTEGER NOT NULL,
    PRIMARY KEY (org_id, maintenance_id, monitor_id),
    FOREIGN KEY (org_id, maintenance_id) REFERENCES maintenance(org_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE
);
CREATE INDEX maintenance_monitor_by_monitor ON maintenance_monitor(org_id, monitor_id);

CREATE TABLE mail_job (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id          INTEGER REFERENCES organization(id) ON DELETE CASCADE,
    account_id      INTEGER REFERENCES account(id) ON DELETE CASCADE,
    kind            TEXT NOT NULL CHECK (kind IN ('verify_email', 'reset_password', 'email_sign_in', 'invitation')),
    payload         BLOB,
    status          TEXT NOT NULL DEFAULT 'queued' CHECK (status IN ('queued', 'sending', 'sent', 'failed', 'expired')),
    created_at      INTEGER NOT NULL,
    expires_at      INTEGER NOT NULL CHECK (expires_at > created_at),
    next_attempt_at INTEGER NOT NULL,
    lease_until     INTEGER,
    attempts        INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    completed_at    INTEGER,
    CHECK ((status IN ('queued', 'sending')) = (payload IS NOT NULL))
);
CREATE INDEX mail_job_by_org_due ON mail_job(org_id, next_attempt_at);
CREATE INDEX mail_job_by_due ON mail_job(status, next_attempt_at);
CREATE INDEX mail_job_by_account ON mail_job(account_id);

-- Keep the Phase 1 channel identifiers and deliveries while widening the provider
-- check. A test delivery has no monitor and shares the same outbox.
ALTER TABLE notification RENAME TO notification_phase_one;
ALTER TABLE monitor_notification RENAME TO monitor_notification_phase_one;
ALTER TABLE notification_outbox RENAME TO notification_outbox_phase_one;

CREATE TABLE notification (
    id                    INTEGER PRIMARY KEY,
    org_id                INTEGER NOT NULL REFERENCES organization(id),
    name                  TEXT NOT NULL,
    kind                  TEXT NOT NULL CHECK (kind IN ('webhook', 'discord', 'email', 'slack', 'teams', 'telegram', 'ntfy')),
    config                BLOB NOT NULL,
    is_default            INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
    enabled               INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    last_delivery_at      INTEGER,
    last_delivery_outcome TEXT,
    UNIQUE (org_id, id),
    UNIQUE (org_id, name)
);

CREATE TABLE monitor_notification (
    org_id          INTEGER NOT NULL REFERENCES organization(id),
    monitor_id      INTEGER NOT NULL,
    notification_id INTEGER NOT NULL,
    PRIMARY KEY (org_id, monitor_id, notification_id),
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, notification_id) REFERENCES notification(org_id, id) ON DELETE CASCADE
);

CREATE TABLE notification_outbox (
    id              INTEGER PRIMARY KEY,
    org_id          INTEGER NOT NULL REFERENCES organization(id),
    notification_id INTEGER NOT NULL,
    monitor_id      INTEGER,
    payload         TEXT NOT NULL,
    created_at      INTEGER NOT NULL,
    next_attempt_at INTEGER NOT NULL,
    attempts        INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (org_id, notification_id) REFERENCES notification(org_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE
);

INSERT INTO notification (id, org_id, name, kind, config, is_default)
SELECT id, org_id, name, kind, config, is_default FROM notification_phase_one;
INSERT INTO monitor_notification (org_id, monitor_id, notification_id)
SELECT org_id, monitor_id, notification_id FROM monitor_notification_phase_one;
INSERT INTO notification_outbox (id, org_id, notification_id, monitor_id, payload, created_at, next_attempt_at, attempts)
SELECT id, org_id, notification_id, monitor_id, payload, created_at, next_attempt_at, attempts
FROM notification_outbox_phase_one;

DROP TABLE monitor_notification_phase_one;
DROP TABLE notification_outbox_phase_one;
DROP TABLE notification_phase_one;

CREATE INDEX monitor_notification_by_channel ON monitor_notification(org_id, notification_id);
CREATE INDEX notification_outbox_org_due ON notification_outbox(org_id, next_attempt_at);
