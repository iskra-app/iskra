import Observation

/// An existing bubble can change without waking the list that places it.
@MainActor @Observable
public final class TimelineRowContent {
    public private(set) var row: TimelineRow

    fileprivate init(_ row: TimelineRow) { self.row = row }

    func update(_ value: TimelineRow) {
        if row != value { row = value }
    }
}

public struct TimelinePosition: Identifiable, Equatable {
    /// Stable through the transition from a pending send to its server echo.
    public let id: String
    public let eventID: String
    public let index: Int
    public let followsEvent: Bool
    public let opensDay: Bool
    public let content: TimelineRowContent

    public static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.content === rhs.content && lhs.eventID == rhs.eventID && lhs.index == rhs.index
            && lhs.followsEvent == rhs.followsEvent && lhs.opensDay == rhs.opensDay && lhs.id == rhs.id
    }
}

@MainActor @Observable
public final class TimelinePresentation {
    public private(set) var positions: [TimelinePosition] = []
    @ObservationIgnored private var indices: [String: Int] = [:]

    func position(for id: String) -> TimelinePosition? {
        indices[id].map { positions[$0] }
    }

    func publish(_ rows: [TimelineRow], identity: (TimelineRow) -> String) {
        var next: [TimelinePosition] = []
        next.reserveCapacity(rows.count)
        var followsEvent = false
        var opensDay = false
        for (index, row) in rows.enumerated() {
            let id = identity(row)
            let content = position(for: id)?.content ?? TimelineRowContent(row)
            content.update(row)
            next.append(TimelinePosition(id: id, eventID: row.id, index: index,
                                         followsEvent: followsEvent, opensDay: opensDay, content: content))
            if case .event = row { followsEvent = true } else { followsEvent = false }
            opensDay = row.isDivider
        }
        guard next != positions else { return }
        indices.removeAll(keepingCapacity: true)
        for position in next { indices[position.id] = position.index }
        positions = next
    }
}
