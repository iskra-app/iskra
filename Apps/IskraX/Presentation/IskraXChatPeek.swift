#if ISKRA_X_STANDALONE
import IskraDesign
import SwiftUI

struct IskraXChatPeekGesture: ViewModifier {
    let enabled: Bool
    let open: () -> Void

    func body(content: Content) -> some View {
        if enabled {
            content
                #if os(iOS)
                .overlay {
                    MessageHold(duration: Theme.Timing.peekLift, onPressingChanged: { _ in },
                                onHold: open, cancelsTouches: true)
                }
                #endif
                .accessibilityAction(named: Text(Strings.RoomList.Peek.peek), open)
        } else {
            content
        }
    }
}

struct IskraXChatPeekTimeline: View {
    let account: IskraXAccountClient
    let room: IskraXGroupWire.Room
    @State private var lines: [IskraXGroupWire.Line]?
    @State private var failed = false

    var body: some View {
        Group {
            if failed {
                ContentUnavailableView(String(app: Strings.Room.loadFailedTitle), systemImage: "exclamationmark.bubble",
                                       description: Text(Strings.Room.loadFailedMessage))
            } else if let lines, lines.isEmpty {
                ContentUnavailableView(String(app: Strings.Room.emptyTitle), systemImage: "bubble.left.and.bubble.right")
            } else if let lines {
                let byID = Dictionary(uniqueKeysWithValues: lines.map { ($0.id, $0) })
                ScrollView {
                    LazyVStack(spacing: 0) {
                        ForEach(lines) { line in
                            if let message = line.message(quoted: line.replyTo.flatMap { byID[$0] },
                                                          disclosesRead: false, carriesReadMark: false) {
                                IskraXTextMessageRow(message: message, isOneToOne: room.direct != nil)
                            }
                        }
                    }
                    .padding(.horizontal, Theme.Spacing.normal)
                    .padding(.bottom, Theme.Spacing.close)
                }
                .scrollIndicators(.hidden)
                .defaultScrollAnchor(.bottom)
            } else {
                ProgressView()
            }
        }
        .task(id: room.id) {
            do {
                // Reading the durable local projection leaves receipts and the outbox untouched.
                let response = try await IskraXGroupWire.send(.init(command: "timeline", room: room.id), via: account)
                guard let messages = response.messages else { throw IskraXGroupWire.Failure.invalid }
                lines = messages
            } catch is CancellationError {
            } catch { failed = true }
        }
    }
}
#endif
