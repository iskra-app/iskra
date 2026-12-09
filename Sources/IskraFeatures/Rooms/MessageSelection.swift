import SwiftUI
import IskraCore
import IskraDesign

/// Several messages chosen at once — Telegram's "Select": started from a message's menu with that
/// message ticked, and for as long as it lasts a tap on a message ticks it instead of doing what a
/// tap usually does. The composer gives its place to a bar that says how many are chosen and
/// offers what can be done to all of them together.
///
/// The IDs are kept in the order they were ticked only for the count; what is *done* with them
/// follows the conversation's own order (`ordered(in:)`), because a forward or a copy that came
/// out in the order of the taps would be the conversation shuffled.
struct MessageSelection: Equatable {
    private(set) var ids: Set<String>

    init(_ first: String) {
        ids = [first]
    }

    func contains(_ id: String) -> Bool { ids.contains(id) }

    mutating func toggle(_ id: String) {
        if ids.contains(id) { ids.remove(id) } else { ids.insert(id) }
    }

    /// The chosen rows, as the conversation has them, top to bottom.
    func ordered(in rows: [TimelineRow]) -> [Message] {
        rows.compactMap(\.message).filter { ids.contains($0.id) }
    }

    /// What "Copy" puts on the clipboard. One message is its words, as its own menu copies them;
    /// several are a transcript — who, when, what — because a run of bare lines pasted somewhere
    /// else no longer says who said which. A picture contributes its caption, and nothing when it
    /// has none.
    static func transcript(of messages: [Message]) -> String? {
        let said = messages.compactMap { message -> (Message, String)? in
            words(of: message).map { (message, $0) }
        }
        guard !said.isEmpty else { return nil }
        if said.count == 1 { return said[0].1 }
        return said.map { message, words in
            "\(message.senderName), [\(message.timestamp.formatted(date: .numeric, time: .shortened))]\n\(words)"
        }
        .joined(separator: "\n\n")
    }

    private static func words(of message: Message) -> String? {
        switch message.kind {
        case let .text(body), let .notice(body), let .emote(body): body
        default: message.members.compactMap { $0.captioned?.caption }.first
        }
    }
}
