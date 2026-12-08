CREATE TABLE channel_identity (
    slot INTEGER PRIMARY KEY CHECK(slot=1),
    account BLOB NOT NULL CHECK(length(account)=32),
    device BLOB NOT NULL CHECK(length(device)=32)
) STRICT;

CREATE TABLE closed_channels (
    id BLOB PRIMARY KEY CHECK(length(id)=32),
    checkpoint BLOB NOT NULL,
    manifest BLOB NOT NULL,
    projection BLOB NOT NULL,
    epoch_key BLOB NOT NULL CHECK(length(epoch_key)=32),
    owner_key BLOB,
    lease_unix INTEGER,
    lease_start INTEGER,
    lease_end INTEGER,
    CHECK((owner_key IS NOT NULL AND lease_unix IS NULL AND lease_start IS NULL AND lease_end IS NULL)
        OR (owner_key IS NULL AND lease_unix IS NOT NULL AND lease_start IS NOT NULL AND lease_end IS NOT NULL))
) STRICT;

CREATE TABLE channel_admin_keys (
    channel BLOB PRIMARY KEY CHECK(length(channel)=32),
    secret BLOB NOT NULL
) STRICT;

CREATE TABLE channel_readers (
    channel BLOB NOT NULL REFERENCES closed_channels(id) ON DELETE CASCADE,
    account BLOB NOT NULL CHECK(length(account)=32),
    device BLOB NOT NULL CHECK(length(device)=32),
    PRIMARY KEY(channel,account,device)
) STRICT;

CREATE TABLE channel_pending (
    channel BLOB PRIMARY KEY CHECK(length(channel)=32),
    checkpoint BLOB NOT NULL,
    challenge BLOB NOT NULL,
    package BLOB NOT NULL,
    delivery BLOB NOT NULL,
    advertisement BLOB NOT NULL,
    unix_start INTEGER NOT NULL,
    monotonic_start INTEGER NOT NULL
) STRICT;

CREATE TABLE channel_bodies (
    channel BLOB NOT NULL REFERENCES closed_channels(id) ON DELETE CASCADE,
    target BLOB NOT NULL CHECK(length(target)=32),
    version BLOB NOT NULL CHECK(length(version)=32),
    clear BLOB NOT NULL,
    PRIMARY KEY(channel,target)
) STRICT;

CREATE TABLE channel_publications (
    channel BLOB NOT NULL REFERENCES closed_channels(id) ON DELETE CASCADE,
    id BLOB NOT NULL CHECK(length(id)=32),
    packet BLOB NOT NULL,
    PRIMARY KEY(channel,id)
) STRICT;
