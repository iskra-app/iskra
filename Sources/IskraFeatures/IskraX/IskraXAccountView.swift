#if DEBUG || ISKRA_X_STANDALONE
#if !ISKRA_X_STANDALONE
import IskraCore
#endif
import IskraDesign
import SwiftUI
import UniformTypeIdentifiers
#if os(iOS)
import UIKit
#endif

/// This account runtime uses the existing sign-in and recovery form styles.
struct IskraXAccountView: View {
    private enum Page: Hashable {
        case register, importIdentity, saveIdentity, existingAccount, recover, verify, devices, pairing, pairingApproval, witness, trust, emergency, classic, groups, connection
        #if ISKRA_X_STANDALONE
        case profile, appearance, language, reactions, chats, folders, notifications, security, media, storage, about
        #endif
    }

    private enum Input {
        case recoveryKit, pin, proof, archive, vault, vaultDestination, offer, approval, pairingImage, fingerprintImage, registry
    }

    private enum Purpose {
        case publish, restore
    }

    private enum RegistrationField { case name, nostrKey }

    private struct Account: Decodable, Identifiable {
        let id: String
        let name: String
        let npub: String
        let active: Bool
        let canManage: Bool
        let conflicted: Bool
        let quarantined: Bool
        let needsKeyRefresh: Bool
        let devices: [Device]
    }

    private struct Device: Decodable, Identifiable {
        let id: String
        let label: String
        let role: String
        let local: Bool
    }

    private struct SavedApproval: Decodable, Identifiable {
        let session: String
        let label: String
        var id: String { session }
    }

    private struct SaveItem {
        let document: IskraXAccountsDocument
        let name: String
        let type: UTType
        let verifiesRecoveryKit: Bool
    }

    @State private var client: IskraXAccountClient?
    @State private var path: [Page] = []
    @State private var busy = true
    @State private var problem: LocalizedStringKey?
    @State private var accounts: [Account] = []
    @State private var selectedID: String?
    @State private var classicAvailable = false
    @State private var groupsAvailable = false
    @State private var pendingConfirmed = false
    @State private var pending = false
    @State private var approvals: [SavedApproval] = []
    @State private var name = ""
    @State private var deviceName = ""
    @State private var savedIdentityKey = false
    @State private var nsec = ""
    @State private var password = ""
    @FocusState private var registrationFocus: RegistrationField?
    @State private var recoveryKey = ""
    @State private var displayedKey = ""
    @State private var generatedKit: Data?
    @State private var inputKit: Data?
    @State private var pin: [String: Any]?
    @State private var checkpointUpdate: [String: Any]?
    @State private var checkpointRequest: [String: Any]?
    @State private var purpose: Purpose?
    @State private var openedArchive = false
    @State private var archiveText = ""
    @State private var vaultRevision = ""
    @State private var vaultHash = ""
    @State private var vaultPreview: IskraXAccountsWire.VaultPreview?
    @State private var vaultFile: URL?
    #if ISKRA_X_STANDALONE
    @State private var canOpenWebDAV = false
    @State private var showingWebDAV = false
    @State private var vaultPreviewGeneration = UUID()
    @Environment(\.scenePhase) private var scenePhase
    #endif
    @State private var vaultExportFormat: IskraXAccountClient.VaultExportFormat = .html
    @State private var confirmingVaultExport = false
    @State private var exportedVaultFile: String?
    @State private var fingerprint = ""
    @State private var ledger: [String: Any]?
    @State private var pairOffer: [String: Any]?
    @State private var pairApproval: [String: Any]?
    @State private var pairSession = ""
    @State private var displayedQR = ""
    @State private var outgoingPairingFile: SaveItem?
    @State private var enteredQR = ""
    @State private var revokeDevice: Device?
    @State private var askingRevocation = false
    @State private var input = Input.recoveryKit
    @State private var importing = false
    @State private var exporting = false
    @State private var saveItem: SaveItem?
    @State private var emergencyLocked = false
    @State private var showingSettings = false
    @State private var groupSettings: IskraXGroupWorkspaceView.SettingsContext?
    @State private var showingProfileCode = false
    #if ISKRA_X_STANDALONE
    @State private var profilePhoto: Data?
    #endif
    @State private var confirmingEmergency = false
    @State private var hasEmergencyPIN = false
    @State private var settingEmergencyPIN = false
    @Environment(\.appLock) private var appLock
    #if os(iOS)
    @State private var scanning = false
    @State private var scanPurpose = Input.fingerprintImage
    #endif

    private var selected: Account? { accounts.first { $0.id == selectedID } }
    private var ready: Bool { client != nil && !busy }

    var body: some View {
        ZStack {
            #if ISKRA_X_STANDALONE
            if let client, let selected, groupsAvailable, selected.active, !emergencyLocked,
               !selected.conflicted, !selected.quarantined, !selected.needsKeyRefresh,
               path.isEmpty || showingSettings {
                let workspace = IskraXGroupWorkspaceView(account: client, profileName: selected.name, profilePhoto: profilePhoto) { context in
                    groupSettings = context
                    showingSettings = true
                }
                .id(selected.id)
                #if os(iOS)
                if UIDevice.current.userInterfaceIdiom == .phone {
                    workspace.fullScreenCover(isPresented: $showingSettings, onDismiss: resetSettingsNavigation) {
                        accountNavigation(settings: true).interfaceWash()
                    }
                } else {
                    workspace.pageSheet(isPresented: $showingSettings, onDismiss: resetSettingsNavigation) {
                        accountNavigation(settings: true)
                    }
                }
                #else
                workspace.pageSheet(isPresented: $showingSettings, onDismiss: resetSettingsNavigation) {
                    accountNavigation(settings: true)
                }
                #endif
            } else {
                accountNavigation(settings: false)
            }
            #else
            accountNavigation(settings: false)
            #endif
        }
        .task { await open() }
        #if ISKRA_X_STANDALONE
        .onChange(of: selectedID, initial: true) { _, id in
            profilePhoto = id.flatMap { try? Data(contentsOf: Self.profilePhotoURL($0)) }
        }
        #endif
        #if !ISKRA_X_STANDALONE
        .onDisappear { IskraXEmergencyPresentation.shared.pinAction = nil }
        #endif
        .onChange(of: path) { _, pages in
            if !pages.contains(.saveIdentity) && !pages.contains(.importIdentity) {
                nsec = ""
                savedIdentityKey = false
            }
            if pages.isEmpty || pages == [.existingAccount] { clearAccountNavigation() }
        }
    }

