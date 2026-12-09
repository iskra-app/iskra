#if DEBUG || ISKRA_X_STANDALONE
#if !ISKRA_X_STANDALONE
import IskraCore
#endif
import IskraDesign
import SwiftUI
import UniformTypeIdentifiers

struct IskraXGroupInvitationsView: View {
    typealias Wire = IskraXGroupWire

    let account: IskraXAccountClient
    var describing: Wire.Room?
    @State private var drafts: IskraXGroupDrafts
    @Environment(\.dynamicTypeSize) private var typeSize

    @State private var witness = ""
    @State private var prepared: Wire.PreparedInvite?
    @State private var offers: [Wire.InviteHint] = []
    @State private var selected: Wire.InviteHint?
    @State private var name = ""
    @State private var joined: Wire.Room?
    @State private var loaded = false
    @State private var busy = false
    @State private var failed = false
    @State private var importing = false
    @State private var exporting = false
    @State private var document: IskraXAccountsDocument?
    @State private var groupCard: Wire.ContactCard?
    @State private var trusted: [Wire.Contact] = []
    @State private var selectedDevices: Set<String> = []
    @State private var allowStrangers: Bool?
    @State private var revoking: Wire.PreparedInvite?

    init(account: IskraXAccountClient, describing: Wire.Room? = nil, drafts: IskraXGroupDrafts? = nil) {
        self.account = account
        self.describing = describing
        _drafts = State(initialValue: drafts ?? IskraXGroupDrafts(account: account))
    }

    var body: some View {
        Form {
            if describing == nil, let allowStrangers { policySection(allowStrangers) }
            if let groupCard {
                offerSection(groupCard.descriptor, fingerprint: groupCard.fingerprint)
            } else if let prepared {
                offerSection(prepared.descriptor, fingerprint: prepared.fingerprint)
                incomingSection
            } else {
                prepareSection
            }
        }
        .formStyle(.groupedRows)
        .disabled(busy || !loaded)
        .overlay { if busy && !loaded { ProgressView() } }
        .navigationTitle(IskraXGroupStrings.text(describing == nil ? (typeSize.isAccessibilitySize ? "Invitations" : "Group invitations")
                                                                  : "Your group contact descriptor"))
        #if os(iOS)
        .navigationBarTitleDisplayMode(describing == nil && typeSize.isAccessibilitySize ? .inline : .automatic)
        #endif
        .navigationDestination(item: $joined) { room in
            IskraXGroupConversation(account: account, room: room, drafts: drafts) { joined = nil }
                .id(room.id)
        }
        .task { if !loaded { await restore() } }
        .refreshable { await restore() }
        .fileImporter(isPresented: $importing, allowedContentTypes: [.json, .data]) { result in
            if case let .success(url) = result { importWitness(url) }
        }
        .fileExporter(isPresented: $exporting, document: document, contentType: .json,
                      defaultFilename: "iskra-group-contact") { result in
            if case let .failure(error) = result, (error as NSError).code != NSUserCancelledError { failed = true }
            document = nil
        }
        .alert(String(app: Strings.Problem.title), isPresented: $failed) {
            Button(String(app: Strings.Problem.ok), role: .cancel) {}
            if !loaded || allowStrangers != nil { Button(String(app: Strings.Room.tryAgain)) { Task { await restore() } } }
        }
        .confirmationDialog(IskraXGroupStrings.text("Revoke this invitation code?"),
                            isPresented: Binding(get: { revoking != nil }, set: { if !$0 { revoking = nil } }),
                            titleVisibility: .visible, presenting: revoking) { invite in
            Button(IskraXGroupStrings.text("Revoke invitation code"), role: .destructive) {
                revoking = nil
                Task { await revoke(invite.id) }
            }
            Button(String(app: Strings.Folders.cancel), role: .cancel) {}
        } message: { _ in
            Text(IskraXGroupStrings.text("Pending invitations for this code will be discarded on this device."))
        }
    }

