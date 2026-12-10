import SwiftUI
import IskraCore
import IskraDesign

/// The end of a tab, which fetches more of the room's history for as long as it is on the screen —
/// Telegram's shared media, which has no button for this.
///
/// For as long as it is *seen*, not once: older history is thin on photographs and files, and a page
/// of twenty-five events very often adds nothing to the tab at all, so a single fetch on appearing
/// would leave the spinner sitting at the bottom of an unchanged list. It goes on paging until the
/// list has grown enough to push it off the screen, the room runs out of history, a page fails (the
/// store stops on that by itself — see `TimelineStore.loadMore`), or a ceiling is reached; scrolling
/// away and back starts it again.
///
/// Not the opening fetch — the conversation has that, explicitly, in `TimelineStore.open()`. This is
/// only the reader asking for *more*, by scrolling, which is the one way of asking the tab has.
struct AutoLoadEarlier: View {
    let timeline: TimelineStore
    @State private var isVisible = false

    var body: some View {
        ProgressView()
            .frame(maxWidth: .infinity)
            .padding(.vertical, Theme.Spacing.normal)
            .onAppear { isVisible = true }
            .onDisappear { isVisible = false }
            .task(id: isVisible) {
                guard isVisible else { return }
                var pages = 0
                while !Task.isCancelled, timeline.canLoadMore, !timeline.didFailToPaginate,
                      pages < Self.pagesPerVisit {
                    await timeline.loadMore()
                    pages += 1
                }
            }
            .accessibilityHidden(true)
    }

    /// Twenty pages is five hundred events: plenty for a screenful of anything, and a bound on how
    /// much history one glance at the bottom of a tab can pull in.
    private static let pagesPerVisit = 20
}

// MARK: - What each tab is made of

/// The pictures and the videos, as a grid — the arrangement the eye can actually search, which a
/// list of filenames is not.
///
/// Telegram's shared media: three square tiles to a row, edge to edge with a hairline between them
/// and no rounded corners — a contact sheet, not a set of cards — broken up by the month each run
/// was sent in, and a video wearing its length in the corner.
///
/// Each month heading and each run of three is a row of the form, not one row holding the whole
/// grid. A lazy grid inside a single list row is not lazy at all — the row is laid out whole — so a
/// room with a few hundred pictures built and fetched every tile the moment the tab opened, and
/// again on every page that arrived. As rows, the form only builds what is on screen.
struct RoomMediaGrid: View {
    let items: [MediaItem]
    /// Opening one opens all of them, swipeable: the index is which one was pressed.
    let open: (Int) -> Void

    private static let perRow = 3

    var body: some View {
        ForEach(MonthGroups.group(items, by: \.timestamp), id: \.month) { group in
            MonthHeader(month: group.month)
            ForEach(Self.rows(of: group.items), id: \.first?.element.id) { row in
                HStack(spacing: Theme.Border.hairline) {
                    ForEach(0..<Self.perRow, id: \.self) { column in
                        if column < row.count {
                            tile(row[column].element, at: row[column].offset)
                        } else {
                            // An empty square keeps a short last row in the same columns as the rest.
                            Color.clear.aspectRatio(1, contentMode: .fit)
                        }
                    }
                }
                .padding(.bottom, Theme.Border.hairline)
            }
        }
    }

    private static func rows<T>(of items: [T]) -> [[T]] {
        stride(from: 0, to: items.count, by: perRow).map { start in
            Array(items[start..<min(start + perRow, items.count)])
        }
    }

    private func tile(_ item: MediaItem, at index: Int) -> some View {
        Button {
                    open(index)
                } label: {
                    // The square is the *container*, and the picture is a passenger inside it.
                    //
                    // Asking the thumbnail itself for `aspectRatio(1, .fill)` is what broke the
                    // grid: `.fill` on the image means "cover the space, overflowing if you must",
                    // and an overflowing view still reports its overflowed size to the layout. A
                    // panorama therefore made its own cell wide, the row it was in grew with it,
                    // and the columns stopped lining up — the clip shape hid the spill without
                    // changing the arithmetic, so the mess was invisible in the cell and obvious
                    // in the grid.
                    //
                    // `Color.clear` with a 1:1 ratio has no opinion of its own and cannot be
                    // pushed around; the overlay is laid out to the square and clipped to it, so
                    // a photograph of any shape produces exactly the same tile.
                    Color.clear
                        .aspectRatio(1, contentMode: .fit)
                        .overlay {
                            MediaThumbnail(attachment: item.attachment)
                        }
                        // Square corners: tiles that touch, the way a contact sheet's do.
                        .clipped()
                        .overlay(alignment: .bottomTrailing) {
                            if item.isVideo { videoBadge(item) }
                        }
                }
                .buttonStyle(.plain)
    }

