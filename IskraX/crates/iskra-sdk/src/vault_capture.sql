CREATE TABLE vault_capture_floor (
    slot INTEGER PRIMARY KEY CHECK(slot=1),
    hash BLOB NOT NULL CHECK(length(hash)=32)
) STRICT;

CREATE TABLE vault_capture_versions (
    id BLOB PRIMARY KEY CHECK(length(id)=32),
    revision BLOB NOT NULL CHECK(length(revision)=8),
    digest BLOB CHECK(digest IS NULL OR length(digest)=32)
) STRICT;

CREATE TABLE vault_capture_scan (
    slot INTEGER PRIMARY KEY CHECK(slot=1),
    room BLOB NOT NULL CHECK(length(room)=32),
    device BLOB NOT NULL CHECK(length(device)=32),
    source BLOB NOT NULL CHECK(length(source)=32),
    last_author BLOB NOT NULL CHECK(length(last_author)=32),
    last_event BLOB NOT NULL CHECK(length(last_event)=32),
    base_revision INTEGER CHECK(base_revision IS NULL OR base_revision>0),
    base_hash BLOB CHECK(base_hash IS NULL OR length(base_hash)=32),
    CHECK((base_revision IS NULL) = (base_hash IS NULL))
) STRICT;

CREATE TABLE vault_capture_objects (
    hash BLOB PRIMARY KEY REFERENCES vault_objects(hash) ON DELETE CASCADE
) STRICT;
