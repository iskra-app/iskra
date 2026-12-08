CREATE TABLE native_room_preferences (
    room BLOB PRIMARY KEY REFERENCES native_rooms(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK(revision BETWEEN 1 AND 4294967295),
    draft TEXT CHECK(length(CAST(draft AS BLOB)) BETWEEN 1 AND 16384),
    archived INTEGER NOT NULL CHECK(archived IN (0,1)),
    pin_order INTEGER UNIQUE CHECK(pin_order BETWEEN 0 AND 4294967295),
    marked_unread INTEGER NOT NULL CHECK(marked_unread IN (0,1)),
    last_read BLOB CHECK(length(last_read)=32),
    FOREIGN KEY (room,last_read) REFERENCES native_observed(room,message)
) STRICT;