    private func policySection(_ allowed: Bool) -> some View {
        Section {
            Toggle(IskraXGroupStrings.text("Allow invitations from unverified devices"), isOn: Binding(get: { allowed }, set: { allowed in
                Task { await setPolicy(allowed) }
            }))
            .accessibilityIdentifier("IskraX.invitations.allowUnverified")
        } footer: {
            Text(IskraXGroupStrings.text("Verify the inviter’s fingerprint before accepting an invitation."))
        }
    }

    private var prepareSection: some View {
        Section {
            Button(IskraXGroupStrings.text("Choose witness configuration")) { importing = true }
            if !witness.isEmpty {
                Label(IskraXGroupStrings.text("Witness configuration selected"), systemImage: "checkmark.circle")
            }
            Button(IskraXGroupStrings.text(describing == nil ? "Prepare group invitation" : "Prepare group contact descriptor")) {
                Task { await prepare() }
            }
                .disabled(witness.isEmpty)
        } footer: {
            Text(IskraXGroupStrings.text("Choose your independently trusted witness configuration to prepare a contact descriptor."))
        }
    }

    private func offerSection(_ descriptor: String, fingerprint: String) -> some View {
        Section {
            Button {
                document = IskraXAccountsDocument(data: Data(descriptor.utf8))
                exporting = true
            } label: {
                Label(IskraXGroupStrings.text("Export contact descriptor"), systemImage: "square.and.arrow.up")
            }
            LabeledContent(IskraXGroupStrings.text("Contact fingerprint")) {
                Text(fingerprint).monospaced().textSelection(.enabled)
            }
            if describing == nil, allowStrangers != nil, let prepared {
                Button(IskraXGroupStrings.text("Revoke invitation code"), role: .destructive) { revoking = prepared }
                    .accessibilityIdentifier("IskraX.invitations.revoke")
            }
        } footer: {
            Text(IskraXGroupStrings.text(describing == nil
                                        ? "Share the descriptor with the inviter and compare the fingerprint through a separate trusted channel."
                                        : "Share this descriptor with the recipient and compare the fingerprint through a separate trusted channel."))
        }
    }

    private var incomingSection: some View {
        Section {
            Button(IskraXGroupStrings.text("Check for group invitations")) { Task { await check() } }
            ForEach(offers) { invitation in
                Button { select(invitation) } label: {
                    VStack(alignment: .leading, spacing: Theme.Spacing.tight) {
                        Text(IskraXGroupStrings.text("Unverified invitation origin")).font(.subheadline)
                        Text(invitation.account).font(.caption.monospaced()).lineLimit(1).truncationMode(.middle)
                        LabeledContent(IskraXGroupStrings.text("Group fingerprint")) {
                            Text(String(invitation.room.prefix(12))).font(.caption.monospaced())
                                .accessibilityLabel(invitation.room)
                        }
                    }
                }
            }
            if let selected {
                TextField(IskraXGroupStrings.text("Chat name"), text: $name)
                if let sender = verifiedSender(for: selected) {
                    additionalDevices(excluding: sender)
                } else {
                    Text(IskraXGroupStrings.text("Verify the inviter's group contact descriptor before accepting."))
                        .font(.caption).foregroundStyle(.secondary)
                }
                Button(IskraXGroupStrings.text("Accept group invitation")) { Task { await accept(selected) } }
                    .disabled(name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || verifiedSender(for: selected) == nil)
            }
        } footer: {
            Text(IskraXGroupStrings.text("The inviter and the Welcome are verified when you accept."))
        }
    }

    @ViewBuilder
    private func additionalDevices(excluding sender: Wire.Contact) -> some View {
        let otherCards = trusted.filter { $0.device != nil && $0.id != sender.id }
        if !otherCards.isEmpty {
            DisclosureGroup(IskraXGroupStrings.text("Other verified group devices")) {
                ForEach(otherCards) { contact in
                    Toggle(isOn: Binding(get: { selectedDevices.contains(contact.id) }, set: { chosen in
                        if chosen { _ = selectedDevices.insert(contact.id) } else { selectedDevices.remove(contact.id) }
                    })) {
                        IskraXGroupContactLabel(contact: contact)
                    }
                    .disabled(selectedDevices.count >= 15 && !selectedDevices.contains(contact.id))
                }
            }
        }
    }

