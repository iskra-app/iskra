#if ISKRA_X_STANDALONE
import IskraDesign
import SwiftUI

struct ThreadSummaryPreview {
    let replies: Int
    let latestSender: String?
    let latestText: String?
}

struct IskraXForwardPicker: View {
    private typealias Wire = IskraXGroupWire

    private struct Delivery {
        var room: String
        var event: Wire.Line?
        var comment: String?
        var nonce: String
        var attachmentOperation: String?
    }

    let account: IskraXAccountClient
    let sourceRoom: String
    let lines: [IskraXGroupWire.Line]
    let onQueued: (Set<String>) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var destinations: [Wire.Room] = []
    @State private var query = ""
    @State private var chosen: [String] = []
    @State private var comment = ""
    @State private var remaining: [Delivery]?
    @State private var isSending = false
    @State private var failed = false

    private var rooms: [Wire.Room] {
        let search = query.trimmingCharacters(in: .whitespacesAndNewlines)
        return search.isEmpty ? destinations : destinations.filter { $0.name.localizedCaseInsensitiveContains(search) }
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                ShareTargetGrid(items: rooms, title: \.name, selection: Set(chosen), onToggle: toggle) { room in
                    IskraXAvatar(name: room.name, size: Theme.Size.shareFace)
                }
                .disabled(remaining != nil)
                .padding(.horizontal, Theme.Spacing.roomy)
                .padding(.vertical, Theme.Spacing.close)
            }
            .searchable(text: $query, prompt: Text(Strings.Message.Forward.prompt))
            .scrollDismissesKeyboard(.immediately)
            .safeAreaInset(edge: .bottom) {
                if !chosen.isEmpty {
                    ShareSendBar(comment: Binding(get: { comment }, set: { if remaining == nil { comment = $0 } }),
                                 placeholder: String(app: Strings.Message.Forward.comment),
                                 sendLabel: String(app: Strings.Message.Forward.send), count: chosen.count,
                                 isSending: isSending, onSend: { Task { await send() } })
                        .transition(.move(edge: .bottom).combined(with: .opacity))
                }
            }
            .animation(.smooth(duration: Theme.Timing.chrome), value: chosen.isEmpty)
            .navigationTitle(Text(Strings.Message.Forward.title))
            .toolbarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(String(app: Strings.Message.Forward.cancel)) { dismiss() }
                        .disabled(isSending)
                }
            }
        }
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.visible)
        .interactiveDismissDisabled(isSending)
        .task { await load() }
        .alert(String(app: Strings.Problem.title), isPresented: $failed) {
            Button(String(app: Strings.Room.tryAgain)) {
                Task { if chosen.isEmpty { await load() } else { await send() } }
            }
            Button(String(app: Strings.Folders.cancel), role: .cancel) {}
        }
    }

    private func load() async {
        do {
            let result = try await Wire.send(.init(command: "list"), via: account)
            guard let rooms = result.rooms else { throw Wire.Failure.invalid }
            destinations = rooms.filter { $0.status == .active && ($0.direct.map { !$0.blocked && $0.hasPeer } ?? true) }
        } catch is CancellationError {
        } catch { failed = true }
    }

    private func toggle(_ room: Wire.Room) {
        if let index = chosen.firstIndex(of: room.id) { chosen.remove(at: index) }
        else { chosen.append(room.id) }
    }

    private func makeDeliveries() throws -> [Delivery] {
        let comment = comment.trimmingCharacters(in: .whitespacesAndNewlines)
        var deliveries: [Delivery] = []
        for room in chosen {
            for event in lines {
                let operation = try event.attachment.map { _ in try IskraXNativeConversationClient.nonce() }
                deliveries.append(Delivery(room: room, event: event, nonce: try IskraXNativeConversationClient.nonce(),
                                           attachmentOperation: operation))
            }
            if !comment.isEmpty {
                deliveries.append(Delivery(room: room, comment: comment, nonce: try IskraXNativeConversationClient.nonce()))
            }
        }
        return deliveries
    }

    private func send() async {
        guard !isSending, !chosen.isEmpty else { return }
        isSending = true
        var queued: Set<String> = []
        defer {
            isSending = false
            if !queued.isEmpty {
                onQueued(queued)
                let account = account
                let targets = queued
                Task {
                    for room in targets {
                        _ = try? await Wire.send(.init(command: "sync", room: room), via: account)
                    }
                }
            }
        }
        do {
            if remaining == nil { remaining = try makeDeliveries() }
            while let next = remaining?.first {
                if let event = next.event {
                    if let file = event.attachment, let operation = next.attachmentOperation {
                        try await IskraXGroupAttachmentSheet.forwardFile(file, event: event.id, from: sourceRoom,
                                                                       to: next.room, nonce: next.nonce,
                                                                       operation: operation, via: account)
                    } else {
                        _ = try await Wire.send(.init(command: "forward_text", room: next.room, nonce: next.nonce,
                                                      eventId: event.id, sourceRoom: sourceRoom), via: account)
                    }
                } else if let comment = next.comment {
                    _ = try await Wire.send(.init(command: "send", room: next.room, nonce: next.nonce, text: comment),
                                            via: account)
                }
                queued.insert(next.room)
                remaining?.removeFirst()
            }
            dismiss()
        } catch is CancellationError {
        } catch { failed = true }
    }
}
#endif
