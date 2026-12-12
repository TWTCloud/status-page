CREATE TABLE collector_contact (
    collector_id     INTEGER PRIMARY KEY REFERENCES location(id) ON DELETE CASCADE,
    last_contact_at  INTEGER NOT NULL,
    offline_since    INTEGER,
    binary_version   TEXT,
    queue_reported_at INTEGER,
    pending          INTEGER,
    bytes            INTEGER,
    oldest_observed_at INTEGER,
    dropped_total    INTEGER
);
CREATE INDEX collector_contact_deadline ON collector_contact(last_contact_at) WHERE offline_since IS NULL;

CREATE TABLE collector_observation (
    org_id           INTEGER NOT NULL,
    monitor_id       INTEGER PRIMARY KEY,
    generation       INTEGER NOT NULL,
    observed_at      INTEGER,
    status           INTEGER CHECK (status BETWEEN 0 AND 3),
    policy_status    INTEGER CHECK (policy_status IN (0, 1, 3)),
    important_at     INTEGER,
    down_count       INTEGER NOT NULL DEFAULT 0,
    interrupted_at   INTEGER,
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE
);

CREATE TABLE collector_receipt (
    uuid            TEXT PRIMARY KEY NOT NULL,
    collector_id    INTEGER NOT NULL REFERENCES location(id) ON DELETE CASCADE,
    org_id          INTEGER NOT NULL REFERENCES organization(id) ON DELETE CASCADE,
    payload_digest  BLOB NOT NULL CHECK (length(payload_digest) = 32),
    received_at     INTEGER NOT NULL,
    observed_at     INTEGER NOT NULL,
    late            INTEGER NOT NULL CHECK (late IN (0, 1)),
    replay_id       TEXT
);
CREATE INDEX collector_receipt_expiry ON collector_receipt(received_at);
CREATE INDEX collector_receipt_collector ON collector_receipt(collector_id);
CREATE INDEX collector_receipt_org ON collector_receipt(org_id);

CREATE TABLE collector_replay (
    collector_id INTEGER NOT NULL REFERENCES location(id) ON DELETE CASCADE,
    replay_id    TEXT NOT NULL,
    completed_at INTEGER,
    PRIMARY KEY (collector_id, replay_id)
);

-- Aggregate only committed, late receipts. A replay can resume after another
-- prolonged interruption, even after its first receipts have expired.
CREATE TABLE collector_replay_scope (
    collector_id      INTEGER NOT NULL,
    replay_id         TEXT NOT NULL,
    org_id            INTEGER NOT NULL REFERENCES organization(id) ON DELETE CASCADE,
    count             INTEGER NOT NULL CHECK (count > 0),
    first_observed_at INTEGER NOT NULL,
    last_observed_at  INTEGER NOT NULL,
    PRIMARY KEY (collector_id, replay_id, org_id),
    FOREIGN KEY (collector_id, replay_id) REFERENCES collector_replay(collector_id, replay_id) ON DELETE CASCADE
);
CREATE INDEX collector_replay_scope_org ON collector_replay_scope(org_id);
CREATE TRIGGER collector_replay_tally AFTER INSERT ON collector_receipt
WHEN NEW.replay_id IS NOT NULL AND NEW.late = 1 BEGIN
    INSERT INTO collector_replay_scope (collector_id, replay_id, org_id, count, first_observed_at, last_observed_at)
    VALUES (NEW.collector_id, NEW.replay_id, NEW.org_id, 1, NEW.observed_at, NEW.observed_at)
    ON CONFLICT(collector_id, replay_id, org_id) DO UPDATE SET
        count = count + 1,
        first_observed_at = min(first_observed_at, excluded.first_observed_at),
        last_observed_at = max(last_observed_at, excluded.last_observed_at);
END;

CREATE TABLE collector_event (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    collector_id INTEGER NOT NULL REFERENCES location(id) ON DELETE CASCADE,
    org_id       INTEGER REFERENCES organization(id) ON DELETE CASCADE,
    kind         TEXT NOT NULL CHECK (kind IN ('collector_offline', 'collector_replay')),
    episode      TEXT NOT NULL,
    occurred_at  INTEGER NOT NULL,
    payload      TEXT NOT NULL CHECK (json_valid(payload))
);
CREATE UNIQUE INDEX collector_event_scope ON collector_event(collector_id, kind, episode, coalesce(org_id, 0));
CREATE INDEX collector_event_org ON collector_event(org_id, id);
ALTER TABLE notification_outbox ADD COLUMN collector_event_id INTEGER REFERENCES collector_event(id) ON DELETE CASCADE;
CREATE INDEX notification_outbox_collector_event ON notification_outbox(collector_event_id);

ALTER TABLE heartbeat ADD COLUMN assignment_generation INTEGER NOT NULL DEFAULT 1;
ALTER TABLE heartbeat ADD COLUMN incident_eligible INTEGER NOT NULL DEFAULT 1 CHECK (incident_eligible IN (0, 1));

DROP TRIGGER incident_important_beat_insert;
CREATE TRIGGER incident_important_beat_insert AFTER INSERT ON heartbeat
WHEN NEW.important = 1 AND NEW.incident_eligible = 1 BEGIN
    INSERT INTO incident_important_beat (org_id, monitor_id, uuid) VALUES (NEW.org_id, NEW.monitor_id, NEW.uuid);
END;

CREATE TRIGGER collector_assignment_reset AFTER UPDATE OF assignment_generation ON monitor
WHEN NEW.assignment_generation <> OLD.assignment_generation BEGIN
    DELETE FROM collector_observation WHERE org_id = OLD.org_id AND monitor_id = OLD.id;
    DELETE FROM monitor_tls WHERE org_id = OLD.org_id AND monitor_id = OLD.id;
    DELETE FROM incident_important_beat WHERE org_id = OLD.org_id AND monitor_id = OLD.id;
    UPDATE incident_observer SET episode = NULL WHERE org_id = OLD.org_id AND monitor_id = OLD.id;
END;

-- Use the same sealed jobs and worker lease for notices sent to platform administrators.
ALTER TABLE mail_job RENAME TO mail_job_before_collectors;
CREATE TABLE mail_job (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id          INTEGER REFERENCES organization(id) ON DELETE CASCADE,
    account_id      INTEGER REFERENCES account(id) ON DELETE CASCADE,
    kind            TEXT NOT NULL CHECK (kind IN ('verify_email', 'reset_password', 'email_sign_in', 'invitation', 'collector_notice')),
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
INSERT INTO mail_job SELECT * FROM mail_job_before_collectors;
-- Keep the sequence even if retention removed the highest historical job.
INSERT INTO sqlite_sequence (name, seq)
    SELECT 'mail_job', 0 WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'mail_job');
UPDATE sqlite_sequence SET seq = max(seq, coalesce(
    (SELECT seq FROM sqlite_sequence WHERE name = 'mail_job_before_collectors'), 0
)) WHERE name = 'mail_job';
DROP TABLE mail_job_before_collectors;
CREATE INDEX mail_job_by_org_due ON mail_job(org_id, next_attempt_at);
CREATE INDEX mail_job_by_due ON mail_job(status, next_attempt_at);
CREATE INDEX mail_job_by_account ON mail_job(account_id);
