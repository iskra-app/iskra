#if ISKRA_X_STANDALONE
import IskraDesign
import SwiftUI
#if os(macOS)
import AppKit
#else
import UIKit
#endif

enum PrivacyStatus { case protected }

struct RoomSummary {
    enum Kind { case direct, group }
    let id: String
    let name: String
    let kind: Kind
    let privacy: PrivacyStatus
}

struct RoomRow: View {
    let room: RoomSummary
    var compact = false
    var preview: IskraXGroupWire.RoomPreview?
    var draft: String?
    var pinned = false
    var unread = false
    var blocked = false
    var needsInvitation = false

    @Environment(\.accent) private var accent
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        ChatListRowLayout(name: room.name, compact: compact, isProtected: room.privacy == .protected,
                          preview: previewText, date: preview?.timestampMs.map {
                              Date(timeIntervalSince1970: Double($0) / 1_000)
                          }) {
            IskraXAvatar(name: room.name, size: compact ? Theme.Size.roomAvatarCompact : Theme.Size.roomAvatar)
        } marks: {
            if needsInvitation {
                Image(systemName: "person.badge.plus")
                    .accessibilityLabel(IskraXGroupStrings.text("Invite a verified device"))
            }
            if blocked {
                Image(systemName: "person.crop.circle.badge.xmark")
                    .accessibilityLabel(IskraXGroupStrings.text("Contact blocked"))
            }
            if pinned {
                Image(systemName: "pin.fill").accessibilityLabel(Text(Strings.RoomList.pinned))
            }
            if let delivery {
                Image(systemName: delivery.symbol).accessibilityLabel(Text(delivery.label))
            }
        } badge: {
            if unread {
                Circle().fill(accent.solid(in: scheme))
                    .frame(width: Theme.Size.unreadDot, height: Theme.Size.unreadDot)
                    .accessibilityLabel(Text(Strings.RoomList.hasUnread))
            }
        }
        .font(.caption)
    }

    private var previewText: Text {
        if let draft, !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return Text(Strings.RoomList.draft(draft.split(whereSeparator: \.isNewline).joined(separator: " "))).italic()
        }
        guard let preview else { return Text(verbatim: " ") }
        if preview.deleted { return Text(CoreStrings.Preview.deleted) }
        if let file = preview.attachment {
            if file.sticker == true {
                return Text(Image(systemName: "face.smiling")) + Text(verbatim: " ") + Text("iskraX.sticker.title")
            }
            return Text(Image(systemName: "doc")) + Text(verbatim: " " + file.filename)
        }
        return Text(verbatim: preview.text ?? " ")
    }

    private var delivery: DeliveryStatus? {
        guard preview?.outgoing == true else { return nil }
        switch preview?.status {
        case .queued: return .sending
        case .sent: return .sent
        case .read: return .read
        case .failed: return .failed(.server)
        case nil: return nil
        }
    }
}

struct RoomTitle: View {
    let name: String
    let privacy: PrivacyStatus
    let subtitle: String?
    let open: () -> Void

    var body: some View {
        Button(action: open) {
            ChatHeaderIdentity(name: name, isProtected: privacy == .protected, subtitle: subtitle, alignment: .center)
            .frame(maxWidth: Theme.Size.roomHeader)
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityLabel([name, subtitle].compactMap { $0 }.joined(separator: ", "))
    }
}

struct IskraXRoomIdentityToolbar: ToolbarContent {
    let name: String
    let subtitle: String
    let openDetails: () -> Void

    var body: some ToolbarContent {
        #if os(macOS)
        ToolbarItem(placement: .navigation) {
            Button(action: openDetails) {
                HStack(spacing: Theme.Spacing.close) {
                    IskraXAvatar(name: name, size: Theme.Size.avatarSmall)
                    ChatHeaderIdentity(name: name, isProtected: true, subtitle: subtitle, alignment: .leading)
                }
                .frame(maxWidth: Theme.Size.roomHeader, alignment: .leading)
                .padding(.leading, Theme.Spacing.close)
            }
            .buttonStyle(.plain)
        }
        .outsideToolbarGlass()
        #else
        ToolbarItem(placement: .principal) {
            RoomTitle(name: name, privacy: .protected, subtitle: subtitle, open: openDetails)
        }
        .outsideToolbarGlass()
        ToolbarItem(placement: .primaryAction) {
            NavigationPortraitButton(title: Text(Strings.Room.detailsTitle), action: openDetails) {
                IskraXAvatar(name: name, size: Theme.Size.avatarToolbar)
            }
        }
        .outsideToolbarGlass()
        #endif
    }
}

enum DeliveryStatus {
    enum Failure { case server }
    case sending, sent, read, failed(Failure)

