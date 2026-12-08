CREATE TABLE native_organization_sync (
    room BLOB PRIMARY KEY REFERENCES native_group_states(room),
    snapshot BLOB NOT NULL
) STRICT;

CREATE TABLE native_organization_sync_inbox (
    room BLOB NOT NULL REFERENCES native_organization_sync(room),
    ciphertext BLOB NOT NULL CHECK(length(ciphertext)=32),
    PRIMARY KEY(room,ciphertext)
) STRICT;

CREATE TABLE native_organization_sync_outbox (
    room BLOB NOT NULL REFERENCES native_organization_sync(room),
    epoch INTEGER NOT NULL CHECK(epoch>=0),
    operation BLOB NOT NULL CHECK(length(operation)=32),
    intent BLOB NOT NULL CHECK(length(intent)=32),
    ciphertext BLOB NOT NULL CHECK(length(ciphertext)=32),
    packet BLOB NOT NULL,
    PRIMARY KEY(room,operation),
    UNIQUE(room,ciphertext)
) STRICT;
