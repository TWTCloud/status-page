CREATE TABLE update_preferences (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    checking_enabled INTEGER NOT NULL CHECK (checking_enabled IN (0, 1))
) STRICT;

INSERT INTO update_preferences VALUES (1, 1);