    var symbol: String {
        switch self {
        case .sending: "clock"
        case .sent: "checkmark"
        case .read: "eye.fill"
        case .failed: "exclamationmark.circle"
        }
    }

    var label: LocalizedStringResource {
        switch self {
        case .sending: Strings.Delivery.sending
        case .sent: Strings.Delivery.sent
        case .read: Strings.Delivery.read
        case .failed: Strings.Room.sendFailedTitle
        }
    }
}

enum MessageKind {
    case text(String), poll(Poll), deleted, unreadable

    var displayed: String {
        switch self {
        case let .text(text): text
        case let .poll(poll): poll.question
        case .deleted: String(localized: CoreStrings.Preview.deleted)
        case .unreadable: String(localized: CoreStrings.Preview.unreadable)
        }
    }
}

struct ReplyPreview {
    let eventID: String
    let senderName: String?
    var senderID: String? = nil
    let text: String
}

struct MessageReaction: Identifiable {
    var id: String { key }
    let key: String
    let count: Int
    let isMine: Bool
}

struct Message: Identifiable {
    let id: String
    let kind: MessageKind
    let senderID: String
    let senderName: String
    let senderAvatarURL: String?
    let isOwn: Bool
    let timestamp: Date
    let delivery: DeliveryStatus?
    let isEdited: Bool
    var replyTo: ReplyPreview? = nil
    let reactions: [MessageReaction]
    var carriesReadMark = false
    var isForwarded = false
}

enum ComposerContext {
    case replying(Message)
    case editing(Message)

    var message: Message {
        switch self {
        case let .replying(message), let .editing(message): message
        }
    }

    var isEditing: Bool {
        if case .editing = self { return true }
        return false
    }
}

struct IskraXTextMessageRow: View {
    let message: Message
    let isOneToOne: Bool
    var onReply: (() -> Void)?
    var onOpenReply: ((String) -> Void)?
    var onEdit: (() -> Void)?
    var onDelete: (() -> Void)?
    var onReaction: ((String?) -> Void)?
    var onForward: (() -> Void)?
    var onThread: (() -> Void)?
    var onSelect: (() -> Void)?
    var onVote: (([String]) -> Void)?
    var onEndPoll: (() -> Void)?
    var favorite: (title: LocalizedStringResource, isSaved: Bool, toggle: () -> Void)?
    var readHere: (title: LocalizedStringResource, mark: () -> Void)?
    var readReceipt: (title: LocalizedStringResource, send: () -> Void)?
    var file: (name: String, size: String, sticker: Bool, open: () -> Void)?
    var stickerPreview: Data?
    var saveSticker: (() -> Void)?
    var onRetry: (() -> Void)?

    @AppStorage(MessageLayout.storageKey) private var layout: MessageLayout = .default
    @State private var selectingText = false

