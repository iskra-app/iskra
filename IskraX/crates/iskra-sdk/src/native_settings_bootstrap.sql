CREATE TABLE IF NOT EXISTS native_settings_bootstrap_offer (
    room BLOB NOT NULL REFERENCES native_group_states(room),
    source_epoch INTEGER NOT NULL CHECK(source_epoch>=0),
    control BLOB NOT NULL CHECK(length(control)=32),
    welcome BLOB NOT NULL CHECK(length(welcome)=32),
    checkpoint BLOB NOT NULL,
    sender BLOB NOT NULL CHECK(length(sender)=32),
    target BLOB NOT NULL CHECK(length(target)=32),
    PRIMARY KEY (room,source_epoch)
) STRICT;

CREATE TABLE IF NOT EXISTS native_settings_bootstrap_challenge (
    invite BLOB NOT NULL,
    event BLOB NOT NULL,
    request BLOB NOT NULL,
    PRIMARY KEY(invite,event),
    FOREIGN KEY(invite,event) REFERENCES native_group_pending_welcome(invite,event_id)
        ON DELETE CASCADE
) STRICT;

CREATE TABLE IF NOT EXISTS native_settings_bootstrap_snapshot (
    room BLOB NOT NULL REFERENCES native_organization_sync(room),
    epoch INTEGER NOT NULL CHECK(epoch>=0),
    operation BLOB NOT NULL CHECK(length(operation)=32),
    intent BLOB NOT NULL CHECK(length(intent)=32),
    ciphertext BLOB NOT NULL CHECK(length(ciphertext)=32),
    packet BLOB NOT NULL,
    PRIMARY KEY(room,operation),
    UNIQUE(room,ciphertext)
) STRICT;
