CREATE TABLE native_group_states (
    room BLOB PRIMARY KEY CHECK(length(room)=32),
    owner BLOB NOT NULL CHECK(length(owner)=32),
    epoch INTEGER NOT NULL CHECK(epoch>=0),
    state BLOB,
    removed BLOB,
    conflict BLOB CHECK(length(conflict)=32),
    CHECK((state IS NULL) != (removed IS NULL)),
    CHECK(state IS NOT NULL OR conflict IS NULL)
) STRICT;

CREATE TABLE native_group_applied (
    room BLOB NOT NULL REFERENCES native_group_states(room),
    epoch INTEGER NOT NULL CHECK(epoch>=0),
    id BLOB NOT NULL CHECK(length(id)=32),
    PRIMARY KEY(room, epoch),
    UNIQUE(room, id)
) STRICT;

CREATE TABLE native_group_outbox (
    room BLOB NOT NULL REFERENCES native_group_states(room),
    epoch INTEGER NOT NULL CHECK(epoch>=0),
    id BLOB NOT NULL CHECK(length(id)=32),
    packet BLOB NOT NULL,
    candidate BLOB,
    PRIMARY KEY(room, epoch),
    UNIQUE(room, id)
) STRICT;

CREATE TABLE native_group_projection (
    room BLOB PRIMARY KEY REFERENCES native_group_states(room),
    account BLOB NOT NULL CHECK(length(account)=32),
    state BLOB NOT NULL
) STRICT;

CREATE TABLE native_group_app_seen (
    room BLOB NOT NULL REFERENCES native_group_states(room),
    wire_hash BLOB NOT NULL CHECK(length(wire_hash)=32),
    PRIMARY KEY(room, wire_hash)
) STRICT;

CREATE TABLE native_group_app_outbox (
    room BLOB NOT NULL REFERENCES native_group_states(room),
    epoch INTEGER NOT NULL CHECK(epoch>=0),
    nonce BLOB NOT NULL CHECK(length(nonce)=32),
    message BLOB NOT NULL CHECK(length(message)=32),
    relay_event BLOB NOT NULL UNIQUE CHECK(length(relay_event)=32),
    event BLOB NOT NULL,
    status INTEGER NOT NULL CHECK(status IN (0,1,2)),
    displays_status INTEGER NOT NULL CHECK(displays_status IN (0,1)),
    PRIMARY KEY(room, nonce)
) STRICT;
CREATE INDEX native_group_app_outbox_status ON native_group_app_outbox(room,epoch,status);
