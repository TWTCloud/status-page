-- What the visitors of a page may subscribe to. Nothing until its owner turns it on.
CREATE TABLE page_subscription (
    org_id  INTEGER NOT NULL,
    page_id INTEGER NOT NULL,
    kind    TEXT NOT NULL CHECK (kind IN ('email')),
    PRIMARY KEY (org_id, page_id, kind),
    FOREIGN KEY (org_id, page_id) REFERENCES status_page(org_id, id) ON DELETE CASCADE
);

-- Only confirmed subscribers. A request waits in page_delivery, sealed, for a day at most.
CREATE TABLE page_subscriber (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id         INTEGER NOT NULL,
    page_id        INTEGER NOT NULL,
    kind           TEXT NOT NULL CHECK (kind IN ('email')),
    address        BLOB NOT NULL,
    address_digest BLOB NOT NULL CHECK (length(address_digest) = 32),
    whole_page     INTEGER NOT NULL CHECK (whole_page IN (0, 1)),
    every_update   INTEGER NOT NULL CHECK (every_update IN (0, 1)),
    created_at     INTEGER NOT NULL,
    UNIQUE (org_id, page_id, kind, address_digest),
    UNIQUE (org_id, page_id, id),
    FOREIGN KEY (org_id, page_id) REFERENCES status_page(org_id, id) ON DELETE CASCADE
);

CREATE TABLE page_subscriber_component (
    org_id        INTEGER NOT NULL,
    page_id       INTEGER NOT NULL,
    subscriber_id INTEGER NOT NULL,
    component_id  INTEGER NOT NULL,
    PRIMARY KEY (org_id, page_id, subscriber_id, component_id),
    FOREIGN KEY (org_id, page_id, subscriber_id) REFERENCES page_subscriber(org_id, page_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, page_id, component_id) REFERENCES page_component(org_id, page_id, id) ON DELETE CASCADE
);
CREATE INDEX page_subscriber_component_by_component ON page_subscriber_component(org_id, page_id, component_id);

-- Who has been told about an open incident, and so must also hear that it is over. The last message
-- each of them was sent, since the same one is announced again when a service joins the incident.
CREATE TABLE page_subscriber_incident (
    org_id        INTEGER NOT NULL,
    page_id       INTEGER NOT NULL,
    incident_id   INTEGER NOT NULL,
    subscriber_id INTEGER NOT NULL,
    update_id     INTEGER NOT NULL,
    PRIMARY KEY (org_id, page_id, incident_id, subscriber_id),
    FOREIGN KEY (org_id, page_id, incident_id) REFERENCES incident(org_id, page_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, page_id, subscriber_id) REFERENCES page_subscriber(org_id, page_id, id) ON DELETE CASCADE
);
CREATE INDEX page_subscriber_incident_by_subscriber ON page_subscriber_incident(org_id, page_id, subscriber_id);

-- Apart from the team's alerts: a page with many subscribers must not delay them.
CREATE TABLE page_delivery (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id          INTEGER NOT NULL,
    page_id         INTEGER NOT NULL,
    subscriber_id   INTEGER,
    incident_id     INTEGER,
    update_id       INTEGER REFERENCES incident_update(id) ON DELETE CASCADE,
    -- The sealed request of somebody who has not confirmed yet.
    request         BLOB,
    expires_at      INTEGER NOT NULL,
    next_attempt_at INTEGER NOT NULL,
    attempts        INTEGER NOT NULL DEFAULT 0,
    CHECK ((request IS NULL) = (subscriber_id IS NOT NULL AND incident_id IS NOT NULL AND update_id IS NOT NULL)),
    FOREIGN KEY (org_id, page_id) REFERENCES status_page(org_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, page_id, subscriber_id) REFERENCES page_subscriber(org_id, page_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, page_id, incident_id) REFERENCES incident(org_id, page_id, id) ON DELETE CASCADE
);
-- The organisations take turns, and confirmations go first.
CREATE INDEX page_delivery_due ON page_delivery(org_id, request IS NULL, next_attempt_at);
CREATE INDEX page_delivery_by_subscriber ON page_delivery(org_id, page_id, subscriber_id, incident_id);
CREATE INDEX page_delivery_by_update ON page_delivery(update_id);

-- Messages written before this migration are never sent.
ALTER TABLE incident_update ADD COLUMN announced INTEGER NOT NULL DEFAULT 0 CHECK (announced IN (0, 1));
UPDATE incident_update SET announced = 1;
CREATE INDEX incident_update_to_announce ON incident_update(id) WHERE announced = 0;
