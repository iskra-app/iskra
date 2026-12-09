CREATE TABLE channel_relay_outbox (
    channel BLOB NOT NULL CHECK(length(channel)=32),
    post BLOB NOT NULL CHECK(length(post)=32),
    event_id BLOB NOT NULL UNIQUE CHECK(length(event_id)=32),
    event BLOB NOT NULL CHECK(length(event) BETWEEN 1 AND 270000),
    acknowledged INTEGER NOT NULL CHECK(acknowledged IN (0,1)),
    PRIMARY KEY(channel,post),
    FOREIGN KEY(channel,post) REFERENCES channel_publications(channel,id) ON DELETE CASCADE
) STRICT;
