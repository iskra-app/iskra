CREATE TABLE native_organization_sync_carrier (
    room BLOB NOT NULL,
    ciphertext BLOB NOT NULL CHECK(length(ciphertext)=32),
    event_id BLOB NOT NULL UNIQUE CHECK(length(event_id)=32),
    event BLOB NOT NULL,
    PRIMARY KEY (room,ciphertext),
    FOREIGN KEY (room,ciphertext) REFERENCES native_organization_sync_outbox(room,ciphertext)
) STRICT;

CREATE TABLE native_organization_sync_ack (
    event_id BLOB NOT NULL REFERENCES native_organization_sync_carrier(event_id),
    origin BLOB NOT NULL CHECK(length(origin)=32),
    PRIMARY KEY (event_id,origin)
) STRICT;