    private func verifiedSender(for hint: Wire.InviteHint) -> Wire.Contact? {
        let candidates = trusted.filter { $0.account == hint.account && $0.device != nil }
        if let device = hint.device { return candidates.first { $0.device == device } }
        return candidates.count == 1 ? candidates.first : nil
    }

    private func select(_ invitation: Wire.InviteHint?) {
        if selected?.id != invitation?.id {
            name = ""
            selectedDevices = []
        }
        selected = invitation
    }

    private func replaceOffers(_ items: [Wire.InviteHint]) {
        offers = allowStrangers == false ? items.filter { $0.device != nil && verifiedSender(for: $0) != nil } : items
        if let selected, !offers.contains(selected) { select(nil) }
    }

    private func restoreDelivery(_ settings: Wire.Snapshot) throws {
        if let invite = settings.invite {
            guard !invite.descriptor.isEmpty, IskraXGroupDeliveryInput.fingerprint(invite.fingerprint) != nil else {
                throw Wire.Failure.invalid
            }
        }
        if prepared?.id != settings.invite?.id { replaceOffers([]) }
        prepared = settings.invite
        trusted = settings.contacts ?? []
        selectedDevices.formIntersection(Set(trusted.map(\.id)))
        replaceOffers(offers)
    }

    private func importWitness(_ url: URL) {
        do {
            let bytes = try IskraXAccountsWire.read(url, maxSize: 64 * 1024)
            guard let text = String(data: bytes, encoding: .utf8), !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                throw Wire.Failure.invalid
            }
            witness = text
        } catch { failed = true }
    }

    private func restore() async {
        if describing != nil { loaded = true; return }
        await run {
            loaded = false
            let snapshot = try await Wire.send(.init(command: "delivery_settings"), via: account)
            try restoreDelivery(snapshot)
            let supported = try await Wire.send(.init(command: "list"), via: account)
            if supported.capabilities?.contains("group_invitation_policy") == true {
                let policy = try await Wire.send(.init(command: "invitation_policy"), via: account)
                guard let allowed = policy.allowStrangers else { throw Wire.Failure.invalid }
                allowStrangers = allowed
                replaceOffers(offers)
            } else {
                allowStrangers = nil
            }
            loaded = true
        }
    }

    private func setPolicy(_ allowed: Bool) async {
        guard loaded, let current = allowStrangers, current != allowed else { return }
        await run {
            do {
                let policy = try await Wire.send(.init(command: "set_invitation_policy", allowed: allowed), via: account)
                guard policy.allowStrangers == allowed else { throw Wire.Failure.invalid }
                allowStrangers = allowed
                replaceOffers(offers)
            } catch {
                allowStrangers = nil
                replaceOffers([])
                loaded = false
                throw error
            }
        }
    }

    private func revoke(_ id: String) async {
        guard loaded, allowStrangers != nil, prepared?.id == id else { return }
        await run {
            do {
                let result = try await Wire.send(.init(command: "revoke_invite", id: id), via: account)
                guard let revoked = result.revoked else { throw Wire.Failure.invalid }
                if revoked {
                    prepared = nil
                    replaceOffers([])
                }
                let settings = try await Wire.send(.init(command: "delivery_settings"), via: account)
                guard settings.invite?.id != id else { throw Wire.Failure.invalid }
                try restoreDelivery(settings)
            } catch {
                prepared = nil
                replaceOffers([])
                loaded = false
                throw error
            }
        }
    }

    private func prepare() async {
        guard prepared == nil, !witness.isEmpty else { return }
        let configuration = witness
        await run {
            if let describing {
                let snapshot = try await Wire.send(.init(command: "describe_group", room: describing.id, witness: configuration), via: account)
                guard let card = snapshot.contactCard, !card.descriptor.isEmpty,
                      IskraXGroupDeliveryInput.fingerprint(card.fingerprint) != nil else { throw Wire.Failure.invalid }
                groupCard = card
            } else {
                let snapshot = try await Wire.send(.init(command: "prepare_invite", witness: configuration), via: account)
                guard let invitation = snapshot.invite, !invitation.descriptor.isEmpty,
                      IskraXGroupDeliveryInput.fingerprint(invitation.fingerprint) != nil else { throw Wire.Failure.invalid }
                prepared = invitation
            }
            witness = ""
        }
    }

    private func check() async {
        guard let prepared else { return }
        await run {
            let settings = try await Wire.send(.init(command: "delivery_settings"), via: account)
            try restoreDelivery(settings)
            guard settings.invite?.id == prepared.id else { return }
            let snapshot = try await Wire.send(.init(command: "receive_invites", id: prepared.id), via: account)
            guard let items = snapshot.invites else { throw Wire.Failure.invalid }
            replaceOffers(items)
        }
    }

    private func accept(_ invitation: Wire.InviteHint) async {
        let title = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let prepared, selected == invitation, offers.contains(invitation), !title.isEmpty,
              let sender = verifiedSender(for: invitation) else { return }
        let roster = selectedDevices.isEmpty ? nil : trusted.filter {
            $0.id == sender.id || selectedDevices.contains($0.id)
        }.compactMap { contact in contact.device.map { Wire.InviteContact(account: contact.account, device: $0) } }
        await run {
            let snapshot = try await Wire.send(.init(command: "accept_invite", name: title, id: prepared.id,
                                                     eventId: invitation.id, contacts: roster), via: account)
            guard let room = snapshot.room, room.id == invitation.room, room.status == .active,
                  snapshot.rooms?.contains(room) == true,
                  room.direct.map({ $0.hasPeer && !$0.blocked && $0.peer == sender.account }) != false else {
                throw Wire.Failure.invalid
            }
            self.prepared = nil
            self.selected = nil
            offers = []
            name = ""
            selectedDevices = []
            joined = room
        }
    }

    private func run(_ operation: () async throws -> Void) async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do { try await operation() }
        catch is CancellationError {}
        catch { failed = true }
    }
}