    private func accountNavigation(settings: Bool) -> some View {
        NavigationStack(path: $path) {
            Group {
                if emergencyLocked {
                    form("Iskra X") { emergencyReset }
                } else if settings || !accounts.isEmpty {
                    accountSettings(sheet: settings)
                } else {
                    welcome
                }
            }
            .navigationDestination(for: Page.self) { destination($0) }
        }
        #if ISKRA_X_STANDALONE
        .messageMenuLayer()
        #endif
        .pageSheet(isPresented: $showingProfileCode) {
            if let selected {
                ProfileQRCodeSheet(name: selected.name, subtitle: selected.id, payload: selected.id) {
                    #if ISKRA_X_STANDALONE
                    IskraXAvatar(name: selected.name, size: Theme.Size.qrCardFace, picture: profilePhoto)
                    #else
                    Avatar(name: selected.name, url: nil, size: Theme.Size.qrCardFace, seed: selected.id)
                    #endif
                }
            }
        }
        .fileImporter(isPresented: $importing,
                      allowedContentTypes: input == .vaultDestination ? [.folder] : [.data, .image, .json],
                      onCompletion: receive)
        .fileExporter(isPresented: $exporting, document: saveItem?.document,
                      contentType: saveItem?.type ?? .data, defaultFilename: saveItem?.name) { result in
            switch result {
            case .success(let url) where saveItem?.verifiesRecoveryKit == true && path.last == .verify:
                // Reopen the exported file from its destination. Some providers
                // require picking the saved file explicitly to grant read access.
                inputKit = try? IskraXAccountsWire.read(url)
            case .failure(let error) where !Self.cancelled(error):
                problem = "Couldn't save the file"
            default: break
            }
            saveItem = nil
        }
        #if os(iOS)
        .pageSheet(isPresented: $scanning) {
            IskraXCodeScanner { acceptCode($0, for: scanPurpose) }
        }
        #endif
        .pageSheet(isPresented: $settingEmergencyPIN) {
            IskraXEmergencyPINPrompt(setup: true) { pin in
                guard let client else { throw IskraXAccountsWire.Failure.invalid }
                try await client.configureEmergencyPIN(pin)
                await updateEmergencyPresentation()
                return true
            }
        }
        .alert(String(app: Strings.Problem.title), isPresented: Binding(
            get: { problem != nil }, set: { if !$0 { problem = nil } }
        )) {
            Button(role: .cancel) { problem = nil } label: { Text(Strings.Recovery.close) }
        } message: {
            if let problem { label(problem) }
        }
        .confirmationDialog(revokeDevice == nil
                            ? String(localized: "Revoke all other devices?", table: "IskraXAccounts", bundle: .module)
                            : String(localized: "Revoke this device?", table: "IskraXAccounts", bundle: .module),
                            isPresented: $askingRevocation, titleVisibility: .visible) {
            Button(role: .destructive) {
                if let device = revokeDevice {
                    startExport("revoke", ["id": device.id, "password": password])
                } else {
                    startExport("revoke_others", ["password": password])
                }
            } label: { label(revokeDevice == nil ? "Revoke other devices" : "Revoke device") }
        }
        .confirmationDialog(String(localized: "Erase local Iskra X data?", table: "IskraXEmergency", bundle: .module),
                            isPresented: $confirmingEmergency, titleVisibility: .visible) {
            Button(role: .destructive) { emergencyLock() } label: {
                emergencyLabel("Erase local data")
            }
        } message: {
            emergencyLabel(IskraXEmergencyPresentation.erasureDescription)
        }
    }

    private var welcome: some View {
        SignInLayout(focus: Optional<Bool>.none) {
            SignInDoor(title: Text(verbatim: "Iskra X"), tagline: Text(Strings.SignIn.tagline)) {
                VStack(spacing: Theme.Spacing.normal) {
                    if busy && client == nil {
                        ProgressView().frame(maxWidth: .infinity)
                    } else if pending {
                        action("Resume recovery kit setup") { resumeExport() }
                    } else {
                        Button { path.append(.existingAccount) } label: {
                            Text(Strings.SignIn.signIn).frame(maxWidth: .infinity)
                        }
                        .buttonStyle(.glassAction)
                        Button { path.append(.register) } label: {
                            Text(Strings.SignIn.createAccount).frame(maxWidth: .infinity)
                        }
                        .buttonStyle(.glassSecondary)
                    }
                }
                .disabled(!ready)
            }
        }
    }

    private func accountSettings(sheet: Bool) -> some View {
        Form {
            if let selected {
                Section {
                    ProfileHeaderLayout(name: selected.name, subtitle: selected.npub, isSubtitleSelectable: true,
                                        isSubtitleMonospaced: true) {
                        #if ISKRA_X_STANDALONE
                        IskraXAvatar(name: selected.name, size: Theme.Size.avatarProfile, picture: profilePhoto)
                        #else
                        Avatar(name: selected.name, url: nil, size: Theme.Size.avatarProfile, seed: selected.id)
                        #endif
                    }
                    NavigationGlassGroup(spacing: Theme.Spacing.close) {
                        HStack(spacing: Theme.Spacing.close) {
                            ShareLink(item: selected.id) {
                                ProfileActionTileLabel(title: Strings.Profile.share, systemImage: "square.and.arrow.up")
                            }
                            .buttonStyle(.plain)
                            ProfileActionTile(title: Strings.QR.title, systemImage: "qrcode", isBusy: false) {
                                showingProfileCode = true
                            }
                        }
                    }
                    .padding(.bottom, Theme.Spacing.close)
                }
                .profileHeaderRow()
            }

            Section {
                ForEach(accounts) { account in
                    if account.id != selectedID { accountRow(account) }
                    if account.needsKeyRefresh && !pending {
                        Button {
                            run {
                                let offer = try await command("pair_refresh", ["account": account.id])
                                path.append(.pairing)
                                try showOffer(offer)
                            }
                        } label: { Label { label("Update device keys") } icon: { Image(systemName: "key.viewfinder") } }
                        .disabled(!ready)
                    }
                }
                PushRow { path.append(.existingAccount) } label: {
                    Label(Strings.Accounts.add, systemImage: "person.crop.circle.badge.plus")
                }
                .disabled(!ready)
                if pending {
                    Button { resumeExport() } label: {
                        Label { label("Resume recovery kit setup") } icon: { Image(systemName: "key") }
                    }
                    .disabled(!ready)
                }
            }

            if let selected {
                #if ISKRA_X_STANDALONE
                Section("iskraX.settings.section.app") {
                    settingsRow(Strings.Settings.chats, .chats, icon: "bubble.left.and.bubble.right")
                    settingsRow(Strings.Settings.notifications, .notifications, icon: "bell")
                    settingsRow(Strings.Settings.appearance, .appearance, icon: "paintbrush")
                    PushRow {
                        #if os(macOS)
                        path.append(.language)
                        #else
                        if let url = URL(string: UIApplication.openSettingsURLString) { UIApplication.shared.open(url) }
                        #endif
                    } label: {
                        Label(Strings.Settings.language, systemImage: "globe")
                    }
                }
                Section("iskraX.settings.section.protection") {
                    settingsRow(Strings.Settings.security, .security, icon: "lock.shield")
                    settingsRow(Strings.Settings.storage, .storage, icon: "internaldrive")
                }
                Section("iskraX.settings.section.data") {
                    if let groupSettings, !groupSettings.capabilities.isEmpty {
                        settingsRow(Strings.Settings.connection, .connection,
                                    icon: "point.3.connected.trianglepath.dotted")
                    }
                    settingsRow(Strings.Settings.media, .media, icon: "photo.on.rectangle")
                }
                Section {
                    settingsRow(Strings.Settings.about, .about, icon: "info.circle")
                }
                if accounts.count == 1, selected.active, !pending {
                    Section {
                        Button(role: .destructive) { confirmingEmergency = true } label: {
                            Label(Strings.Account.signOut, systemImage: "rectangle.portrait.and.arrow.right")
                                .foregroundStyle(.red)
                        }
                        .disabled(!ready)
                    }
                }
                #else
                Section {
                    settingsLink("Devices", .devices, icon: "laptopcomputer.and.iphone")
                    if selected.active { settingsLink("Verify a contact", .trust, icon: "checkmark.shield") }
                    if selected.canManage { settingsLink("Recovery checkpoint", .witness, icon: "key.horizontal") }
                    NavigationLink(value: Page.emergency) {
                        Label { emergencyLabel("Emergency lock") } icon: { Image(systemName: "lock.fill") }
                    }
                    .disabled(!ready)
                } header: { Text(Strings.Settings.security) }
                #endif

                if !sheet, selected.active, !selected.quarantined, !selected.conflicted, !selected.needsKeyRefresh {
                    Section {
                        if groupsAvailable {
                            NavigationLink(value: Page.groups) {
                                Label(IskraXGroupStrings.text("Native chats"), systemImage: "bubble.left.and.bubble.right")
                            }
                        }
                        if classicAvailable {
                            NavigationLink(value: Page.classic) {
                                Label(IskraXClassicStrings.text("Compatible Marmot chats"), systemImage: "bubble.left.and.bubble.right")
                            }
                        }
                    }
                    .disabled(!ready)
                }
            }
        }
        .formStyle(.groupedRows)
        .profileScreen()
        .toolbar {
            #if ISKRA_X_STANDALONE
            if selected?.active == true {
                ToolbarItem(placement: .primaryAction) {
                    Button { path.append(.profile) } label: {
                        Image(systemName: "pencil")
                    }
                    .accessibilityLabel(Text(Strings.Account.edit))
                    .disabled(!ready || pending)
                }
            }
            #endif
            if sheet {
                ToolbarItem(placement: .cancellationAction) {
                    Button { showingSettings = false } label: {
                        Image(systemName: "chevron.backward").font(.body.weight(.medium))
                    }
                    .accessibilityLabel(Text(Strings.Recovery.close))
                }
            }
        }
    }

