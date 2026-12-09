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

    var body: some View {
        HStack(spacing: Theme.Spacing.normal) {
            IskraXAvatar(name: room.name, size: compact ? Theme.Size.roomAvatarCompact : Theme.Size.roomAvatar)
            HStack(spacing: Theme.Spacing.tight) {
                Text(room.name).font(.body.weight(.semibold)).lineLimit(1)
                if room.privacy == .protected {
                    Image(systemName: "lock.fill").font(.caption2).foregroundStyle(.secondary)
                        .accessibilityLabel(Text(Strings.RoomList.privateChat))
                }
            }
            Spacer(minLength: 0)
        }
        .padding(.vertical, Theme.Spacing.tight)
        .contentShape(.rect)
        .accessibilityElement(children: .combine)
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
    case text(String), deleted, unreadable

    var displayed: String {
        switch self {
        case let .text(text): text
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

struct MessageReaction {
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
    var favorite: (title: LocalizedStringResource, isSaved: Bool, toggle: () -> Void)?
    var readHere: (title: LocalizedStringResource, mark: () -> Void)?
    var readReceipt: (title: LocalizedStringResource, send: () -> Void)?
    var file: (name: String, size: String, sticker: Bool, open: () -> Void)?
    var stickerPreview: Data?
    var saveSticker: (() -> Void)?
    var onRetry: (() -> Void)?

    @AppStorage(MessageLayout.storageKey) private var layout: MessageLayout = .default
    @AppStorage(QuickReaction.storageKey) private var quickReaction = QuickReaction.defaultKey

    var body: some View {
        Group {
            if layout == .compact { compactRow }
            else { bubbleRow }
        }
        .contextMenu { messageActions }
        .accessibilityActions { messageActions }
        .onTapGesture(count: 2) {
            onReaction?(quickReaction)
        }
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
        if let quote = message.replyTo, let onOpenReply {
            Button { onOpenReply(quote.eventID) } label: { quotation(sender: quote.senderName, text: quote.text) }
                .buttonStyle(.plain)
        }
        if let stickerPreview, let image = Image(mediaData: stickerPreview) {
            image.resizable().scaledToFit().frame(maxWidth: 140, maxHeight: 140)
                .accessibilityLabel(Text("iskraX.sticker.title"))
        } else if let file {
            Button(action: file.open) {
                Label {
                    VStack(alignment: .leading, spacing: Theme.Spacing.tight) {
                        if file.sticker { Text("iskraX.sticker.title") }
                        else { Text(file.name) }
                        Text(file.size).font(.caption).foregroundStyle(.secondary)
                    }
                } icon: { Image(systemName: file.sticker ? "face.smiling" : "doc") }
            }
            .buttonStyle(.plain)
        } else {
            Text(message.kind.displayed).textSelection(.enabled)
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
                messageContent
                .messageBubble(message.isOwn ? .own : .incoming)
                if !message.reactions.isEmpty {
                    ViewThatFits(in: .horizontal) {
                        HStack(spacing: Theme.Spacing.tight) { reactionLabels }
                        VStack(alignment: .leading, spacing: Theme.Spacing.tight) { reactionLabels }
                    }
                }
            }
            if !message.isOwn {
                messageMarks
                Spacer(minLength: Theme.Spacing.roomy)
            }
        }
        .padding(.top, Theme.Spacing.betweenSenders)
    }

    @ViewBuilder private var messageActions: some View {
        if let saveSticker {
            Button(action: saveSticker) {
                Label("iskraX.sticker.save", systemImage: "face.smiling")
            }
        }
        if let onRetry {
            Button(action: onRetry) {
                Label { Text(Strings.Room.tryAgain) } icon: { Image(systemName: "arrow.clockwise") }
            }
        }
        if let onReply {
            Button(action: onReply) {
                Label { Text(Strings.MessageMenu.reply) } icon: { Image(systemName: "arrowshape.turn.up.left") }
            }
        }
        if let onReaction {
            Button { onReaction(nil) } label: {
                Label { Text(Strings.MessageMenu.addReaction) } icon: { Image(systemName: "face.smiling") }
            }
        }
        if let onEdit {
            Button(action: onEdit) {
                Label { Text(Strings.MessageMenu.edit) } icon: { Image(systemName: "pencil") }
            }
        }
        if case let .text(text) = message.kind, file == nil {
            Button { copy(text) } label: {
                Label { Text(Strings.MessageMenu.copy) } icon: { Image(systemName: "doc.on.doc") }
            }
        }
        if let favorite {
            Button(action: favorite.toggle) {
                Label { Text(favorite.title) } icon: { Image(systemName: favorite.isSaved ? "star.slash" : "star") }
            }
        }
        if let readHere {
            Button(action: readHere.mark) {
                Label { Text(readHere.title) } icon: { Image(systemName: "bookmark") }
            }
        }
        if let readReceipt {
            Button(action: readReceipt.send) {
                Label { Text(readReceipt.title) } icon: { Image(systemName: "eye") }
            }
        }
        if let onDelete {
            Button(role: .destructive, action: onDelete) {
                Label { Text(Strings.MessageMenu.delete) } icon: { Image(systemName: "trash") }
            }
        }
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
        ForEach(message.reactions, id: \.key) { reaction in
            if let onReaction {
                Button { onReaction(reaction.key) } label: { reactionLabel(reaction) }
                    .buttonStyle(.plain)
                    .accessibilityHint(Text(reaction.isMine ? Strings.MessageMenu.removeReaction : Strings.MessageMenu.addReaction))
            } else {
                reactionLabel(reaction)
            }
        }
    }

    private func reactionLabel(_ reaction: MessageReaction) -> some View {
        Text("\(reaction.key) \(reaction.count)")
            .font(.caption)
            .padding(.horizontal, Theme.Spacing.close)
            .padding(.vertical, Theme.Spacing.tight)
            .background(reaction.isMine ? Color.accentColor.opacity(0.18) : Color.secondary.opacity(0.12), in: Capsule())
    }

    private func copy(_ text: String) {
        #if os(macOS)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
        #else
        UIPasteboard.general.string = text
        #endif
    }
}

struct IskraXTextComposer: View {
    @Binding var draft: String
    var context: ComposerContext?
    var onCancelContext: () -> Void = {}
    var canSubmit = true
    var onFocusChange: ((Bool) -> Void)?
    let onSend: () -> Void
    var onChooseAttachment: (() -> Void)?
    var onChooseSticker: (() -> Void)?
    @FocusState private var draftFocused: Bool
    @State private var selection: TextSelection?
    @ScaledSize(Theme.Size.composerControl) private var control

    var body: some View {
        VStack(spacing: Theme.Spacing.close) {
            if let context {
                HStack {
                    quotation(sender: context.isEditing ? String(app: Strings.Room.editingMessage) : context.message.senderName,
                              text: context.message.kind.displayed)
                    Spacer(minLength: 0)
                    Button(action: onCancelContext) { Image(systemName: "xmark.circle.fill") }
                        .buttonStyle(.plain)
                        .accessibilityLabel(Text(Strings.Folders.cancel))
                }
                .padding(.horizontal, Theme.Spacing.roomy)
            }
            NavigationGlassGroup(spacing: Theme.Spacing.close) {
                HStack(alignment: .bottom, spacing: Theme.Spacing.close) {
                    if let onChooseAttachment, context?.isEditing != true {
                        Button(action: onChooseAttachment) {
                            ComposerControlIcon(symbol: "plus", size: control)
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(Text(IskraXGroupAttachmentStrings.label("Attach file")))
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
        }
        .padding(.horizontal, Theme.Spacing.normal)
        .padding(.bottom, Theme.Spacing.close)
        .onChange(of: draftFocused) { _, focused in onFocusChange?(focused) }
    }
}

private func quotation(sender: String?, text: String) -> some View {
    VStack(alignment: .leading, spacing: Theme.Spacing.tight) {
        if let sender { Text(sender).font(.caption.weight(.semibold)) }
        Text(text).font(.caption).lineLimit(2)
    }
    .foregroundStyle(.secondary)
}
#endif