    var body: some View {
        Group {
            if layout == .compact {
                IskraXMessageMenu(message: message, sections: sections, onReaction: reaction,
                                   isPicture: stickerPreview != nil, isCompact: true) { compactRow }
            } else {
                bubbleRow
            }
        }
        .modifier(SwipeToReply(canReply: onReply != nil,
                               dragsToward: layout == .bubbles && message.isOwn ? .leading : .trailing,
                               onReply: { onReply?() }))
        .pageSheet(isPresented: $selectingText) {
            NavigationStack {
                ScrollView {
                    Text(message.kind.displayed)
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding()
                }
                .navigationTitle(String(app: Strings.Message.Menu.selectText))
                .toolbarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .confirmationAction) {
                        Button(String(app: Strings.Folders.done)) { selectingText = false }
                    }
                }
            }
        }
    }

    private var reaction: ((String) -> Void)? {
        onReaction.map { action in { action($0) } }
    }

    private var compactRow: some View {
        HStack(alignment: .top, spacing: Theme.Spacing.close) {
            IskraXAvatar(name: message.senderName, size: Theme.Size.avatarSmall)
            VStack(alignment: .leading, spacing: Theme.Spacing.tight) {
                HStack {
                    Text(message.senderName).font(.caption.weight(.medium)).foregroundStyle(.secondary)
                    Spacer(minLength: 0)
                    messageMarks
                }
                messageContent
                if !message.reactions.isEmpty {
                    ViewThatFits(in: .horizontal) {
                        HStack(spacing: Theme.Spacing.tight) { reactionLabels }
                        VStack(alignment: .leading, spacing: Theme.Spacing.tight) { reactionLabels }
                    }
                }
            }
        }
        .padding(.top, Theme.Spacing.betweenSenders)
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var messageContent: some View {
        VStack(alignment: .leading, spacing: Theme.Spacing.close) {
            if message.isForwarded {
                Text(Strings.Message.forwarded)
                    .font(.caption.weight(.medium))
                    .foregroundStyle(.secondary)
            }
            if let quote = message.replyTo {
                ReplyQuote(reply: quote, style: layout == .compact ? .plain : (message.isOwn ? .own : .incoming),
                           onOpen: onOpenReply.map { open in { open(quote.eventID) } })
            }
            if let stickerPreview, let image = Image(mediaData: stickerPreview) {
                image.resizable().scaledToFit().frame(maxWidth: 140, maxHeight: 140)
                    .accessibilityLabel(Text("iskraX.sticker.title"))
            } else if let file {
                IskraXMessageTapButton(waitsForDoubleTap: onReaction != nil, action: file.open) {
                    Label {
                        VStack(alignment: .leading, spacing: Theme.Spacing.tight) {
                            if file.sticker { Text("iskraX.sticker.title") }
                            else { Text(file.name) }
                            Text(file.size).font(.caption).foregroundStyle(.secondary)
                        }
                    } icon: { Image(systemName: file.sticker ? "face.smiling" : "doc") }
                }
            } else if case let .poll(poll) = message.kind {
                PollBubble(poll: poll, style: message.isOwn ? .own : .incoming, canVote: onVote != nil) { choices in
                    onVote?(choices)
                }
            } else {
                Text(message.kind.displayed)
            }
        }
    }

    private var bubbleRow: some View {
        HStack(alignment: .bottom, spacing: Theme.Spacing.close) {
            if message.isOwn { Spacer(minLength: Theme.Spacing.roomy) }
            if !message.isOwn && !isOneToOne {
                IskraXAvatar(name: message.senderName, size: Theme.Size.avatarSmall)
            }
            if message.isOwn { messageMarks }
            VStack(alignment: .leading, spacing: Theme.Spacing.tight) {
                if !message.isOwn && !isOneToOne {
                    Text(message.senderName).font(.caption.weight(.semibold)).foregroundStyle(.secondary)
                }
                IskraXMessageMenu(message: message, sections: sections, onReaction: reaction,
                                   isPicture: stickerPreview != nil) {
                    messageContent
                        .messageBubble(message.isOwn ? .own : .incoming)
                        .overlay(alignment: message.isOwn ? .bottomLeading : .bottomTrailing) {
                            BubbleReactions(message: message, onToggle: { onReaction?($0) },
                                            allowChanges: onReaction != nil)
                        }
                        .padding(.bottom, message.reactions.isEmpty ? 0 : Theme.Reaction.overhang)
                }
            }
            if !message.isOwn {
                messageMarks
                Spacer(minLength: Theme.Spacing.roomy)
            }
        }
        .padding(.top, Theme.Spacing.betweenSenders)
    }

    private var sections: [MessageMenuSection] {
        var main: [MessageMenuAction] = []
        if let onRetry { main.append(.init(title: Strings.Room.tryAgain, systemImage: "arrow.clockwise", perform: onRetry)) }
        if let onReply { main.append(.init(title: Strings.MessageMenu.reply, systemImage: "arrowshape.turn.up.left", perform: onReply)) }
        if let onThread {
            main.append(.init(title: Strings.Thread.replyInThread, systemImage: "bubble.left.and.text.bubble.right",
                              perform: onThread))
        }
        if let onForward {
            main.append(.init(title: Strings.Message.Menu.forward, systemImage: "arrowshape.turn.up.right", perform: onForward))
        }
        if let onEdit { main.append(.init(title: Strings.MessageMenu.edit, systemImage: "pencil", perform: onEdit)) }
        if case let .text(text) = message.kind, file == nil {
            main.append(.init(title: Strings.MessageMenu.copy, systemImage: "doc.on.doc", perform: { Clipboard.copy(text) }))
            main.append(.init(title: Strings.Message.Menu.selectText, systemImage: "text.cursor",
                              perform: { selectingText = true }))
        }
        if let saveSticker {
            main.append(.init(title: LocalizedStringResource("iskraX.sticker.save"), systemImage: "face.smiling", perform: saveSticker))
        }
        if let favorite {
            main.append(.init(title: favorite.title, systemImage: favorite.isSaved ? "star.slash" : "star", perform: favorite.toggle))
        }
        if let readHere { main.append(.init(title: readHere.title, systemImage: "bookmark", perform: readHere.mark)) }
        if let readReceipt { main.append(.init(title: readReceipt.title, systemImage: "eye", perform: readReceipt.send)) }

        if let onSelect {
            main.append(.init(title: Strings.Message.Menu.select, systemImage: "checkmark.circle", perform: onSelect))
        }
        if case let .poll(poll) = message.kind, poll.hasVoted, let onVote {
            main.append(.init(title: Strings.Poll.retract, systemImage: "arrow.uturn.backward.circle", perform: { onVote([]) }))
        }
        var groups = main.isEmpty ? [] : [MessageMenuSection(actions: main)]
        var destructive: [MessageMenuAction] = []
        if let onEndPoll {
            destructive.append(.init(title: Strings.Poll.end, systemImage: "stop.circle",
                                     manner: .destructive, perform: onEndPoll))
        }
        if let onDelete {
            destructive.append(.init(title: Strings.MessageMenu.delete, systemImage: "trash",
                                     manner: .destructive, perform: onDelete))
        }
        if !destructive.isEmpty { groups.append(.init(actions: destructive)) }
        let date = message.timestamp.formatted(date: .abbreviated, time: .standard)
        let timestamp: LocalizedStringResource = switch message.delivery {
        case .sending, .failed: "\(date)"
        default: Strings.Message.Menu.sentAt(date)
        }
        groups.append(.init(actions: [.init(title: timestamp, systemImage: "clock", manner: .fact)]))
        return groups
    }

    private var messageMarks: some View {
        HStack(spacing: Theme.Spacing.tight) {
            Text(message.timestamp, format: .dateTime.hour().minute())
            if message.isEdited { Text(Strings.MessageMenu.edited) }
            if let delivery = message.delivery, showsDelivery {
                Image(systemName: delivery.symbol).accessibilityLabel(Text(delivery.label))
            }
        }
        .font(.caption2)
        .foregroundStyle(.secondary)
    }

    private var showsDelivery: Bool {
        if case .read = message.delivery { return message.carriesReadMark }
        return true
    }

    private var reactionLabels: some View {
        ForEach(message.reactions) { reaction in
            ReactionPill(reaction: reaction) { onReaction?(reaction.key) }
                .disabled(onReaction == nil)
        }
    }

}

