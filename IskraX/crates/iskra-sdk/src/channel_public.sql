CREATE TABLE public_channels (
    id BLOB PRIMARY KEY CHECK(length(id)=32),
    checkpoint BLOB NOT NULL,
    manifest BLOB NOT NULL,
    projection BLOB NOT NULL,
    owner_key BLOB,
    relay_key BLOB CHECK(relay_key IS NULL OR length(relay_key)=32),
    frozen INTEGER NOT NULL CHECK(frozen IN (0,1)),
    CHECK((owner_key IS NULL) = (relay_key IS NULL))
) STRICT;

CREATE TABLE public_channel_admin_keys (
    channel BLOB PRIMARY KEY CHECK(length(channel)=32),
    secret BLOB NOT NULL
) STRICT;

CREATE TABLE public_channel_bodies (
    channel BLOB NOT NULL REFERENCES public_channels(id) ON DELETE CASCADE,
    target BLOB NOT NULL CHECK(length(target)=32),
    version BLOB NOT NULL CHECK(length(version)=32),
    content TEXT NOT NULL,
    PRIMARY KEY(channel,target)
) STRICT;

CREATE TABLE public_channel_outbox (
    channel BLOB NOT NULL REFERENCES public_channels(id) ON DELETE CASCADE,
    post BLOB NOT NULL CHECK(length(post)=32),
    event_id BLOB NOT NULL UNIQUE CHECK(length(event_id)=32),
    event BLOB NOT NULL CHECK(length(event) BETWEEN 1 AND 160000),
    acknowledged INTEGER NOT NULL CHECK(acknowledged IN (0,1)),
    PRIMARY KEY(channel,post)
) STRICT;
