CREATE TABLE native_rooms (
    id BLOB PRIMARY KEY CHECK(length(id)=32),
    local BLOB NOT NULL,
    peer BLOB NOT NULL,
    mls BLOB NOT NULL,
    projection BLOB NOT NULL
) STRICT;
CREATE TABLE native_inbox (
    room BLOB NOT NULL REFERENCES native_rooms(id),
    wire_hash BLOB NOT NULL CHECK(length(wire_hash)=32),
    PRIMARY KEY (room, wire_hash)
) STRICT;
CREATE TABLE native_outbox (
    room BLOB NOT NULL REFERENCES native_rooms(id),
    nonce BLOB NOT NULL CHECK(length(nonce)=32),
    message BLOB NOT NULL CHECK(length(message)=32),
    logical_time INTEGER NOT NULL CHECK(logical_time>0),
    relay_event BLOB NOT NULL UNIQUE CHECK(length(relay_event)=32),
    event BLOB NOT NULL,
    status INTEGER NOT NULL CHECK(status IN (0,1,2)),
    displays_status INTEGER NOT NULL CHECK(displays_status IN (0,1)),
    PRIMARY KEY (room, nonce)
) STRICT;
CREATE INDEX native_outbox_by_room ON native_outbox(room, status);
CREATE TABLE native_observed (
    room BLOB NOT NULL REFERENCES native_rooms(id),
    message BLOB NOT NULL CHECK(length(message)=32),
    timestamp_ms INTEGER NOT NULL,
    PRIMARY KEY (room, message)
) STRICT;
