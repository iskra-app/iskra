CREATE TABLE rooms (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    policy TEXT NOT NULL,
    minimum INTEGER NOT NULL,
    local BLOB NOT NULL,
    fixture_peer BLOB NOT NULL
) STRICT;
CREATE TABLE messages (
    seq INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    room TEXT NOT NULL REFERENCES rooms(id),
    text TEXT NOT NULL,
    timestamp_ms INTEGER NOT NULL,
    delivery INTEGER NOT NULL CHECK (delivery BETWEEN 0 AND 3)
) STRICT;
CREATE INDEX messages_in_room ON messages(room, seq);
CREATE TABLE outbox (
    operation TEXT PRIMARY KEY REFERENCES messages(id),
    ciphertext BLOB NOT NULL,
    attempts INTEGER NOT NULL,
    due_ms INTEGER NOT NULL
) STRICT;
CREATE TABLE inbox (
    room TEXT NOT NULL REFERENCES rooms(id),
    operation TEXT NOT NULL,
    ciphertext BLOB NOT NULL,
    PRIMARY KEY (room, operation)
) STRICT;
CREATE TABLE fixture_replies (operation TEXT PRIMARY KEY, ciphertext BLOB NOT NULL) STRICT;
CREATE TABLE fixture_accepted (operation TEXT PRIMARY KEY, room TEXT NOT NULL, ciphertext BLOB NOT NULL) STRICT;
