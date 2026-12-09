import IskraDesign
import SwiftUI

struct EmptyChatList: View {
    var body: some View {
        ContentUnavailableView(String(app: Strings.RoomList.emptyTitle),
                               systemImage: "bubble.left.and.bubble.right",
                               description: Text(Strings.RoomList.emptyMessage))
    }
}

struct NavigationPortraitButton<Portrait: View>: View {
    let title: Text
    let action: () -> Void
    @ViewBuilder let portrait: Portrait

    var body: some View {
        Button(action: action) {
            portrait.padding(Theme.Spacing.tight)
                .navigationGlass(in: .circle)
                .contentShape(.circle)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(title)
    }
}

/// The name, the lock and the line underneath — the part both layouts have in common, told
/// only which way to align.
struct ChatHeaderIdentity: View {
    let name: String
    let isProtected: Bool
    let subtitle: String?
    let alignment: HorizontalAlignment

    var body: some View {
        VStack(alignment: alignment, spacing: 0) {
            HStack(spacing: Theme.Spacing.tight) {
                Text(name)
                    .font(.headline)
                    .lineLimit(1)

                // The same closed lock as the room list, and the only encryption
                // vocabulary on this screen.
                if isProtected {
                    Image(systemName: "lock.fill")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
            }

            if let subtitle {
                Text(subtitle)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
        }
    }
}

extension View {
    /// The list's own look, or the Mac's.
    ///
    /// `.plain` is the app's: flat rows, hairlines drawn by hand between them, and a row that fills
    /// its width. `.sidebar` is what every Mac app's source list is made of — inset rows, a rounded
    /// selection that follows the accent, collapsible headings, and the sidebar material behind all
    /// of it. Neither is reachable from the other by tweaking: they are two list styles, so this is
    /// two branches rather than a value.
    ///
    /// Flipping the switch changes the identity of the view underneath, which rebuilds the list.
    /// That is the right trade here — the switch is thrown once, in settings, by somebody who is
    /// looking at the list precisely to see it change.
    @ViewBuilder
    func roomListStyle(nativeSidebar: Bool) -> some View {
        if nativeSidebar {
            listStyle(.sidebar)
        } else {
            listStyle(.plain)
                #if os(macOS)
                // The side columns stand on the grouped page and the conversation on the plain one
                // (`Color.groupedPage`, `Color.page`), so the window reads as a chat between two
                // columns rather than as one sheet. Not under the native sidebar, which is meant to
                // stand on its own material.
                .scrollContentBackground(.hidden)
                .background(Color.groupedPage)
                // A step in from the column's edges, so a chat — and the capsule that marks the open
                // one — does not run into the window's frame and the divider.
                .contentMargins(.horizontal, Theme.Spacing.close, for: .scrollContent)
                #endif
        }
    }

    func separatorsBetweenRowsOnly(isFirst: Bool, isLast: Bool) -> some View {
        listRowSeparator(isFirst ? .hidden : .automatic, edges: .top)
            .listRowSeparator(isLast ? .hidden : .automatic, edges: .bottom)
    }
}

struct FolderTabStrip: View {
    struct Tab: Identifiable {
        let id: String
        let title: String
        let unread: Int
    }

    let tabs: [Tab]
    @Binding var selection: String
    let title: Text
    let onEdit: () -> Void

    /// One pill under the selected tab, which slides to the next — rather than one pill going out
    /// and another coming in.
    @Namespace private var pill

    /// Where the pill is drawn — the selection, one frame late, on purpose.
    ///
    /// A tap changes two things: which chats the list shows, and where the pill is. The first is a
    /// rebuild of the whole list, and done in the same frame as the start of the slide it took that
    /// frame and the next few with it — the slide ran at what looked like half the frame rate. So
    /// the list changes at once, unanimated, and the pill starts moving on the frame after, when
    /// the heavy part is already over.
    @State private var shown: String?

    var body: some View {
        ScrollViewReader { scroll in
            ScrollView(.horizontal) {
                HStack(spacing: Theme.Spacing.tight) {
                    ForEach(tabs) { tab in
                        tabButton(id: tab.id, title: tab.title, unread: tab.unread)
                    }
                }
                .padding(Theme.Spacing.tight)
            }
            .scrollIndicators(.hidden)
            .navigationGlass(in: .capsule)
            .padding(.horizontal, Theme.Spacing.normal)
            .padding(.vertical, Theme.Spacing.tight)
            .onChange(of: selection) { _, id in
                if shown != id, shown != nil {
                    Task { @MainActor in
                        await Task.yield()
                        withAnimation(Theme.Timing.folderSwitches) { shown = id }
                    }
                }
                withAnimation(.smooth(duration: Theme.Timing.chrome)) { scroll.scrollTo(id, anchor: .center) }
            }
        }
        .contextMenu {
            Button(action: onEdit) {
                Label { title } icon: { Image(systemName: "folder.badge.gearshape") }
            }
        }
    }

    private func tabButton(id: String, title: String, unread: Int) -> some View {
        let isSelected = (shown ?? selection) == id
        return Button {
            guard selection != id else { return }
            selection = id
            Task { @MainActor in
                await Task.yield()
                withAnimation(Theme.Timing.folderSwitches) { shown = id }
            }
        } label: {
            HStack(spacing: Theme.Spacing.tight) {
                Text(title)
                    .lineLimit(1)
                if unread > 0 {
                    Text(unread, format: .number)
                        .font(.caption2.weight(.semibold).monospacedDigit())
                        .padding(.horizontal, Theme.Spacing.tight)
                        .frame(minWidth: Theme.Size.unreadDot * 2)
                        .background(.quaternary, in: Capsule())
                }
            }
            .font(.subheadline.weight(isSelected ? .semibold : .regular))
            .padding(.horizontal, Theme.Spacing.normal)
            .padding(.vertical, Theme.Spacing.close)
            .foregroundStyle(.primary)
            // Grey, and only just there: the tab is where you are, not a button to press — the
            // accent is for what can be pressed. A plain colour, not a hierarchical style, which
            // glass would turn vibrant (see `AccentTheme.solid`).
            .background {
                if isSelected {
                    Capsule()
                        .fill(Color.gray.opacity(Theme.Opacity.selectedTab))
                        .matchedGeometryEffect(id: "selected", in: pill)
                }
            }
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .id(id)
        .accessibilityAddTraits(isSelected ? [.isButton, .isSelected] : .isButton)
    }
}

/// One of the three ways into a room at the top of "New chat": an icon in the accent, and words.
struct NewChatActionRow: View {
    let title: Text
    let systemImage: String

    var body: some View {
        #if os(macOS)
        // By hand rather than a `Label`: a Mac list lays a label's symbol out at its own width,
        // and `person.3`, the widest, pushed its words past the others'. One column for the
        // symbols, so the words start in one place.
        //
        // And larger than a Mac list's own line of small print — the phone's row, near enough:
        // these are the three things the sheet is for.
        HStack(spacing: Theme.Spacing.normal) {
            Image(systemName: systemImage)
                .foregroundStyle(.tint)
                .frame(width: Theme.Size.actionRowIcon)
            title
        }
        .font(.title3)
        .padding(.vertical, Theme.Spacing.close)
        #else
        Label {
            title
        } icon: {
            Image(systemName: systemImage)
                .foregroundStyle(.tint)
        }
        #endif
    }
}

#if os(macOS)
/// The search field the phone draws under a title, drawn by hand for a Mac sheet.
struct SheetSearchField: View {
    @Binding var text: String
    let prompt: LocalizedStringResource

    @FocusState private var isFocused: Bool

    var body: some View {
        HStack(spacing: Theme.Spacing.close) {
            Image(systemName: "magnifyingglass")
                .foregroundStyle(.secondary)
            TextField(text: $text, prompt: Text(prompt)) {
                Text(prompt)
            }
            .textFieldStyle(.plain)
            .focused($isFocused)
            if !text.isEmpty {
                Button {
                    text = ""
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .foregroundStyle(.secondary)
                }
                .buttonStyle(.plain)
                .accessibilityLabel(Text(Strings.RoomList.clearSearch))
            }
        }
        .font(.title3)
        .padding(.horizontal, Theme.Spacing.normal)
        .padding(.vertical, Theme.Spacing.close)
        .background(.fill.tertiary, in: RoundedRectangle(cornerRadius: Theme.Radius.control, style: .continuous))
        // Typing straight away, as the toolbar's field let you.
        .onAppear { isFocused = true }
    }
}
#endif


/// The original list row. Transports project their own preview and status into the same slots.
struct ChatListRowLayout<Avatar: View, Marks: View, Badge: View>: View {
    let name: String
    let compact: Bool
    let isProtected: Bool
    var isTyping = false
    let preview: Text
    let date: Date?
    @ViewBuilder let avatar: Avatar
    @ViewBuilder let marks: Marks
    @ViewBuilder let badge: Badge
    @Environment(\.locale) private var locale

    var body: some View {
        HStack(spacing: Theme.Spacing.normal) {
            avatar
            VStack(alignment: .leading, spacing: compact ? Theme.Spacing.withinRun : Theme.Spacing.tight) {
                HStack(spacing: Theme.Spacing.tight) {
                    Text(name).font(.body.weight(.semibold)).lineLimit(1)
                    if isProtected {
                        Image(systemName: "lock.fill").font(.caption2).foregroundStyle(.secondary)
                            .accessibilityHidden(true)
                    }
                    Spacer(minLength: 0)
                    marks
                    if let date {
                        Text(RoomTimestamp.label(for: date, locale: locale)).font(.caption).foregroundStyle(.secondary)
                    }
                }
                HStack(alignment: .top, spacing: Theme.Spacing.close) {
                    preview.font(.subheadline)
                        .foregroundStyle(isTyping ? AnyShapeStyle(.accentInk) : AnyShapeStyle(.secondary))
                        .contentTransition(.opacity)
                        .animation(.smooth(duration: Theme.Timing.chrome), value: isTyping)
                        .lineLimit(2, reservesSpace: true)
                    Spacer(minLength: 0)
                    badge
                }
            }
        }
        .listRowInsets(compact
                       ? EdgeInsets(top: Theme.Spacing.close, leading: 0, bottom: Theme.Spacing.close, trailing: 0)
                       : EdgeInsets(top: Theme.Spacing.normal, leading: Theme.Spacing.roomy,
                                    bottom: Theme.Spacing.normal, trailing: Theme.Spacing.roomy))
        .contentShape(.rect)
        .accessibilityElement(children: .combine)
    }
}