struct IskraXGroupInviteContactView: View {
    typealias Wire = IskraXGroupWire

    let account: IskraXAccountClient
    let room: Wire.Room?
    var startsDirect = false
    var onOpenDirect: ((Wire.Room) -> Void)?
    let onInvite: (Wire.Room, Wire.SyncReport) -> Void

    @State private var contacts: [Wire.Contact] = []
    @State private var selected: Wire.Contact?
    @State private var invited: Set<String> = []
    @State private var report: Wire.SyncReport?
    @State private var waitingContact: Wire.Contact?
    @State private var directRoom: Wire.Room?
    @State private var loaded = false
    @State private var busy = false
    @State private var failed = false

    private var target: Wire.Room? { directRoom ?? room }
    private var isDirect: Bool { startsDirect || target?.direct != nil }
    private var availableContacts: [Wire.Contact] {
        guard isDirect else { return contacts }
        return contacts.filter { contact in
            contact.device != nil && (target?.direct.map { $0.peer == contact.account } ?? true)
        }
    }

    var body: some View {
        List {
            ForEach(availableContacts) { contact in
                Button { selected = contact } label: {
                    IskraXGroupContactLabel(contact: contact)
                }
                .disabled(busy || invited.contains(contact.id))
            }
            if let report {
                switch report.status {
                case .synchronized:
                    Label(IskraXGroupStrings.text(isDirect ? "Chat invitation sent" : "Invitation synchronized"), systemImage: "checkmark")
                case .waitingForRelay:
                    Label(IskraXGroupStrings.text("Invitation queued"), systemImage: "clock")
                    if let waitingContact {
                        Button(String(app: Strings.Room.tryAgain)) { Task { await send(to: waitingContact) } }
                            .disabled(busy)
                    }
                case .waitingForContact, .routeRequired:
                    Text(report.heading).foregroundStyle(.secondary)
                }
            }
            if let target, target.direct?.hasPeer == true, target.direct?.blocked == false, let onOpenDirect {
                Button(IskraXGroupStrings.text("Open direct chat")) { onOpenDirect(target) }
                    .disabled(busy)
            }
        }
        .listStyle(.plain)
        .navigationTitle(IskraXGroupStrings.text(isDirect ? "Invite a verified device" : "Invite a verified contact"))
        .overlay {
            if busy && !loaded {
                ProgressView()
            } else if loaded && availableContacts.isEmpty {
                ContentUnavailableView(IskraXGroupStrings.text("Trusted contacts"), systemImage: "person.badge.key",
                                       description: Text(IskraXGroupStrings.text("Verify a contact in group delivery settings first.")))
            }
        }
        .task { await load() }
        .confirmationDialog(IskraXGroupStrings.text(isDirect ? "Invite this device to a direct chat?" : "Invite this contact to the group?"),
                            isPresented: Binding(get: { selected != nil }, set: { if !$0 { selected = nil } }),
                            titleVisibility: .visible, presenting: selected) { contact in
            Button(IskraXGroupStrings.text(isDirect ? "Send chat invitation" : "Send group invitation")) {
                selected = nil
                Task { await send(to: contact) }
            }
            Button(String(app: Strings.Folders.cancel), role: .cancel) {}
        } message: { contact in
            Text(contact.name ?? contact.account)
        }
        .alert(String(app: Strings.Problem.title), isPresented: $failed) {
            Button(String(app: Strings.Problem.ok), role: .cancel) {}
            if !loaded { Button(String(app: Strings.Room.tryAgain)) { Task { await load() } } }
        }
    }