    private func accountRow(_ account: Account) -> some View {
        Button {
            run {
                _ = try await command("select", ["id": account.id])
                try await refresh()
                showingSettings = false
            }
        } label: {
            VStack(alignment: .leading, spacing: Theme.Spacing.tight) {
                Text(account.name).font(.headline)
                if !account.active { accountStatus(account).font(.caption).foregroundStyle(.secondary) }
            }
        }
        .disabled(!ready || !account.active)
    }

    private func settingsLink(_ title: LocalizedStringKey, _ page: Page, icon: String) -> some View {
        NavigationLink(value: page) { Label { label(title) } icon: { Image(systemName: icon) } }
            .disabled(!ready)
    }

    private func resetSettingsNavigation() {
        path = []
        groupSettings = nil
        showingProfileCode = false
        clearAccountNavigation()
    }

    #if ISKRA_X_STANDALONE
    private static func profilePhotoURL(_ id: String) throws -> URL {
        guard id.utf8.count == 64, id.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }) else {
            throw IskraXAccountsWire.Failure.invalid
        }
        return AppEnvironment.iskraXAppearanceDirectory.appending(component: "profile-\(id).jpg")
    }

    private func editProfile(_ account: Account, name: String, photo: Data?, publish: Bool, picture: String?) async throws {
        guard let client, selectedID == account.id, ready, !pending else { throw IskraXAccountsWire.Failure.invalid }
        if publish {
            let result = try await IskraXGroupWire.send(.init(command: "publish_profile", name: name,
                                                            picture: picture, id: account.id), via: client)
            guard result.published == true else { throw IskraXAccountsWire.Failure.invalid }
        }
        _ = try await command("rename_profile", ["id": account.id, "name": name])
        guard selectedID == account.id, !emergencyLocked else { throw IskraXAccountsWire.Failure.invalid }
        if photo != profilePhoto {
            let url = try Self.profilePhotoURL(account.id)
            if let photo {
                try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
                #if os(iOS)
                try photo.write(to: url, options: [.atomic, .completeFileProtection])
                #else
                try photo.write(to: url, options: .atomic)
                #endif
            } else if FileManager.default.fileExists(atPath: url.path) {
                try FileManager.default.removeItem(at: url)
            }
            profilePhoto = photo
        }
        try await refresh()
    }

    private func settingsRow(_ title: LocalizedStringResource, _ page: Page, icon: String) -> some View {
        PushRow { path.append(page) } label: { Label(title, systemImage: icon) }
    }

    private var security: some View {
        Form {
            if let selected {
                Section {
                    settingsLink("Devices", .devices, icon: "laptopcomputer.and.iphone")
                    if selected.active { settingsLink("Verify a contact", .trust, icon: "checkmark.shield") }
                } header: {
                    Text("iskraX.settings.section.devices")
                }
            }
            if let appLock {
                @Bindable var lock = appLock
                Section {
                    Toggle(isOn: $lock.isEnabled) {
                        Label(Strings.Settings.lockEnable, systemImage: "lock.fill")
                    }
                    .accentControl()
                    .disabled(!lock.canAuthenticate || !ready)
                    if lock.isEnabled {
                        Picker(selection: $lock.timeout) {
                            ForEach(AppLockTimeout.allCases) { option in
                                Text(Strings.Settings.lockTimeoutLabel(option)).tag(option)
                            }
                        } label: { Text(Strings.Settings.lockTimeout) }
                    }
                } header: {
                    Text("iskraX.settings.section.appLock")
                }
            }
            Section {
                PushRow { path.append(.emergency) } label: {
                    Label { emergencyLabel("Emergency lock") } icon: { Image(systemName: "lock.fill") }
                }
            } footer: {
                Text("iskraX.settings.emergencyHelp")
            }
        }
        .formStyle(.groupedRows)
        .navigationTitle(Text(Strings.Settings.security))
    }
    #endif

    private func clearAccountNavigation() {
        clearInputs()
        if openedArchive {
            openedArchive = false
            Task { _ = try? await command("close_recovery") }
        }
    }

    private var emergencyReset: some View {
        VStack(spacing: Theme.Spacing.generous) {
            IskraXEmergencyHeader(locked: true)
            if busy {
                ProgressView()
            } else {
                emergencyLabel("Could not erase local data. Try again.")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                Button { retryEmergencyLock() } label: { emergencyLabel("Retry emergency lock") }
                    .buttonStyle(.glassSecondary)
                    .disabled(client == nil)
            }
        }
    }

    private var emergency: some View {
        VStack(spacing: Theme.Spacing.generous) {
            IskraXEmergencyHeader(locked: false)
            if let appLock {
                emergencyPINSettings(appLock)
            }
            Button(role: .destructive) { confirmingEmergency = true } label: {
                emergencyLabel("Erase local data")
            }
            .buttonStyle(.glassAction)
            .disabled(!ready)
        }
    }

    private func emergencyPINSettings(_ lock: AppLock) -> some View {
        @Bindable var lock = lock
        return VStack(spacing: Theme.Spacing.roomy) {
            Toggle(isOn: $lock.isEnabled) {
                Label(Strings.Settings.lockEnable, systemImage: "lock.fill")
            }
            .accentControl()
            .disabled(!lock.canAuthenticate || !ready)

            if lock.isEnabled {
                Button { settingEmergencyPIN = true } label: { emergencyLabel("Set emergency PIN") }
                    .buttonStyle(.glassSecondary)
                    .disabled(!ready)
            }
            if hasEmergencyPIN {
                Button(role: .destructive) {
                    run {
                        guard let client else { throw IskraXAccountsWire.Failure.invalid }
                        try await client.configureEmergencyPIN(nil)
                        await updateEmergencyPresentation()
                    }
                } label: { emergencyLabel("Remove emergency PIN") }
                    .buttonStyle(.glassSecondary)
                    .disabled(!ready)
            }
        }
    }

    @ViewBuilder
    private func destination(_ page: Page) -> some View {
        switch page {
        case .saveIdentity:
            form("Recovery key") {
                VStack(spacing: Theme.Spacing.roomy) {
                    RecoveryKeyPresentation(code: nsec, title: label("Save your recovery key"),
                        help: label("Keep this key in a safe place. Anyone who has it can use your Nostr identity."))
                    Toggle(isOn: $savedIdentityKey) { label("I have saved my key") }
                        .accentControl()
                    action("Continue") { finishIdentity() }
                        .disabled(!savedIdentityKey || nsec.isEmpty)
                }
            }
        case .register, .importIdentity:
            SignInLayout(focus: registrationFocus) { registration(importing: page == .importIdentity) }
                .navigationTitle(page == .register ? Text(Strings.SignIn.createAccount) : label("Sign in with a key"))
                .toolbarTitleDisplayMode(.inline)
                .onAppear(perform: suggestDeviceName)
        case .existingAccount: form("I already have an account") { existingAccount }
        case .recover: form("Restore from a recovery kit") { recovery }
        case .verify: form("Verify a recovery kit") { verification }
        case .devices: devices
        case .pairing:
            form("Transfer from another device") { pairing }
                .onAppear(perform: suggestDeviceName)
        case .pairingApproval: form("Approve a new device") { pairingApproval }
        case .witness: form("Recovery checkpoint") { witness }
        case .trust: form("Verify a contact") { trust }
        case .classic:
            if let client, selected?.active == true, !emergencyLocked {
                IskraXClassicChatView(account: client)
            }
        case .groups:
            if let client, selected?.active == true, !emergencyLocked {
                IskraXGroupWorkspaceView(account: client)
            }
        case .connection:
            if let client, let groupSettings {
                IskraXGroupDeliverySettingsView(account: client, capabilities: groupSettings.capabilities,
                                                drafts: groupSettings.drafts, embedded: true)
            }
        case .emergency:
            ScrollView {
                emergency
                    .frame(maxWidth: Theme.Size.signInColumn)
                    .frame(maxWidth: .infinity)
                    .padding(Theme.Spacing.generous)
            }
            .scrollBounceBehavior(.basedOnSize)
            .navigationTitle(emergencyLabel("Emergency lock"))
        #if ISKRA_X_STANDALONE
        case .profile:
            if let selected {
                IskraXProfileEditView(npub: selected.npub, name: selected.name, photo: profilePhoto) { name, photo, publish, picture in
                    try await editProfile(selected, name: name, photo: photo, publish: publish, picture: picture)
                }
            }
        case .appearance: AppearanceView()
        case .language:
            #if os(macOS)
            LanguageView()
            #endif
        case .reactions: ReactionsView()
        case .chats:
            IskraXChatSettingsView {
                Section {
                    settingsRow(Strings.Folders.title, .folders, icon: "folder")
                    settingsRow(Strings.Settings.reactions, .reactions, icon: "face.smiling")
                }
                if classicAvailable, selected?.active == true {
                    Section("iskraX.settings.section.compatibility") {
                        settingsLink("Compatible Marmot chats", .classic, icon: "bubble.left.and.bubble.right")
                    }
                }
            }
        case .folders:
            if let groupSettings {
                IskraXGroupOrganizationView(page: .folders, organization: groupSettings.organization,
                                           rooms: groupSettings.rooms, openFavorite: { _ in }, embedded: true)
            } else {
                ContentUnavailableView(String(app: Strings.Folders.title), systemImage: "folder")
            }
        case .notifications: IskraXNotificationSettingsView()
        case .security: security
        case .media: IskraXMediaSettingsView()
        case .storage:
            Form {
                Section("iskraX.settings.section.recovery") {
                    settingsLink("Restore from a recovery kit", .recover, icon: "externaldrive.badge.timemachine")
                }
                if selected?.canManage == true {
                    Section("iskraX.settings.section.advanced") {
                        settingsLink("Recovery checkpoint", .witness, icon: "key.horizontal")
                    }
                }
                Section {
                    Button(role: .destructive) { confirmingEmergency = true } label: {
                        Label { emergencyLabel("Erase local data") } icon: { Image(systemName: "trash") }
                            .foregroundStyle(.red)
                    }
                    .disabled(!ready)
                }
            }
            .formStyle(.groupedRows)
            .navigationTitle(Text(Strings.Settings.storage))
        case .about: AboutView()
        #endif
        }
    }

    private var existingAccount: some View {
        VStack(spacing: Theme.Spacing.roomy) {
            Text(Strings.SignIn.signIn).font(.title2.weight(.semibold))
            VStack(spacing: Theme.Spacing.close) {
                Button { path.append(.pairing) } label: {
                    label("Transfer from another device").frame(maxWidth: .infinity)
                }
                .buttonStyle(.glassSecondary)
                hint("Choose this if Iskra X is still open on one of your devices.")
            }
            VStack(spacing: Theme.Spacing.close) {
                Button { path.append(.importIdentity) } label: {
                    label("Sign in with a key").frame(maxWidth: .infinity)
                }
                .buttonStyle(.glassSecondary)
                hint("Use your saved key to get back your Nostr address. Restore messages from a separate backup.")
            }
            if !accounts.isEmpty, !pending {
                Button { path.append(.register) } label: {
                    Text(Strings.SignIn.createAccount).frame(maxWidth: .infinity)
                }
                .buttonStyle(.glassSecondary)
            }
        }
        .disabled(!ready)
    }

    private func suggestDeviceName() {
        guard deviceName.isEmpty else { return }
        #if os(iOS)
        deviceName = UIDevice.current.localizedModel
        #else
        deviceName = "Mac"
        #endif
    }

    private func registration(importing: Bool) -> some View {
        let accountName = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let device = deviceName.trimmingCharacters(in: .whitespacesAndNewlines)
        let key = nsec.trimmingCharacters(in: .whitespacesAndNewlines)
        return VStack(alignment: .leading, spacing: Theme.Spacing.roomy) {
            (importing ? label("Sign in with a key") : Text(Strings.SignIn.createAccount))
                .font(.largeTitle.bold())
            field("Account name", $name)
                .focused($registrationFocus, equals: .name)
            if importing {
                secret("Recovery key", $nsec)
                    .focused($registrationFocus, equals: .nostrKey)
                    .autocorrectionDisabled()
                hint("Your Nostr address stays the same. Contacts will need to verify this device again.")
            }
            if accountName.utf8.count > 128 {
                hint("The account or device name is too long")
            }
            action("Continue") {
                if importing { finishIdentity() }
                else {
                    run {
                        let reply = try await command("generate_identity_key")
                        guard path.last == .register else { return }
                        guard let key = reply["nsec"] as? String else { throw IskraXAccountsWire.Failure.invalid }
                        savedIdentityKey = false
                        nsec = key
                        path.append(.saveIdentity)
                    }
                }
            }
            .disabled(accountName.isEmpty || accountName.utf8.count > 128 || device.isEmpty || (importing && key.isEmpty))
            if busy { ProgressView() }
        }
    }

    private func finishIdentity() {
        let fields = ["name": name.trimmingCharacters(in: .whitespacesAndNewlines), "device": deviceName,
                      "nsec": nsec.trimmingCharacters(in: .whitespacesAndNewlines)]
        run {
            _ = try await command("import_identity", fields)
            nsec = ""
            try await refresh()
            path = []
            showingSettings = false
        }
    }

    private var verification: some View {
        VStack(spacing: Theme.Spacing.roomy) {
            if purpose == .publish {
                checkpointExchange
            } else {
                if !displayedKey.isEmpty {
                    RecoveryKeyPresentation(code: displayedKey, title: label("Recovery key"),
                                            help: label("Save this recovery key separately from the kit. You will need the key and password to open it."))
                    action("Save recovery kit") {
                        guard let generatedKit else { return }
                        save(generatedKit, "recovery.iskra", type: .data, verifiesRecoveryKit: true)
                    }
                }
                secondary("Open the saved recovery kit", icon: "folder") { choose(.recoveryKit) }
                if inputKit != nil {
                    label("Recovery kit selected").font(.caption)
                    hint("Enter the key you saved and your password to make sure you can restore this account.")
                    secret("Recovery key", $recoveryKey)
                    secret("Recovery password", $password)
                    action("Verify saved kit") { confirmExport() }
                        .disabled(recoveryKey.isEmpty || password.isEmpty)
                }
                secondary("Cancel recovery kit setup", icon: "xmark") {
                    run {
                        _ = try await command("cancel_export")
                        try await refresh()
                        path = []
                    }
                }
            }
        }
    }

    private var recovery: some View {
        VStack(spacing: Theme.Spacing.roomy) {
            if !openedArchive {
                RecoveryPageHeading(title: label("Restore from a recovery kit"),
                                    message: label("Use your saved recovery file, recovery key and password."))
                secondary("Open the saved recovery kit", icon: "folder") { choose(.recoveryKit) }
                if inputKit != nil { label("Recovery kit selected").font(.caption) }
                secret("Recovery key", $recoveryKey)
                secret("Recovery password", $password)
                action("Open recovery kit") { openRecovery() }
                    .disabled(inputKit == nil || recoveryKey.isEmpty || password.isEmpty)
                DisclosureGroup {
                    hint("A verification file is needed to activate the account. You can open an archive without it.")
                    pinPicker
                } label: { label("Full account recovery") }
            } else {
                label("Archive access is read-only until the latest recovery kit is confirmed.")
                    .font(.callout).foregroundStyle(.secondary)
                secondary("Open archive segment", icon: "archivebox") { choose(.archive) }
                if !archiveText.isEmpty {
                    Text(archiveText).frame(maxWidth: .infinity, alignment: .leading).privacySensitive()
                }
                vaultRecovery
                if purpose == .restore {
                    field("Device name", $deviceName)
                    secret("Password for the new recovery kit", $password)
                    checkpointExchange
                }
                secondary("Close archive", icon: "xmark.circle") {
                    run {
                        _ = try await command("close_recovery")
                        openedArchive = false
                        clearInputs()
                    }
                }
            }
        }
    }

    private var vaultCheckpoint: (revision: UInt64, hash: String)? {
        let hash = vaultHash.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard let revision = UInt64(vaultRevision.trimmingCharacters(in: .whitespacesAndNewlines)),
              revision > 0, hash.utf8.count == 64,
              hash.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }) else { return nil }
        return (revision, hash)
    }

    private var vaultRecovery: some View {
        VStack(spacing: Theme.Spacing.normal) {
            field("Trusted Vault revision", $vaultRevision)
            field("Trusted Vault SHA-256", $vaultHash)
            label("Use the revision and hash saved separately from the Vault file.")
                .font(.caption).foregroundStyle(.secondary)
            secondary("Open Vault file", icon: "archivebox") { choose(.vault) }
                .disabled(vaultCheckpoint == nil)
            #if ISKRA_X_STANDALONE
            if canOpenWebDAV {
                Button { showingWebDAV = true } label: {
                    Label { Text(IskraXVaultMirrorForm.label("Open WebDAV mirror")) }
                    icon: { Image(systemName: "server.rack") }
                }
                .buttonStyle(.glassSecondary)
                .disabled(!ready || vaultCheckpoint == nil)
            }
            #endif
            if let vaultPreview {
                VStack(alignment: .leading, spacing: Theme.Spacing.normal) {
                    LabeledContent { Text("\(vaultPreview.total)") } label: { label("Verified archive messages") }
                    if vaultPreview.missing > 0 {
                        LabeledContent { Text("\(vaultPreview.missing)") } label: { label("Missing archive objects") }
                    }
                    if vaultPreview.messages.count < vaultPreview.total {
                        label("Showing the first 50 verified messages").font(.caption).foregroundStyle(.secondary)
                    }
                    ForEach(vaultPreview.messages) { message in
                        Text(message.truncated ? message.text + "…" : message.text)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .privacySensitive()
                    }
                }
                if vaultFile != nil {
                    Menu {
                        Button("HTML") { requestVaultExport(.html) }
                        Button("JSON") { requestVaultExport(.json) }
                    } label: {
                        label("Export archive")
                    }
                    .disabled(!ready)
                }
                if let exportedVaultFile {
                    LabeledContent { Text(verbatim: exportedVaultFile) } label: { label("Saved archive") }
                }
            }
        }
        .onChange(of: vaultHash) { clearVaultPreview() }
        .onChange(of: vaultRevision) { clearVaultPreview() }
        #if ISKRA_X_STANDALONE
        .onChange(of: scenePhase) { if scenePhase == .background { concealVaultPreview() } }
        .onChange(of: appLock?.isLocked) { if appLock?.isLocked == true { concealVaultPreview() } }
        .onReceive(NotificationCenter.default.publisher(for: IskraXAccountClient.mediaScopeChange)) { _ in
            concealVaultPreview()
        }
        .sheet(isPresented: $showingWebDAV) {
            IskraXVaultMirrorForm(actionTitle: "Open WebDAV mirror", inheritedTransport: nil, action: openWebDAV)
        }
        #endif
        .confirmationDialog(label("Export an unencrypted archive?"), isPresented: $confirmingVaultExport) {
            Button { choose(.vaultDestination) } label: { label("Choose destination folder") }
            Button(role: .cancel) {} label: { Text(Strings.Folders.cancel) }
        } message: {
            label("Anyone who can access the exported file can read its messages.")
        }
    }

    private func requestVaultExport(_ format: IskraXAccountClient.VaultExportFormat) {
        vaultExportFormat = format
        confirmingVaultExport = true
    }

    private func clearVaultPreview() {
        vaultPreview = nil
        vaultFile = nil
        exportedVaultFile = nil
        #if ISKRA_X_STANDALONE
        vaultPreviewGeneration = UUID()
        #endif
    }

    #if ISKRA_X_STANDALONE
    private func concealVaultPreview() {
        showingWebDAV = false
        clearVaultPreview()
    }

    private func openWebDAV(_ mirror: IskraXVaultMirrorConfiguration, transport: IskraXGroupWire.Transport) async throws {
        guard openedArchive, ready, let client, let checkpoint = vaultCheckpoint else {
            throw IskraXAccountsWire.Failure.invalid
        }
        clearVaultPreview()
        let generation = vaultPreviewGeneration
        let preview = try await mirror.preview(revision: checkpoint.revision, hash: checkpoint.hash,
                                               transport: transport, with: client)
        try Task.checkCancellation()
        guard openedArchive, generation == vaultPreviewGeneration, scenePhase != .background else {
            throw CancellationError()
        }
        vaultPreview = preview
    }
    #endif

    private var devices: some View {
        Form {
            if let selected {
                Section {
                    settingsLink("Approve a new device", .pairingApproval, icon: "qrcode")
                }
                Section {
                ForEach(selected.devices) { device in
                    HStack {
                        VStack(alignment: .leading) {
                            Text(device.label)
                            label(device.role == "manager" ? "Can manage devices" : "Linked device")
                                .font(.caption).foregroundStyle(.secondary)
                        }
                        Spacer()
                        if device.local {
                            label("This device").font(.caption).foregroundStyle(.secondary)
                        } else if selected.canManage {
                            Button(role: .destructive) {
                                revokeDevice = device
                                askingRevocation = true
                            } label: { label("Revoke device") }
                                .disabled(password.isEmpty || busy || selected.conflicted)
                        }
                    }
                }
                }
                Section {
                    Button { choose(.registry) } label: {
                        Label { label("Open device registry") } icon: { Image(systemName: "folder") }
                    }
                    if let ledger {
                        Button {
                            run {
                                _ = try await command("sync_ledger", ["ledger": ledger])
                                try await refresh()
                            }
                        } label: {
                            Label { label("Update device registry") } icon: { Image(systemName: "arrow.trianglehead.clockwise") }
                        }
                    }
                }
                .disabled(!ready)
                if selected.canManage || selected.conflicted {
                    Section { management(selected) }
                }
            }
        }
        .formStyle(.groupedRows)
        .navigationTitle(label("Devices"))
        .toolbarTitleDisplayMode(.inline)
    }

    private func management(_ account: Account) -> some View {
        VStack(spacing: Theme.Spacing.roomy) {
            secret("Password for the new recovery kit", $password)
            if account.conflicted {
                secondary("Resolve device conflict", icon: "checkmark.shield") {
                    startExport("resolve_conflict", ["password": password])
                }
                .disabled(password.isEmpty)
            } else {
                if account.devices.count > 1 {
                    secondary("Revoke other devices", icon: "xmark.shield") {
                        revokeDevice = nil
                        askingRevocation = true
                    }
                    .disabled(password.isEmpty)
                }
                secondary("Rotate the Nostr key", icon: "key") {
                    startExport("rotate", ["root": false, "password": password])
                }
                .disabled(password.isEmpty)
                secondary("Rotate the root key", icon: "lock.rotation") {
                    startExport("rotate", ["root": true, "password": password])
                }
                .disabled(password.isEmpty)
                secondary("Refresh recovery kit", icon: "arrow.clockwise") {
                    startExport("refresh_recovery_kit", ["password": password])
                }
                .disabled(password.isEmpty)
            }
        }
        .disabled(busy)
    }

    private var witness: some View {
        VStack(spacing: Theme.Spacing.roomy) {
            label("Keep the trusted checkpoint key separately from your recovery kit.")
                .font(.callout).foregroundStyle(.secondary)
            pinPicker
            secret("Password for the new recovery kit", $password)
            action("Set up recovery checkpoint") {
                guard let pin else { return }
                startExport("configure_witness", ["pin": pin, "password": password])
            }
            .disabled(pin == nil || password.isEmpty)
        }
    }

    private var checkpointExchange: some View {
        VStack(spacing: Theme.Spacing.roomy) {
            if let checkpointUpdate {
                secondary("Save checkpoint update", icon: "square.and.arrow.up") {
                    saveJSON(checkpointUpdate, "checkpoint-update.json")
                }
            }
            secondary("Save checkpoint request", icon: "arrow.up.document") {
                if purpose == .restore, let checkpointRequest {
                    saveJSON(checkpointRequest, "checkpoint-request.json")
                } else {
                    run {
                        let reply = try await command("witness_challenge")
                        guard let request = reply["freshness_request"] as? [String: Any] else {
                            throw IskraXAccountsWire.Failure.invalid
                        }
                        saveJSON(request, "checkpoint-request.json")
                    }
                }
            }
            secondary("Open checkpoint response", icon: "checkmark.shield") { choose(.proof) }
                .disabled(purpose == .restore && (deviceName.isEmpty || password.isEmpty))
        }
    }

    private var trust: some View {
        VStack(spacing: Theme.Spacing.roomy) {
            if let selected {
                QRCodeImage(text: selected.id).frame(width: 180, height: 180)
                Text(selected.id).font(.caption.monospaced()).textSelection(.enabled)
                secondary("Save my device registry", icon: "square.and.arrow.up") {
                    run {
                        let reply = try await command("export_ledger")
                        guard let ledger = reply["ledger"] as? [String: Any] else {
                            throw IskraXAccountsWire.Failure.invalid
                        }
                        saveJSON(ledger, "device-registry.json")
                    }
                }
            }
            label("Check your contact's root fingerprint with them before trusting their registry.")
                .font(.callout).foregroundStyle(.secondary)
            fingerprintPicker
            secondary("Open device registry", icon: "folder") { choose(.registry) }
            action("Trust the verified contact") {
                guard let ledger else { return }
                run {
                    _ = try await command("trust", ["fingerprint": fingerprint, "ledger": ledger])
                    path = []
                }
            }
            .disabled(fingerprint.count != 64 || ledger == nil)
        }
    }

    private var pairing: some View {
        VStack(spacing: Theme.Spacing.roomy) {
            if pairSession.isEmpty {
                hint("On your other device, open Devices and choose Approve a new device. Scan the fingerprint it shows.")
                fingerprintPicker
                field("Device name", $deviceName)
                action("Prepare a pairing request") {
                    run {
                        let output = try await command("pair_offer", ["root": fingerprint, "label": deviceName])
                        try showOffer(output)
                    }
                }
                .disabled(fingerprint.count != 64 || deviceName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
            if !displayedQR.isEmpty && pairApproval == nil {
                hint("Open the request file on your other device and scan this code there.")
                pairingQRCode
                secondary("Save pairing request", icon: "square.and.arrow.up") { exportPairingFile() }
            }
            secondary("Open pairing approval", icon: "folder") { choose(.approval) }
            if let pairApproval {
                hint("Scan the confirmation code shown on your other device.")
                pairingCodeInput
                if pairSession.isEmpty { field("Pairing session", $pairSession) }
                action("Finish pairing") {
                    run {
                        guard let data = Data(base64Encoded: enteredQR) else { throw IskraXAccountsWire.Failure.invalid }
                        _ = try await command("pair_finish", [
                            "session": pairSession, "approval": pairApproval,
                            "code": try IskraXAccountsWire.object(in: data)
                        ])
                        try await refresh()
                        path = []
                    }
                }
                .disabled(enteredQR.isEmpty || pairSession.isEmpty)
            }
        }
    }

    private var pairingApproval: some View {
        VStack(spacing: Theme.Spacing.roomy) {
            if let selected, displayedQR.isEmpty {
                hint("Scan this fingerprint with the new device, then open its request file here.")
                QRCodeImage(text: selected.id).frame(width: 180, height: 180)
                Text(selected.id).font(.caption.monospaced()).textSelection(.enabled)
                secondary("Open pairing request", icon: "folder") { choose(.offer) }
                ForEach(approvals) { approval in
                    Button(approval.label) {
                        run { try showApproval(await command("pair_approval", ["session": approval.session])) }
                    }.buttonStyle(.glassSecondary).disabled(busy)
                }
            }
            if !displayedQR.isEmpty {
                hint("Open the approval file on the new device and scan this confirmation code there.")
                pairingQRCode
                secondary("Save pairing approval", icon: "square.and.arrow.up") { exportPairingFile() }
            } else if let pairOffer {
                hint("Scan the code now shown on the new device.")
                pairingCodeInput
                if selected?.canManage == true {
                    secret("Password for the new recovery kit", $password)
                }
                action("Approve pairing") {
                    run {
                        var fields: [String: Any] = ["offer": pairOffer, "code": enteredQR]
                        if !password.isEmpty { fields["password"] = password }
                        let reply = try await command("pair_approve", fields)
                        if reply["recovery_key"] != nil { try acceptExport(reply) }
                        else { try showApproval(reply) }
                        enteredQR = ""
                        try await refresh()
                    }
                }
                .disabled(enteredQR.isEmpty)
            }
        }
    }

    private var pairingQRCode: some View {
        QRCodeImage(text: displayedQR).frame(width: 200, height: 200).privacySensitive()
    }

    private var pairingCodeInput: some View {
        VStack(spacing: Theme.Spacing.close) {
            secret("Pairing QR code", $enteredQR)
            scanButton(for: .pairingImage)
            secondary("Read pairing code from QR image", icon: "qrcode.viewfinder") { choose(.pairingImage) }
        }
    }

    private var fingerprintPicker: some View {
        VStack(spacing: Theme.Spacing.close) {
            field("Root fingerprint", $fingerprint)
            scanButton(for: .fingerprintImage)
            secondary("Read fingerprint from QR image", icon: "qrcode.viewfinder") { choose(.fingerprintImage) }
        }
    }

    @ViewBuilder
    private func scanButton(for purpose: Input) -> some View {
        #if os(iOS)
        Button {
            scanPurpose = purpose
            scanning = true
        } label: {
            Label(String(app: Strings.QR.scan), systemImage: "camera.viewfinder")
        }
        .buttonStyle(.glassSecondary)
        .disabled(!ready)
        #endif
    }

    private func acceptCode(_ value: String, for purpose: Input) -> Bool {
        switch purpose {
        case .fingerprintImage:
            guard value.utf8.count == 64, value.utf8.allSatisfy({
                (48...57).contains($0) || (65...70).contains($0) || (97...102).contains($0)
            }) else { return false }
            fingerprint = value
            return true
        case .pairingImage:
            guard value.utf8.count <= 1200, let decoded = Data(base64Encoded: value),
                  let code = try? IskraXAccountsWire.object(in: decoded) else { return false }
            let offer = (code["offer"] as? [UInt8])?.count == 32 && (code["secret"] as? [UInt8])?.count == 32
            let approval = (code["approval"] as? [UInt8])?.count == 32
            guard offer || approval else { return false }
            enteredQR = value
            return true
        default: return false
        }
    }

    private var pinPicker: some View {
        VStack(spacing: Theme.Spacing.close) {
            secondary("Open the separately trusted checkpoint key", icon: "lock.shield") { choose(.pin) }
            if pin != nil { label("Checkpoint key selected").font(.caption) }
        }
    }

    // MARK: - Actions

    private func open() async {
        #if DEBUG
        let emergencyProbe = CommandLine.arguments.contains("--probe-iskra-x-emergency")
        let classicProbe = CommandLine.arguments.contains("--probe-iskra-x-classic")
        if emergencyProbe || classicProbe || CommandLine.arguments.contains("--probe-iskra-x-accounts") {
            do {
                if emergencyProbe {
                    try await IskraXAccountsWire.probeEmergency()
                    FileHandle.standardOutput.write(Data("Iskra X emergency: wrong PIN preserved account, valid PIN erased, new account setup verified\n".utf8))
                } else if classicProbe {
                    try await IskraXClassicProbe.run(arguments: CommandLine.arguments)
                    FileHandle.standardOutput.write(Data("Iskra X Marmot: explicit profile, two-way WSS text and reopen verified\n".utf8))
                } else {
                    try await IskraXAccountsWire.probe()
                    FileHandle.standardOutput.write(Data("Iskra X accounts: verified saved kit, reopened account, archive-only without checkpoint\n".utf8))
                }
                exit(0)
            } catch {
                let area = emergencyProbe ? "emergency" : (classicProbe ? "Marmot" : "accounts")
                let detail = (error as? IskraXAccountsWire.Failure).map { String(describing: $0) } ?? String(describing: type(of: error))
                FileHandle.standardOutput.write(Data("Iskra X \(area): verification failed (\(detail))\n".utf8))
                exit(1)
            }
        }
        #endif
        do {
            let opened = try IskraXAccountClient()
            client = opened
            emergencyLocked = await opened.isEmergencyLocked()
            if emergencyLocked { await updateEmergencyPresentation() }
            try await opened.open()
            try Task.checkCancellation()
            try await refresh()
            try Task.checkCancellation()
            emergencyLocked = false
            await updateEmergencyPresentation()
        } catch is CancellationError {
            return
        } catch {
            if !emergencyLocked { client = nil }
            show(error)
        }
        busy = false
    }

    private func command(_ name: String, _ fields: [String: Any] = [:]) async throws -> [String: Any] {
        guard let client else { throw IskraXAccountsWire.Failure.invalid }
        return try await IskraXAccountsWire.send(name, to: client, fields: fields)
    }

    private func refresh() async throws {
        let result = try await command("list")
        guard let list = result["accounts"] else { throw IskraXAccountsWire.Failure.invalid }
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        accounts = try decoder.decode([Account].self, from: JSONSerialization.data(withJSONObject: list))
        selectedID = result["selected"] as? String
        classicAvailable = await client?.supportsClassic() == true
        groupsAvailable = await client?.supportsGroupWorkspace() == true
        let staged = result["pending_export"] as? [String: Any]
        pending = staged != nil
        pendingConfirmed = staged?["confirmed"] as? Bool == true
        if let values = result["paired_approvals"] as? [[String: Any]] {
            approvals = try decoder.decode([SavedApproval].self, from: JSONSerialization.data(withJSONObject: values))
        }
    }

    private func resumeExport() {
        if pendingConfirmed {
            run {
                let result = try await command("pending_witness_update")
                try setCheckpointUpdate(result)
                path = [.verify]
            }
        } else {
            path = [.verify]
        }
    }

    private func emergencyLock() {
        guard let client else { return }
        run {
            concealAccounts()
            IskraXEmergencyPresentation.shared.erasingLocalData = true
            do {
                try await client.emergencyLock()
                try await finishLocalReset(client)
            } catch {
                await updateEmergencyPresentation()
                throw error
            }
        }
    }

    private func retryEmergencyLock() {
        guard let client else { return }
        run {
            try await client.emergencyLock()
            try await finishLocalReset(client)
        }
    }

    private func concealAccounts() {
        emergencyLocked = true
        openedArchive = false
        exporting = false
        importing = false
        saveItem = nil
        #if os(iOS)
        scanning = false
        #endif
        clearInputs()
        path = []
        accounts = []
        approvals = []
        selectedID = nil
        pending = false
        pendingConfirmed = false
    }

    private func finishLocalReset(_ client: IskraXAccountClient) async throws {
        // The standalone root remounts on localDataReset, including its app lock.
        #if !ISKRA_X_STANDALONE
        try await client.open()
        try await refresh()
        emergencyLocked = false
        await updateEmergencyPresentation()
        #endif
    }

    private func updateEmergencyPresentation() async {
        let presentation = IskraXEmergencyPresentation.shared
        if let client {
            let erasing = await client.isEmergencyLocked()
            guard !Task.isCancelled else { return }
            presentation.erasingLocalData = erasing
            hasEmergencyPIN = (try? await client.hasEmergencyPIN()) ?? false
        } else {
            hasEmergencyPIN = false
        }
        if !Task.isCancelled { presentation.pinAction = hasEmergencyPIN ? submitEmergencyPIN : nil }
    }

    private func submitEmergencyPIN(_ pin: String) async throws -> Bool {
        guard ready, let client else { throw IskraXAccountsWire.Failure.invalid }
        busy = true
        defer { busy = false }
        do {
            guard try await client.submitEmergencyPIN(pin) else { return false }
            concealAccounts()
            try await finishLocalReset(client)
            return true
        } catch {
            if await client.isEmergencyLocked() {
                concealAccounts()
                await updateEmergencyPresentation()
            }
            throw error
        }
    }

    private func startExport(_ name: String, _ fields: [String: Any]) {
        run { try acceptExport(await command(name, fields)) }
    }

    private func acceptExport(_ reply: [String: Any]) throws {
        guard let key = reply["recovery_key"] as? String else { throw IskraXAccountsWire.Failure.invalid }
        generatedKit = try IskraXAccountsWire.bytes(reply, key: "file")
        displayedKey = key
        inputKit = nil
        recoveryKey = ""
        password = ""
        nsec = ""
        purpose = nil
        checkpointUpdate = nil
        pending = true
        if path.last == .register { path = [.verify] }
        else if path.last != .verify { path.append(.verify) }
    }

    private func confirmExport() {
        guard let inputKit else { return }
        let previousAccount = selectedID
        run {
            let result = try await command("confirm_export", [
                "file": inputKit.base64EncodedString(), "password": password, "recovery_key": recoveryKey
            ])
            displayedKey = ""
            generatedKit = nil
            self.inputKit = nil
            password = ""
            recoveryKey = ""
            if result["witness_update"] is [String: Any] {
                try setCheckpointUpdate(result)
            } else {
                try await refresh()
                clearInputs()
                path = []
                if selectedID != previousAccount { showingSettings = false }
            }
        }
    }

    private func setCheckpointUpdate(_ result: [String: Any]) throws {
        guard let update = result["witness_update"] as? [String: Any],
              let ledger = result["ledger"] as? [String: Any] else {
            throw IskraXAccountsWire.Failure.invalid
        }
        checkpointUpdate = ["witness_update": update, "ledger": ledger]
        purpose = .publish
        pendingConfirmed = true
    }

    private func openRecovery() {
        guard let inputKit else { return }
        run {
            var input: [String: Any] = [
                "file": inputKit.base64EncodedString(), "password": password, "recovery_key": recoveryKey
            ]
            if let pin { input["pin"] = pin }
            let result = try await command("open_recovery", input)
            openedArchive = result["access"] as? String == "archive_only"
            #if ISKRA_X_STANDALONE
            canOpenWebDAV = result["webdav"] as? Bool == true
            #endif
            checkpointRequest = result["freshness_request"] as? [String: Any]
            purpose = checkpointRequest == nil ? nil : .restore
            password = ""
            recoveryKey = ""
        }
    }

    private func showOffer(_ output: [String: Any]) throws {
        guard let code = output["pairing_code"] as? String,
              let session = output["session"] as? String,
              let offer = output["offer"] as? [String: Any] else {
            throw IskraXAccountsWire.Failure.invalid
        }
        displayedQR = code
        pairSession = session
        try preparePairingFile(offer, name: "pairing-request.json")
    }

    private func showApproval(_ reply: [String: Any]) throws {
        guard let approval = reply["approval"] as? [String: Any],
              let confirmation = reply["confirmation"] as? [String: Any],
              let session = reply["session"] as? String else {
            throw IskraXAccountsWire.Failure.invalid
        }
        displayedQR = try JSONSerialization.data(withJSONObject: confirmation).base64EncodedString()
        try preparePairingFile(["session": session, "approval": approval], name: "pairing-approval.json")
    }

    private func preparePairingFile(_ object: [String: Any], name: String) throws {
        let data = try JSONSerialization.data(withJSONObject: object)
        outgoingPairingFile = SaveItem(document: IskraXAccountsDocument(data: data), name: name, type: .json,
                                       verifiesRecoveryKit: false)
        exportPairingFile()
    }

    private func exportPairingFile() {
        guard let outgoingPairingFile else { return }
        saveItem = outgoingPairingFile
        exporting = true
    }

    private func choose(_ input: Input) {
        self.input = input
        importing = true
    }

    private func receive(_ result: Result<URL, Error>) {
        let input = self.input
        if case let .failure(error) = result, Self.cancelled(error) { return }
        run {
            let url = try result.get()
            if input == .vault {
                guard let client, let checkpoint = vaultCheckpoint else { throw IskraXAccountsWire.Failure.invalid }
                clearVaultPreview()
                var response = try await client.previewVaultFile(url, revision: checkpoint.revision, hash: checkpoint.hash)
                guard openedArchive, vaultCheckpoint?.revision == checkpoint.revision,
                      vaultCheckpoint?.hash == checkpoint.hash else {
                    response.resetBytes(in: 0..<response.count)
                    return
                }
                vaultPreview = try IskraXAccountsWire.decodeVaultPreview(&response)
                vaultFile = url
                return
            }
            if input == .vaultDestination {
                guard openedArchive, let client, let vaultFile, let checkpoint = vaultCheckpoint else {
                    throw IskraXAccountsWire.Failure.invalid
                }
                let response = try await client.exportVaultFile(vaultFile, revision: checkpoint.revision,
                                                               hash: checkpoint.hash, to: url, format: vaultExportFormat)
                guard openedArchive, self.vaultFile == vaultFile else { return }
                exportedVaultFile = try IskraXAccountsWire.decodeVaultExport(response)
                return
            }
            let data = try IskraXAccountsWire.read(url)
            switch input {
            case .recoveryKit: inputKit = data
            case .pin: pin = try IskraXAccountsWire.object(in: data)
            case .offer: pairOffer = try IskraXAccountsWire.object(in: data)
            case .approval:
                let file = try IskraXAccountsWire.object(in: data)
                pairApproval = file["approval"] as? [String: Any] ?? file
                pairSession = file["session"] as? String ?? pairSession
            case .registry: ledger = try IskraXAccountsWire.object(in: data)
            case .pairingImage, .fingerprintImage:
                guard QRCode.read(imageData: data).contains(where: { acceptCode($0, for: input) }) else {
                    throw IskraXAccountsWire.Failure.invalid
                }
            case .proof: try await acceptProof(data)
            case .archive:
                let segment = try IskraXAccountsWire.object(in: data)
                let reply = try await command("read_archive", ["segment": segment])
                let plaintext = try IskraXAccountsWire.bytes(reply, key: "archive_segment")
                guard let text = String(data: plaintext, encoding: .utf8) else {
                    throw IskraXAccountsWire.Failure.invalid
                }
                archiveText = text
            case .vault, .vaultDestination: break
            }
        }
    }

    private func acceptProof(_ data: Data) async throws {
        let proof = try IskraXAccountsWire.object(in: data)
        if purpose == .publish {
            let result = try await command("confirm_witness", ["proof": proof])
            try await refresh()
            path = []
            if result["retired"] as? Bool == true { problem = "A newer recovery kit has already been confirmed" }
        } else {
            try acceptExport(await command("recover", ["proof": proof, "device": deviceName, "password": password]))
            openedArchive = false
        }
    }

    private func saveJSON(_ object: [String: Any], _ name: String) {
        do { try save(JSONSerialization.data(withJSONObject: object), name, type: .json) }
        catch { show(error) }
    }

    private func save(_ data: Data, _ name: String, type: UTType, verifiesRecoveryKit: Bool = false) {
        saveItem = SaveItem(document: IskraXAccountsDocument(data: data), name: name, type: type,
                            verifiesRecoveryKit: verifiesRecoveryKit)
        exporting = true
    }

    private func run(_ operation: @escaping @MainActor () async throws -> Void) {
        guard ready else { return }
        busy = true
        Task {
            defer { busy = false }
            do { try await operation() } catch { show(error) }
        }
    }

    private func clearInputs() {
        registrationFocus = nil
        name = ""
        deviceName = ""
        savedIdentityKey = false
        nsec = ""
        password = ""
        recoveryKey = ""
        displayedKey = ""
        enteredQR = ""
        displayedQR = ""
        outgoingPairingFile = nil
        archiveText = ""
        vaultRevision = ""
        vaultHash = ""
        clearVaultPreview()
        #if ISKRA_X_STANDALONE
        canOpenWebDAV = false
        showingWebDAV = false
        #endif
        inputKit = nil
        generatedKit = nil
        pin = nil
        purpose = nil
        checkpointRequest = nil
        checkpointUpdate = nil
        fingerprint = ""
        ledger = nil
        pairOffer = nil
        pairApproval = nil
        pairSession = ""
    }

    private func show(_ error: Error) {
        if let failure = error as? IskraXAccountsWire.Failure, case let .refused(code) = failure {
            switch code {
            case "identity_exists": problem = "This account is already on this device"
            case "wrong_identity" where path.last == .importIdentity: problem = "Enter the private key starting with nsec1"
            case "pending": problem = "A recovery kit must be verified before continuing"
            case "wrong_export": problem = "Choose the same recovery kit you saved"
            case "checkpoint", "expired": problem = "The checkpoint response is stale or doesn't match"
            case "file_exists": problem = "An archive with this name already exists in that folder"
            case "invalid_request" where path.last == .register || path.last == .importIdentity || path.last == .saveIdentity:
                problem = "Check your account name"
            case "invalid_account", "wrong_identity": problem = "The file or credentials could not be verified"
            default: problem = "The account operation could not be completed"
            }
        } else {
            problem = "The account operation could not be completed"
        }
    }

    private static func cancelled(_ error: Error) -> Bool {
        (error as NSError).domain == NSCocoaErrorDomain && (error as NSError).code == NSUserCancelledError
    }

    // MARK: - Shared Iskra form styles

    private func label(_ key: LocalizedStringKey) -> Text {
        Text(key, tableName: "IskraXAccounts", bundle: .module)
    }

    private func hint(_ key: LocalizedStringKey) -> some View {
        label(key).font(.callout).foregroundStyle(.secondary)
    }

    private func emergencyLabel(_ key: LocalizedStringKey) -> Text {
        Text(key, tableName: "IskraXEmergency", bundle: .module)
    }

    private func accountStatus(_ account: Account) -> Text {
        if account.needsKeyRefresh { return label("Device keys need updating") }
        if account.conflicted { return label("Conflicting device records") }
        if account.quarantined { return label("Device checkpoint requires recovery") }
        return label("Device access revoked")
    }

    private func field(_ title: LocalizedStringKey, _ binding: Binding<String>) -> some View {
        TextField("", text: binding, prompt: label(title))
            .entryField()
            .accessibilityLabel(label(title))
    }

    private func secret(_ title: LocalizedStringKey, _ binding: Binding<String>) -> some View {
        SecureField("", text: binding, prompt: label(title))
            .entryField()
            .privacySensitive()
            .accessibilityLabel(label(title))
    }

    private func action(_ title: LocalizedStringKey, perform: @escaping () -> Void) -> some View {
        Button(action: perform) { label(title).frame(maxWidth: .infinity) }
            .buttonStyle(.glassAction)
            .disabled(!ready)
    }

    private func secondary(_ title: LocalizedStringKey, icon: String, perform: @escaping () -> Void) -> some View {
        Button(action: perform) { Label { label(title) } icon: { Image(systemName: icon) } }
            .buttonStyle(.glassSecondary)
            .disabled(!ready)
    }

    private func link(_ title: LocalizedStringKey, _ destination: Page, icon: String) -> some View {
        NavigationLink(value: destination) { Label { label(title) } icon: { Image(systemName: icon) } }
            .buttonStyle(.glassSecondary)
            .disabled(!ready)
    }

    private func form<Content: View>(_ title: LocalizedStringKey, @ViewBuilder content: () -> Content) -> some View {
        ScrollView {
            content()
                .frame(maxWidth: Theme.Size.signInColumn)
                .frame(maxWidth: .infinity)
                .padding(Theme.Spacing.generous)
        }
        .scrollBounceBehavior(.basedOnSize)
        .navigationTitle(label(title))
        .toolbarTitleDisplayMode(.inline)
    }
}
#endif
