ALTER TABLE collector_contact ADD COLUMN capabilities_json TEXT CHECK (json_valid(capabilities_json));

CREATE TABLE collector_admin_request (
    request_hash   BLOB PRIMARY KEY NOT NULL CHECK (length(request_hash) = 32),
    command_digest BLOB NOT NULL CHECK (length(command_digest) = 32)
);