    private func load() async {
        await run {
            let snapshot = try await Wire.send(.init(command: "delivery_settings"), via: account)
            guard let contacts = snapshot.contacts else { throw Wire.Failure.invalid }
            self.contacts = contacts
            loaded = true
        }
    }

    private func send(to contact: Wire.Contact) async {
        guard availableContacts.contains(contact), !invited.contains(contact.id), target?.direct?.blocked != true else { return }
        await run {
            let room: Wire.Room
            if let target {
                room = target
            } else {
                guard startsDirect else { throw Wire.Failure.invalid }
                let name = contact.name?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
                let title = !name.isEmpty && name.utf8.count <= 128 ? name : String(contact.account.prefix(12))
                let created = try await Wire.send(.init(command: "create_direct", name: title, account: contact.account), via: account)
                guard let chat = created.room, chat.status == .active, chat.direct?.peer == contact.account,
                      chat.direct?.blocked == false, created.rooms?.contains(chat) == true else { throw Wire.Failure.invalid }
                room = chat
                directRoom = chat
            }
            let snapshot = try await Wire.send(.init(command: "invite_contact", room: room.id, account: contact.account,
                                                     device: contact.device), via: account)
            guard let updated = snapshot.room, updated.id == room.id, updated.status == .active,
                  snapshot.rooms?.contains(updated) != false, let report = snapshot.sync,
                  updated.direct?.peer == room.direct?.peer else { throw Wire.Failure.invalid }
            if isDirect { directRoom = updated }
            if report.status == .synchronized { invited.insert(contact.id) }
            waitingContact = report.status == .waitingForRelay ? contact : nil
            self.report = report
            onInvite(updated, report)
        }
    }

    private func run(_ operation: () async throws -> Void) async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do { try await operation() }
        catch is CancellationError {}
        catch { failed = true }
    }
}

struct IskraXGroupContactLabel: View {
    let contact: IskraXGroupWire.Contact

