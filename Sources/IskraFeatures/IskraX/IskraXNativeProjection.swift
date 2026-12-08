#if DEBUG
import Foundation
import IskraCore

/// Converts the verified wire projection into the existing chat UI's value types.
enum IskraXNativeProjection {
    typealias Line = IskraXNativeConversationClient.Snapshot.Line
    typealias Room = IskraXNativeConversationClient.Snapshot.Room

    static func summary(_ room: Room, draft: String?,
                        preferences: IskraXNativeConversationClient.RoomPreferences? = nil) -> RoomSummary {
        let last = room.lastMessage
        let preview = last.map { line in
            if line.deleted { return String(localized: CoreStrings.Preview.deleted) }
            return line.text ?? String(localized: CoreStrings.Preview.unreadable)
        }
        var summary = RoomSummary(id: room.id, name: room.name, kind: .direct, privacy: .protected,
                                  lastMessage: preview, lastActivity: last.map { date($0.timestampMs) },
                                  lastMessageMark: last.flatMap(delivery).map(LastMessageMark.init),
                                  isFavourite: preferences?.pinOrder != nil,
                                  isLowPriority: preferences?.archived == true,
                                  isMarkedUnread: preferences?.markedUnread == true)
        summary.draft = draft?.isEmpty == false ? draft : nil
        return summary
    }

    static func message(_ line: Line, quoted: Line?) -> Message {
        let delivery = delivery(line)
        let kind: MessageKind = line.deleted ? .deleted : line.text.map(MessageKind.text) ?? .unreadable
        return Message(
            id: line.id, kind: kind, senderID: line.senderId, senderName: line.senderName, senderAvatarURL: nil,
            isOwn: line.outgoing, timestamp: date(line.timestampMs),
            delivery: delivery, isEdited: !line.deleted && line.edited,
            replyTo: line.deleted ? nil : replyPreview(for: line.replyTo, quoted: quoted),
            reactions: line.deleted ? [] : reactions(line.reactions),
            carriesReadMark: delivery == .read
        )
    }

    private static func delivery(_ line: Line) -> DeliveryStatus? {
        guard line.outgoing, !line.deleted else { return nil }
        return switch line.status {
        case .queued: .sending
        case .sent: .sent
        case .read: .read
        case .failed: .failed(.server)
        case nil: nil
        }
    }

    private static func date(_ milliseconds: Int64) -> Date {
        Date(timeIntervalSince1970: Double(milliseconds) / 1_000)
    }

    private static func replyPreview(for id: String?, quoted: Line?) -> ReplyPreview? {
        guard let id else { return nil }
        if let quoted, quoted.id == id, !quoted.deleted, let text = quoted.text {
            return ReplyPreview(eventID: id, senderName: quoted.senderName, senderID: quoted.senderId, text: text)
        }
        return ReplyPreview(eventID: id, senderName: nil, text: String(localized: CoreStrings.Reply.unavailable))
    }

    private static func reactions(_ values: [Line.Reaction]?) -> [MessageReaction] {
        (values ?? []).compactMap {
            guard $0.count > 0 else { return nil }
            return MessageReaction(key: $0.emoji, count: $0.count, isMine: $0.selected)
        }
    }
}
#endif
