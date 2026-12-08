CREATE TABLE IF NOT EXISTS native_group_forks (
    room BLOB PRIMARY KEY CHECK(length(room)=32) REFERENCES native_group_states(room),
    evidence BLOB NOT NULL,
    replacement BLOB UNIQUE CHECK(length(replacement)=32)
        REFERENCES native_group_states(room),
    proof BLOB,
    CHECK((replacement IS NULL) = (proof IS NULL))
) STRICT;
