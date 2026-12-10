import SwiftUI
#if !ISKRA_X_STANDALONE
import IskraCore
#endif
import IskraDesign

/// Searching inside the open conversation. A field and a list of hits; tapping one closes the sheet
/// and takes the reader to that message — the same jump a reply or a global-search result makes.
///
/// It reuses `SearchHit` and reads exactly like the room list's search results, because it is the
/// same kind of answer to a narrower question: not "which chat holds this" but "where in this chat".
#if !ISKRA_X_STANDALONE
struct RoomSearchView: View {
    let store: RoomSearchStore
    var onOpen: (String) -> Void

    @State private var query = ""
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            RoomSearchPage(query: $query, hits: store.hits.map {
                .init(id: $0.id, senderName: $0.senderName, excerpt: $0.excerpt, timestamp: $0.timestamp)
            }, foundNothing: store.foundNothing, isSearching: store.isSearching, onOpen: onOpen)
            .onChange(of: query) { _, text in store.search(text) }
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(String(app: Strings.Room.searchClose)) { dismiss() }
                }
            }
        }
    }
}
#endif

struct RoomSearchPage: View {
    struct Hit: Identifiable {
        let id: String
        let senderName: String
        let excerpt: String
        let timestamp: Date?
    }

    @Binding var query: String
    let hits: [Hit]
    let foundNothing: Bool
    var isSearching = false
    let onOpen: (String) -> Void

    var body: some View {
        List {
            ForEach(hits) { hit in
                Button {
                    onOpen(hit.id)
                } label: {
                    VStack(alignment: .leading, spacing: Theme.Spacing.tight) {
                        HStack {
                            Text(hit.senderName)
                                .font(.subheadline.weight(.semibold))
                            Spacer(minLength: 0)
                            if let timestamp = hit.timestamp {
                                Text(RoomTimestamp.label(for: timestamp))
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                        }
                        Text(hit.excerpt)
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                            .lineLimit(2)
                    }
                }
                .buttonStyle(.plain)
            }
        }
        .listStyle(.plain)
        .overlay { emptyState }
        .searchable(text: $query, prompt: Text(Strings.Room.searchPrompt))
        .scrollDismissesKeyboard(.immediately)
        .navigationTitle(Text(Strings.Room.searchInChat))
        .toolbarTitleDisplayMode(.inline)
    }

    @ViewBuilder
    private var emptyState: some View {
        if foundNothing, !isSearching {
            ContentUnavailableView.search(text: query)
        } else if hits.isEmpty, !isSearching {
            // Before the first search: a quiet prompt rather than a blank sheet.
            ContentUnavailableView(String(app: Strings.Room.searchInChat),
                                   systemImage: "magnifyingglass")
        }
    }
}