private struct IskraXMessageTapButton<Label: View>: View {
    @Environment(\.messageTaps) private var taps
    let waitsForDoubleTap: Bool
    let action: () -> Void
    @ViewBuilder let label: () -> Label

    var body: some View {
        Button {
            if waitsForDoubleTap, let taps { taps.single(action) }
            else if taps?.wasSpentByPress() != true { action() }
        } label: {
            label()
        }
        .buttonStyle(.plain)
    }
}

struct IskraXTextComposer: View {
    @Binding var draft: String
    var context: ComposerContext?
    var onCancelContext: () -> Void = {}
    var canSubmit = true
    var onFocusChange: ((Bool) -> Void)?
    let onSend: () -> Void
    var onChooseAttachment: ((IskraXGroupAttachmentSheet.Source) -> Void)?
    var onChoosePoll: (() -> Void)?
    var onChooseSticker: (() -> Void)?
    @FocusState private var draftFocused: Bool
    @State private var selection: TextSelection?
    @State private var attachmentsOpen = false
    @State private var controlsHeight: CGFloat = Theme.Size.composerControl
    @Namespace private var attachmentGlass
    @ScaledSize(Theme.Size.composerControl) private var control

    var body: some View {
        VStack(spacing: Theme.Spacing.close) {
            if let context {
                HStack {
                    ReplyQuote(reply: ReplyPreview(eventID: context.message.id,
                        senderName: context.isEditing ? String(app: Strings.Room.editingMessage) : context.message.senderName,
                        text: context.message.kind.displayed), style: .plain)
                    Spacer(minLength: 0)
                    Button(action: onCancelContext) { Image(systemName: "xmark.circle.fill") }
                        .buttonStyle(.plain)
                        .accessibilityLabel(Text(Strings.Folders.cancel))
                }
                .padding(.horizontal, Theme.Spacing.roomy)
            }
            NavigationGlassGroup(spacing: Theme.Spacing.close) {
                HStack(alignment: .bottom, spacing: Theme.Spacing.close) {
                    if (onChooseAttachment != nil || onChoosePoll != nil), context?.isEditing != true {
                        Button {
                            withAnimation(attachmentMorph) { attachmentsOpen.toggle() }
                        } label: {
                            ComposerControlIcon(symbol: "plus", size: control,
                                                rotation: .degrees(attachmentsOpen ? 45 : 0))
                        }
                        .buttonStyle(.plain)
                        .navigationGlassID("attach", in: attachmentGlass)
                        .accessibilityLabel(Text(Strings.Room.attach))
                        .accessibilityAddTraits(attachmentsOpen ? .isSelected : [])
                    }
                    TextField(String(app: Strings.Room.messagePlaceholder), text: $draft,
                              selection: $selection, axis: .vertical)
                        .focused($draftFocused)
                        .textFieldStyle(.plain)
                        .lineLimit(1...5)
                        .submitLabel(.send)
                        .composerReturnKey(text: $draft, selection: $selection, isFocused: draftFocused, send: {
                            if canSubmit && !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { onSend() }
                        })
                        .padding(.horizontal, Theme.Spacing.roomy)
                        .padding(.vertical, Theme.Spacing.normal)
                        .frame(minHeight: control)
                        .navigationGlass(in: .rect(cornerRadius: Theme.Radius.bubble, style: .continuous))
                    if let onChooseSticker, context?.isEditing != true {
                        Button(action: onChooseSticker) {
                            ComposerControlIcon(symbol: "face.smiling", size: control)
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(Text("iskraX.sticker.picker"))
                    }
                    if draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                       context?.isEditing != true, let onChooseAttachment {
                        Button {
                            draftFocused = false
                            attachmentsOpen = false
                            onChooseAttachment(.voice)
                        } label: { ComposerControlIcon(symbol: "mic.fill", size: control) }
                        .buttonStyle(.plain)
                        .accessibilityLabel(Text(Strings.Room.recordVoice))
                    } else {
                        Button(action: onSend) {
                            ComposerControlIcon(symbol: context?.isEditing == true ? "checkmark" : "arrow.up",
                                                size: control, isPrimary: true)
                        }
                        .buttonStyle(.plain)
                        .accessibilityIdentifier("Room.send")
                        .accessibilityLabel(Text(context?.isEditing == true ? Strings.Room.doneEditing : Strings.Room.send))
                        .disabled(!canSubmit || draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                }
                .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { controlsHeight = $0 }
                .overlay(alignment: .bottomLeading) {
                    if attachmentsOpen, context?.isEditing != true {
                        VStack(alignment: .leading, spacing: Theme.Spacing.close) {
                            if let onChooseAttachment {
                                attachmentChoice("photos", title: Strings.Room.attachPhoto, systemImage: "photo") { onChooseAttachment(.photos) }
                                attachmentChoice("file", title: Strings.Room.attachFile, systemImage: "doc") { onChooseAttachment(.file) }
                                attachmentChoice("voice", title: Strings.Room.recordVoice, systemImage: "mic") { onChooseAttachment(.voice) }
                            }
                            if let onChoosePoll {
                                attachmentChoice("poll", title: Strings.Poll.attach, systemImage: "chart.bar.xaxis", choose: onChoosePoll)
                            }
                        }
                        .padding(.bottom, controlsHeight + Theme.Spacing.close)
                    }
                }
            }
        }
        .padding(.horizontal, Theme.Spacing.normal)
        .padding(.bottom, Theme.Spacing.close)
        .onChange(of: draftFocused) { _, focused in onFocusChange?(focused) }
        .onDisappear { draftFocused = false }
    }

    private var attachmentMorph: Animation { .spring(duration: Theme.Timing.attachPanel, bounce: 0.3) }

    private func attachmentChoice(_ id: String, title: LocalizedStringResource,
                                  systemImage: String, choose: @escaping () -> Void) -> some View {
        Button {
            draftFocused = false
            withAnimation(attachmentMorph) { attachmentsOpen = false }
            choose()
        } label: {
            ComposerAttachmentLabel(title: title, systemImage: systemImage)
                .frame(height: control, alignment: .leading)
                .navigationGlass(in: .capsule)
                .navigationGlassID(id, in: attachmentGlass)
                .contentShape(.capsule)
        }
        .buttonStyle(.plain)
        .transition(.navigationGlassGrowth(from: .bottomLeading))
    }
}

#endif
