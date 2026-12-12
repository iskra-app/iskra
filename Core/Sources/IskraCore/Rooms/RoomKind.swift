import Foundation
import MatrixRustSDK

/// What a room *is*: a conversation with one person, a conversation with several, or a
/// container for other rooms.
///
/// One question asked in one place, because the answer used to be reassembled from flags at
/// every screen that needed it — and the flags do not mean what they look like. A group with
/// two people in it is a group; a personal chat that a third person was invited into is still
/// a personal chat. Neither is decided by counting heads.
public enum RoomKind: String, Sendable, Equatable, Hashable, Codable {
    /// Not a chat at all — a space, which is a room whose contents are other rooms.
    case space
    /// Started as a conversation with one person: `is_direct` on the invitation, and the room
    /// listed in the account's `m.direct`.
    case direct
    /// Everything else.
    case group
}

extension RoomKind {
    /// The order matters. A space is a room too, and asking it whether it is personal or group
    /// is a question with no right answer — so it is settled first and never reaches the other
    /// two.
    init(_ info: RoomInfo) {
        if info.isSpace {
            self = .space
        } else if info.isDirect {
            self = .direct
        } else {
            self = .group
        }
    }
}

/// The room as the screens need it. Internal on purpose: `RoomInfo` is an SDK type, and nothing
/// above `IskraCore` is allowed to see one.
extension RoomInfo {
    var kind: RoomKind { RoomKind(self) }

    /// There is exactly one other person here *right now*.
    ///
    /// Deliberately not the same question as `kind == .direct`, and the two answer different
    /// screens. This one is about layout — whether a face and a name belong above every
    /// incoming message — and it changes the moment somebody else is invited in. What the room
    /// *is* does not.
    ///
    /// The counts are zero for a room the client has not synced yet, and "zero people" is not
    /// an answer; there the SDK's own summary is the better guess.
    var isOneToOne: Bool {
        guard isDirect else { return false }
        let people = joinedMembersCount + invitedMembersCount
        return people == 0 ? isDm : people <= 2
    }

    /// The other person, as the server summarises them.
    ///
    /// The heroes are the server's shorthand for a room with no name of its own, and they
    /// normally leave the current user out — normally, not always, and a chat with nobody but
    /// yourself in it has only you. Filtering keeps your own face and your own name out of a
    /// conversation that is supposed to be with somebody else.
    func counterpart(besides ownUserID: String?) -> RoomHero? {
        heroes.first { $0.userId != ownUserID }
    }

    /// What to call the room on screen.
    ///
    /// A room with no name is normal in Matrix — most personal chats have none — so this falls
    /// back to whoever is in it rather than showing a raw room ID to a human.
    ///
    /// And above all of that sits the name this device was told to use, in a personal chat where
    /// the user has given one: see `LocalNames`. It is applied *here*, at the single place a room
    /// gets its name, rather than at each of the screens that show one — the list, the header, the
    /// info screen and the forward picker would otherwise each have to remember, and the one that
    /// forgot would be the screen where a friend's real name suddenly reappeared.
    ///
    /// Personal chats only. A group's name is shared with everybody in it, and showing one member
    /// a private version of it is how two people end up unable to talk about the same room.
    func title(besides ownUserID: String?, localName: (String) -> String? = { LocalNames.name(for: $0) }) -> String {
        if kind == .direct, let local = localName(id) { return local }
        return serverTitle(besides: ownUserID)
    }

    /// The name the *server* would give it, with no nickname over the top.
    ///
    /// Kept apart from `title` for the screens that have to survive a rename happening while they
    /// are open: a nickname is set on this device and no sync follows it, so nothing will hand
    /// them a fresh `RoomInfo` to recompute from. They hold this instead, and put the nickname
    /// back on it when one arrives. See `TimelineStore.adopt`.
    func serverTitle(besides ownUserID: String?) -> String {
        displayName
            ?? counterpart(besides: ownUserID)?.displayName
            ?? heroes.first?.displayName
            ?? String(core: CoreStrings.Room.untitled)
    }

    /// The picture to show for the room.
    ///
    /// In a personal chat this falls back to the other person's, and it has to: a one-to-one
    /// room almost never carries an avatar of its own, and the picture a person expects beside
    /// a conversation with Аня is Аня's. The name has always fallen back this way — the picture
    /// did not, which is why personal chats showed a name beside a circle of initials while the
    /// face was sitting in the same `RoomInfo` all along.
    ///
    /// In a group it must *not* fall back. A hero is one member, picked by the server to
    /// describe the room; putting their photograph up as the room's own would label a group
    /// with the face of whoever happened to be listed first.
    func pictureURL(besides ownUserID: String?) -> String? {
        if let avatarUrl, !avatarUrl.isEmpty { return avatarUrl }
        guard kind == .direct else { return nil }
        return counterpart(besides: ownUserID)?.avatarUrl
    }

    /// The people the server offers as a description of this room, minus the user themselves.
    ///
    /// The comment on `pictureURL` says why one hero's photograph must never become a group's
    /// avatar: it would label the room with the face of whoever happened to be listed first.
    /// Several of them together is the other answer to the same question, and the honest one —
    /// a group looks like the people in it. Three, because a fourth in a 44-point circle is a
    /// smudge, and in that order, because the server's order is stable and a cluster that
    /// reshuffles itself between syncs reads as a glitch.
    func faces(besides ownUserID: String?, cached: [RoomFace] = []) -> [RoomFace] {
        let others = heroes
            .filter { $0.userId != ownUserID }
            .prefix(4)
            .map { RoomFace(id: $0.userId, name: $0.displayName ?? $0.userId, avatarURL: $0.avatarUrl) }
        if others.isEmpty, !cached.isEmpty { return cached }
        if others.isEmpty, let ownUserID, !ownUserID.isEmpty {
            return [RoomFace(id: ownUserID, name: ownUserID)]
        }
        return others
    }

    /// What a generated face for this room is computed from.
    ///
    /// The room's own ID, except in a personal chat, where the picture beside the name is the
    /// other person's and so the creature standing in for it has to be *theirs* — the same one
    /// they wear beside their messages inside the room, and in every other chat they are in.
    /// Seeding that from the room ID instead would give one person a different face per
    /// conversation, which is the opposite of what a face is for.
    func avatarSeed(besides ownUserID: String?) -> String {
        guard kind == .direct, let counterpart = counterpart(besides: ownUserID) else { return id }
        return counterpart.userId
    }
}

extension RoomInfo {
    /// Named rooms can have no sync heroes. Read a few joined profiles already on this device.
    func cachedGroupFaces(in room: Room, besides ownID: String?) async -> [RoomFace] {
        guard kind == .group, avatarUrl == nil, heroes.isEmpty,
              let iterator = try? await room.membersNoSync() else { return [] }
        var result: [RoomFace] = []
        while result.count < 4, let members = iterator.nextChunk(chunkSize: 16), !members.isEmpty {
            for member in members where member.membership == .join && !member.isServiceMember && member.userId != ownID {
                result.append(RoomFace(id: member.userId, name: member.displayName ?? member.userId, avatarURL: member.avatarUrl))
                if result.count == 4 { break }
            }
        }
        return result
    }
}
