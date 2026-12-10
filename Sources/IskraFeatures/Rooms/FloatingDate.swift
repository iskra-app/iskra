import SwiftUI
import IskraDesign

/// The date that floats over the top of a conversation while it is being scrolled — Telegram's.
///
/// Scroll quickly through a week of messages and the dates go past faster than they can be read;
/// the one you are *in* is somewhere above, off the screen. Telegram keeps it pinned under the title
/// for as long as the list is moving, and lets it fade once the list comes to rest (0.3 s in, 0.4 s
/// out — `ChatMessageDateHeader.updateFlashing`). Resting, it is noise: the reader is reading, and the
/// date of what they are reading is a glance up away.
///
/// Worked out without asking where every row is. Each date in the conversation says only when it
/// passes above the line (`DayDividerView`), and the date floating is the latest of those above it —
/// the day whose messages are the ones on the screen. A date that has scrolled so far up that the
/// list has let go of its view never reports coming back down, and that is correct: it is still
/// above.
struct FloatingDates: Equatable {
    private(set) var above: Set<Date> = []

    /// The day the reader is in, or nil while every date is still below the line — the top of the
    /// conversation is on the screen, and its own date is there to be read.
    var current: Date? { above.max() }

    mutating func date(_ date: Date, isAbove: Bool) {
        if isAbove { above.insert(date) } else { above.remove(date) }
    }

    mutating func reset() {
        above.removeAll()
    }
}

/// The capsule itself. Glass, because it floats over the conversation as the title bar does, and is
/// part of the navigation layer rather than of what is being read.
struct FloatingDateLabel: View {
    let date: Date

    var body: some View {
        Text(DayDividerView.label(for: date))
            .font(.caption.weight(.medium))
            .padding(.horizontal, Theme.Spacing.normal)
            .padding(.vertical, Theme.Spacing.tight)
            .navigationGlass(in: .capsule)
            .padding(.top, Theme.Spacing.close)
            .allowsHitTesting(false)
            // Said once, when it changes, rather than on every pass — and it is the dividers, in the
            // list, that VoiceOver reads; this is a picture of one of them.
            .accessibilityHidden(true)
    }
}

extension EnvironmentValues {
    /// Where a date reports passing the top of the conversation. Nil outside a room — a peek, a
    /// search result — where nothing floats.
    @Entry var dayPassesTop: ((Date, Bool) -> Void)?

    /// How far down the scroll view the line is that a date counts as having passed: the top of
    /// what can be seen, under the title bar, plus the room the floating date itself takes.
    @Entry var floatingDateLine: CGFloat = 0
}

struct DayDividerView: View {
    let date: Date

    /// Told when this date passes above the top of the conversation, or comes back below it — what
    /// the floating date over a scrolling room is worked out from. See `FloatingDate`.
    @Environment(\.dayPassesTop) private var dayPassesTop
    @Environment(\.floatingDateLine) private var floatingDateLine

    var body: some View {
        label
            // A Bool, not the position: it changes twice per date per pass of the reader's thumb,
            // where a position would change every frame and redraw the room with it.
            .onGeometryChange(for: Bool.self) { proxy in
                // On the screen, not in the scroll view: the conversation is laid out upside down,
                // and only the window's coordinates say which way is up.
                proxy.frame(in: .global).minY < floatingDateLine
            } action: { isAbove in
                dayPassesTop?(date, isAbove)
            }
    }

    private var label: some View {
        Text(Self.label(for: date))
            .font(.caption.weight(.medium))
            // Bare words, like the time beside a bubble — see `onWallpaperInk`.
            .onWallpaperInk()
            // Enough air to read as a break in the conversation, and no more. At `roomy` on both
            // sides the date was holding a band of empty screen the height of a message either
            // side of it, so a day with two lines in it looked like a day with a hole in it.
            //
            // The air is uneven on purpose: the gap belongs above the date, because the date
            // closes the day before it and *opens* the one under it. Sitting equidistant, it
            // floated between two days and belonged to neither.
            .padding(.top, Theme.Spacing.roomy)
            .padding(.bottom, Theme.Spacing.close)
            .frame(maxWidth: .infinity)
    }

    /// "Сегодня", "Вчера", then "12 июля" — and with the year once the date leaves this
    /// one, because a bare "12 июля" from three years ago dates nothing.
    ///
    /// The weekday is gone on purpose. Nobody recalls a conversation as *Sunday, 12 July*;
    /// the two days worth naming are named, and the rest are read as dates.
    static func label(for date: Date,
                      now: Date = .now,
                      calendar: Calendar = .current) -> String {
        if calendar.isDate(date, inSameDayAs: now) {
            return String(app: Strings.Room.today)
        }
        if let yesterday = calendar.date(byAdding: .day, value: -1, to: now),
           calendar.isDate(date, inSameDayAs: yesterday) {
            return String(app: Strings.Room.yesterday)
        }
        let sameYear = calendar.isDate(date, equalTo: now, toGranularity: .year)
        return date.formatted(sameYear ? .dateTime.day().month(.wide)
                                       : .dateTime.day().month(.wide).year())
    }
}
