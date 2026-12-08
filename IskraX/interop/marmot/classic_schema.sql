CREATE TABLE IF NOT EXISTS iskra_classic_route (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    endpoint TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS iskra_classic_rooms (
    id TEXT PRIMARY KEY NOT NULL,
    title TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS iskra_classic_messages (
    room TEXT NOT NULL REFERENCES iskra_classic_rooms(id),
    id TEXT NOT NULL,
    operation TEXT,
    author TEXT NOT NULL,
    text TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    outgoing INTEGER NOT NULL CHECK (outgoing IN (0, 1)),
    acknowledged INTEGER NOT NULL CHECK (acknowledged IN (0, 1)),
    PRIMARY KEY (room, id),
    UNIQUE (room, operation)
) STRICT;

CREATE TABLE IF NOT EXISTS iskra_classic_outbox (
    seq INTEGER PRIMARY KEY,
    wire_id TEXT NOT NULL UNIQUE,
    room TEXT REFERENCES iskra_classic_rooms(id),
    message TEXT,
    kind INTEGER NOT NULL,
    wire TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS iskra_classic_admissions (
    operation TEXT PRIMARY KEY NOT NULL,
    request TEXT NOT NULL,
    room TEXT NOT NULL REFERENCES iskra_classic_rooms(id)
) STRICT;

CREATE TABLE IF NOT EXISTS iskra_classic_invitations (
    event_id TEXT PRIMARY KEY NOT NULL,
    inviter TEXT NOT NULL,
    room TEXT NOT NULL REFERENCES iskra_classic_rooms(id)
) STRICT;
