CREATE TABLE native_group_workspace_identity (
    slot INTEGER PRIMARY KEY CHECK(slot=1),
    account BLOB NOT NULL CHECK(length(account)=32),
    device BLOB NOT NULL CHECK(length(device)=32)
) STRICT;

CREATE TABLE native_group_workspace_rooms (
    room BLOB PRIMARY KEY REFERENCES native_group_states(room),
    name TEXT NOT NULL CHECK(length(CAST(name AS BLOB)) BETWEEN 1 AND 128),
    package BLOB NOT NULL CHECK(length(package) BETWEEN 1 AND 16384)
) STRICT;

CREATE TABLE native_group_workspace_observed (
    room BLOB NOT NULL REFERENCES native_group_workspace_rooms(room),
    id BLOB NOT NULL CHECK(length(id)=32),
    timestamp_ms INTEGER NOT NULL,
    PRIMARY KEY(room,id)
) STRICT;

CREATE TABLE native_group_workspace_nonce (
    room BLOB NOT NULL REFERENCES native_group_workspace_rooms(room),
    nonce BLOB NOT NULL CHECK(length(nonce)=32),
    logical_time INTEGER NOT NULL CHECK(logical_time>0),
    PRIMARY KEY(room,nonce)
) STRICT;