    var body: some View {
        VStack(alignment: .leading, spacing: Theme.Spacing.tight) {
            Text(contact.name ?? String(contact.account.prefix(12))).font(.body)
            if let device = contact.device {
                LabeledContent(IskraXGroupStrings.text("Device fingerprint")) {
                    Text(String(device.prefix(12))).accessibilityLabel(device)
                }
                .font(.caption.monospaced()).foregroundStyle(.secondary)
            }
            Text(contact.fingerprint).font(.caption.monospaced()).foregroundStyle(.secondary)
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel([contact.name, contact.account, contact.device, contact.fingerprint]
            .compactMap { $0 }.joined(separator: ", "))
    }
}

#if DEBUG && ISKRA_X_STANDALONE && targetEnvironment(simulator)
struct IskraXInvitationVisualProbe: View {
    private static let flag = "--iskra-x-invitation-visual"

    private struct Fixture {
        let account: IskraXAccountClient
        let id: UUID
    }

    @State private var fixture: Fixture?
    @State private var failed = false

    static var wasRequested: Bool { CommandLine.arguments.contains(flag) }

    var body: some View {
        NavigationStack {
            if let fixture {
                IskraXGroupInvitationsView(account: fixture.account)
                    .safeAreaInset(edge: .bottom) {
                        Text("Synthetic invitation test")
                            .font(.footnote.weight(.medium))
                            .dynamicTypeSize(...DynamicTypeSize.xxLarge)
                            .padding(Theme.Spacing.normal)
                            .frame(maxWidth: .infinity)
                            .background(.regularMaterial)
                            .accessibilityIdentifier("IskraX.invitations.synthetic")
                    }
            } else if failed {
                Text("Synthetic invitation setup failed")
            } else {
                ProgressView("Preparing synthetic invitation")
            }
        }
        .interfaceWash()
        .task { if fixture == nil { await start() } }
        .onDisappear {
            if let fixture { Task { await stop(fixture) } }
        }
    }

    private func start() async {
        let arguments = CommandLine.arguments
        guard let index = arguments.firstIndex(of: Self.flag), let encoded = arguments.dropFirst(index + 1).first,
              encoded.utf8.count <= 96 * 1024, let data = Data(base64Encoded: encoded),
              let witness = String(data: data, encoding: .utf8), let account = try? IskraXAccountClient() else {
            failed = true
            return
        }
        let fixture = Fixture(account: account, id: UUID())
        let folder = FileManager.default.temporaryDirectory.appending(component: "Iskra-X-Invite-Visual-\(fixture.id)", directoryHint: .isDirectory)
        defer { try? FileManager.default.removeItem(at: folder) }
        do {
            try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false,
                                                     attributes: [.posixPermissions: 0o700])
            try await account.open(probeID: fixture.id)
            _ = try await IskraXClassicProbe.activate(account, kit: folder.appending(component: "recovery.iskra"),
                                                     name: "Synthetic invitation test")
            try await account.openGroupWorkspace()
            let offer = try await IskraXGroupWire.send(.init(command: "prepare_invite", witness: witness), via: account)
            guard offer.invite != nil else { throw IskraXGroupWire.Failure.invalid }
            let allowed = arguments.contains("--iskra-x-invitation-visual-allow")
            let policy = try await IskraXGroupWire.send(.init(command: "set_invitation_policy", allowed: allowed), via: account)
            guard policy.allowStrangers == allowed else { throw IskraXGroupWire.Failure.invalid }
            try Task.checkCancellation()
            self.fixture = fixture
            FileHandle.standardOutput.write(Data("Iskra X invitation visual: synthetic code prepared\n".utf8))
        } catch {
            await stop(fixture)
            failed = true
            FileHandle.standardOutput.write(Data("Iskra X invitation visual: synthetic setup failed\n".utf8))
        }
    }

    private func stop(_ fixture: Fixture) async {
        await fixture.account.close()
        try? await fixture.account.removeProbeData(fixture.id)
    }
}
#endif
#endif