    /// The length in the corner of a video, Telegram's; a play mark where the length is unknown.
    @ViewBuilder
    private func videoBadge(_ item: MediaItem) -> some View {
        Group {
            if let duration = item.attachment.duration {
                Text(Duration.seconds(duration), format: .time(pattern: .minuteSecond))
                    .font(.caption2.weight(.semibold).monospacedDigit())
            } else {
                Image(systemName: "play.fill")
                    .font(.caption2)
            }
        }
        .foregroundStyle(.white)
        .shadow(color: .black.opacity(0.6), radius: 2)
        .padding(Theme.Spacing.tight)
    }
}

extension View {
    /// A section of a grouped form with no margin either side — the full width of the screen. On
    /// systems before 26, and on the Mac, there is no way to ask, and the section keeps its card's inset.
    @ViewBuilder
    func edgeToEdge(_ isOn: Bool = true) -> some View {
        #if os(iOS)
        if isOn, #available(iOS 26, *) {
            listSectionMargins(.horizontal, 0)
        } else {
            self
        }
        #else
        self
        #endif
    }
}

/// A month's heading over the run of things sent in it — "Октябрь 2026" — Telegram's way of breaking
/// up shared media, so a long history reads as a calendar and not as one undifferentiated wall.
struct MonthHeader: View {
    let month: Date

    var body: some View {
        Text(MonthGroups.label(for: month))
            .font(.subheadline.weight(.semibold))
            .foregroundStyle(.secondary)
            .padding(.horizontal, Theme.Spacing.roomy)
            .padding(.top, Theme.Spacing.normal)
            .padding(.bottom, Theme.Spacing.close)
            .accessibilityAddTraits(.isHeader)
    }
}

/// Things sorted into the months they were sent in, newest month first, keeping each one's place in
/// the whole list — the index is what opens the right picture in the pager.
enum MonthGroups {
    struct Group<Item> {
        let month: Date
        let items: [(offset: Int, element: Item)]
    }

    static func group<Item>(_ items: [Item], by date: KeyPath<Item, Date>,
                            calendar: Calendar = .current) -> [Group<Item>] {
        var groups: [Group<Item>] = []
        var current: (month: Date, items: [(offset: Int, element: Item)])?

        for (index, item) in items.enumerated() {
            let month = calendar.dateInterval(of: .month, for: item[keyPath: date])?.start ?? item[keyPath: date]
            if current?.month != month {
                if let current { groups.append(Group(month: current.month, items: current.items)) }
                current = (month, [])
            }
            current?.items.append((index, item))
        }
        if let current { groups.append(Group(month: current.month, items: current.items)) }
        return groups
    }

    /// "Октябрь 2026": the month as it stands alone (`LLLL` — nominative in Russian, not "октября"),
    /// capitalised, and the year.
    @MainActor static func label(for month: Date, locale: Locale = .current) -> String {
        let text = formatter(for: locale).string(from: month)
        return text.prefix(1).uppercased() + text.dropFirst()
    }

    /// One formatter per locale: building a `DateFormatter` costs more than the formatting, and a
    /// heading is drawn on every pass over the grid.
    @MainActor private static var formatters: [Locale: DateFormatter] = [:]

    @MainActor private static func formatter(for locale: Locale) -> DateFormatter {
        if let formatter = formatters[locale] { return formatter }
        let formatter = DateFormatter()
        formatter.locale = locale
        formatter.setLocalizedDateFormatFromTemplate("LLLLyyyy")
        formatters[locale] = formatter
        return formatter
    }
}

/// The history sorted into the tabs of the info screen, newest first.
///
/// The timeline holds messages the way a conversation reads: oldest at the top, newest at the
/// bottom, which is right for the chat and backwards for every tab. Nobody opens the files tab to
/// find the first file ever sent. Reversed once, here, so the lists cannot disagree about it — and
/// so a link posted this morning is not eleven screens down.
///
/// Worked out as a value, once per change of the timeline and off the main thread. It used to be
/// six computed properties, each starting again from every row, read several times per redraw —
/// and the links tab runs a data detector over every text message, so each page of history that
/// arrived while the tab was open stalled the scroll it was arriving for.
struct RoomContents: Sendable {
    var photos: [MediaItem] = []
    var voices: [MediaItem] = []
    var videoNotes: [MediaItem] = []
    var files: [MediaItem] = []
    var links: [LinkItem] = []

    init() {}

    init(rows: [TimelineRow]) {
        let messages: [Message] = rows.reversed().compactMap { row in
            if case let .message(message) = row { message } else { nil }
        }
        for item in MediaItem.items(from: messages) {
            switch item.kind {
            case .photo, .video: photos.append(item)
            case .voice, .audio: voices.append(item)
            case .videoNote: videoNotes.append(item)
            case .file: files.append(item)
            }
        }
        links = LinkItem.items(from: messages)
    }
}

