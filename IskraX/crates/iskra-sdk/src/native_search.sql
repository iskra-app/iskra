CREATE TABLE native_search_rows (
    id INTEGER PRIMARY KEY,
    room BLOB NOT NULL REFERENCES native_rooms(id),
    message BLOB NOT NULL CHECK(length(message)=32),
    UNIQUE(room, message)
) STRICT;

CREATE VIRTUAL TABLE native_search USING fts5(body, tokenize='unicode61 remove_diacritics 2');
INSERT INTO native_search(native_search, rank) VALUES ('secure-delete', 1);
