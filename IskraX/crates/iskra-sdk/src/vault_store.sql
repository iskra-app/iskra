CREATE TABLE vault_scope (
    slot INTEGER PRIMARY KEY CHECK(slot=1),
    digest BLOB NOT NULL CHECK(length(digest)=32)
) STRICT;

CREATE TABLE vault_head (
    slot INTEGER PRIMARY KEY CHECK(slot=1),
    revision INTEGER NOT NULL CHECK(revision>0),
    hash BLOB NOT NULL CHECK(length(hash)=32),
    complete INTEGER NOT NULL CHECK(complete IN (0,1))
) STRICT;

CREATE TABLE vault_objects (
    hash BLOB PRIMARY KEY CHECK(length(hash)=32),
    bytes BLOB NOT NULL
) STRICT;

CREATE TABLE vault_outbox (
    hash BLOB PRIMARY KEY REFERENCES vault_objects(hash)
) STRICT;

CREATE TABLE vault_ack (
    replica BLOB NOT NULL CHECK(length(replica)=32),
    object BLOB NOT NULL REFERENCES vault_outbox(hash),
    PRIMARY KEY (replica,object)
) STRICT;