/// The voice notes, as rows that play where they are.
///
/// Pressing one does not open anything — there is nothing to look at — so it plays in place, on the
/// same `AudioPlayback` the conversation uses. That shared player is what keeps a voice note
/// started here from talking over one started in the chat behind: the speaker has one claimant.
struct RoomVoiceList: View {
    let items: [MediaItem]

    @Environment(\.mediaLoader) private var loader
    @State private var playback = AudioPlayback()

    /// Which note the player is holding. `AudioPlayback` knows whether it is playing and not what
    /// it is playing — it is handed an attachment per call — so the list keeps that half, and a
    /// press on a *different* row stops the old one before starting the new.
    @State private var playing: String?

    var body: some View {
        ForEach(items) { item in
            Button {
                Task { await press(item) }
            } label: {
                RoomContentRow(icon: icon(for: item),
                               title: Text(item.sender),
                               detail: item.attachment.duration.map {
                                   Text(Duration.seconds($0), format: .time(pattern: .minuteSecond))
                               },
                               timestamp: item.timestamp)
            }
            .buttonStyle(.plain)
        }
        // Leaving the screen stops the sound. A voice note that goes on playing out of a list the
        // user has already closed is the app talking to itself.
        .onDisappear { playback.stop() }
    }

    private func icon(for item: MediaItem) -> String {
        playing == item.id && playback.isPlaying ? "pause.circle.fill" : "play.circle.fill"
    }

    private func press(_ item: MediaItem) async {
        if playing != item.id {
            playback.stop()
            playing = item.id
        }
        await playback.toggle(item.attachment, using: loader)
    }
}

/// The round videos. A list rather than a grid, because a video note is watched rather than
/// browsed — and because the thumbnail of one is a face at arm's length, which tiles badly.
struct RoomVideoNoteList: View {
    let items: [MediaItem]

    @State private var openedAt: Int?

    var body: some View {
        ForEach(Array(items.enumerated()), id: \.element.id) { index, item in
            Button {
                openedAt = index
            } label: {
                HStack(spacing: Theme.Spacing.normal) {
                    Color.clear
                        .frame(width: Theme.Size.avatar, height: Theme.Size.avatar)
                        .overlay { MediaThumbnail(attachment: item.attachment) }
                        .clipShape(Circle())

                    RoomContentRow.Labels(title: Text(item.sender),
                                          detail: item.attachment.duration.map {
                                              Text(Duration.seconds($0), format: .time(pattern: .minuteSecond))
                                          },
                                          timestamp: item.timestamp)
                }
                .padding(.vertical, Theme.Spacing.tight)
            }
            .buttonStyle(.plain)
        }
        .mediaViewer(item: Binding(get: { openedAt.map { OpenedIndex(value: $0) } },
                                   set: { openedAt = $0?.value })) { opened in
            MediaPager(items: items, startIndex: opened.value)
        }
    }
}

/// The files, by name — the one tab where the name is the whole of what you are looking for.
struct RoomFileList: View {
    let items: [MediaItem]

    @Environment(\.mediaLoader) private var loader
    @State private var opener = FileOpener()

    var body: some View {
        ForEach(items) { item in
            Button {
                Task { await opener.open(item.attachment, using: loader) }
            } label: {
                // Telegram's file row: a coloured tile with the extension on it, so a PDF is told
                // from a spreadsheet before a word of the name is read.
                HStack(spacing: Theme.Spacing.normal) {
                    FileTypeTile(filename: item.attachment.filename, failed: opener.failed)
                    RoomContentRow.Labels(title: Text(item.attachment.filename),
                                          detail: Text(item.sender),
                                          timestamp: item.timestamp)
                }
                .padding(.vertical, Theme.Spacing.tight)
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
        }
        #if !os(macOS)
        // On iOS the file is previewed inside the app; on the Mac it is handed to whatever opens
        // that kind of file, so there is no sheet to present. Same arrangement as `FileBubble`.
        .sheet(isPresented: .init(get: { opener.previewing != nil },
                                  set: { if !$0 { opener.closePreview() } })) {
            if let file = opener.previewing {
                FilePreview(url: file.url)
                    .ignoresSafeArea()
            }
        }
        #endif
    }
}

extension LinkItem {
    static func items(from messages: [Message]) -> [LinkItem] {
        messages.flatMap { message -> [LinkItem] in
            let body: String? = switch message.kind {
            case let .text(body): body
            case let .notice(body): body
            case let .emote(body): body
            default: nil
            }
            guard let body else { return [] }

            return RichText.links(in: body).map { url in
                LinkItem(id: message.id + "|" + url.absoluteString,
                         url: url,
                         context: body,
                         timestamp: message.timestamp)
            }
        }
    }
}
