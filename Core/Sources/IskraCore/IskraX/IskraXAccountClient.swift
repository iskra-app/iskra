#if DEBUG || ISKRA_X_STANDALONE
import CryptoKit
import Darwin
import Foundation
import Security
#if ISKRA_X_STANDALONE
import UserNotifications
#endif

/// Separate database and key service for the account SDK. Never opens Matrix or fixture state.
public actor IskraXAccountClient {
    private static let lifecycle = NSLock()
    private struct ClassicSession {
        let library: IskraXClassicLibrary
        let handle: UInt64
    }

    private struct WorkspaceSession: Sendable {
        let library: IskraXLibrary
        let handle: UInt64
        let request: IskraXLibrary.Request
        let free: IskraXLibrary.Free
        let close: IskraXLibrary.Close
    }

    private enum WorkspaceKind {
        case groups, attachments, vault

        var symbolPrefix: String {
            switch self {
            case .groups: "iskra_x_group_workspace"
            case .attachments: "iskra_x_attachment"
            case .vault: "iskra_x_vault_capture"
            }
        }

        var folder: String {
            switch self {
            case .groups: "native-groups"
            case .attachments: "attachments"
            case .vault: "native-vault"
            }
        }

        var keySalt: String {
            switch self {
            case .groups: "Iskra X native group storage v1"
            case .attachments: "Iskra X native attachment storage v1"
            case .vault: "Iskra X native Vault storage v1"
            }
        }
    }

    private typealias OpenWorkspace = @convention(c) (UInt64, UnsafePointer<CChar>, UnsafePointer<UInt8>) -> UInt64
    private typealias OpenGroupCompanion = @convention(c) (UInt64, UInt64, UnsafePointer<CChar>, UnsafePointer<UInt8>) -> UInt64
    private static let classicSessions = IskraXScopedSessions<ClassicSession>()
    private static let groupSessions = IskraXScopedSessions<WorkspaceSession>()
    private static let attachmentSessions = IskraXScopedSessions<WorkspaceSession>()
    private static let vaultSessions = IskraXScopedSessions<WorkspaceSession>()
    private struct StoreScope {
        var probeID: UUID?
        var directory: String { probeID.map { "Iskra-X-Account-Probe-\($0)" } ?? "Iskra-X-Accounts" }
        var keyName: String { probeID?.uuidString ?? "storage-v1" }
        var pinKey: String { probeID.map { "emergency-pin-probe-\($0)" } ?? "emergency-pin-verifier-v1" }
        var accountDirectory: URL {
            URL.applicationSupportDirectory.appending(component: directory, directoryHint: .isDirectory)
        }

        // The account tree contains the native and classic databases, including
        // their journals, search indexes, drafts and unsent messages. Include
        // app-owned copies that can live in support, caches or temporary storage.
        // Files shared or exported by the user have their own lifetime.
        var erasureLocations: [URL] {
            let roots = [URL.applicationSupportDirectory, .cachesDirectory, .temporaryDirectory]
            let names = ["Iskra-X-Vault-Cache", "Iskra-X-Attachments", "Iskra-X-Recovery-Cache"]
            var ownDirectories = [accountDirectory]
            #if ISKRA_X_STANDALONE
            if probeID == nil { ownDirectories.append(AppEnvironment.iskraXAppearanceDirectory) }
            #endif
            return ownDirectories + roots.flatMap { root in
                names.map { name in
                    root.appending(component: name + (probeID.map { "-Probe-\($0)" } ?? ""),
                                   directoryHint: .isDirectory)
                }
            }
        }

        var marker: URL {
            URL.applicationSupportDirectory.appending(component: "Iskra-X-Emergency-Lock" + (probeID.map { "-\($0)" } ?? ""))
        }

        var state: EmergencyState? {
            let file = marker
            guard FileManager.default.fileExists(atPath: file.path) else { return nil }
            guard let byte = try? Data(contentsOf: file).first, let state = EmergencyState(rawValue: byte) else {
                return .erasing
            }
            return state
        }

        func write(_ state: EmergencyState) throws {
            let parent = marker.deletingLastPathComponent()
            try FileManager.default.createDirectory(at: parent, withIntermediateDirectories: true)
            try Data([state.rawValue]).write(to: marker, options: .atomic)
        }
    }

    private enum EmergencyState: UInt8 {
        case erasing = 1
        // The previous app wrote this only after erasing all account data.
        case legacyRecoveryOnly = 2
    }

    private let library: IskraXLibrary
    private var id: UInt64 = 0
    private var scope = StoreScope()
    private let classicSessionID = UUID()
    private let groupSessionID = UUID()
    private let attachmentSessionID = UUID()
    private let vaultSessionID = UUID()

    public init() throws {
        library = try IskraXLibrary(scope: "account")
    }

    public func open(probeID: UUID? = nil) throws {
        try Self.lifecycle.withLock {
            guard id == 0 else { return }
            scope = StoreScope(probeID: probeID)
            switch scope.state {
            case .erasing:
                try completeErasure()
            case .legacyRecoveryOnly:
                #if ISKRA_X_STANDALONE
                if scope.probeID == nil { Self.resetStandalonePreferences() }
                #endif
                try removeIfPresent(scope.marker)
                #if ISKRA_X_STANDALONE
                if scope.probeID == nil { Self.notifyLocalDataReset() }
                #endif
            case nil:
                try removeUninstalledAccountKeys()
            }
            id = try library.openStore(directory: scope.directory, filename: "accounts.sqlite3",
                                       keychain: AppEnvironment.iskraXAccountKeychain, keyName: scope.keyName)
        }
    }

    public func request(_ body: Data) throws -> Data {
        try Task.checkCancellation()
        return try Self.lifecycle.withLock {
            guard id != 0, scope.state == nil else {
                throw IskraXFixtureClient.Failure.storage
            }
            #if ISKRA_X_STANDALONE
            struct Command: Decodable { let command: String }
            let changesSelection = (try? JSONDecoder().decode(Command.self, from: body))
                .map { Self.accountSelectionCommands.contains($0.command) } == true
            let before = changesSelection ? try? selectedWorkspaceIdentity() : nil
            #endif
            let response = try accountRequest(body)
            #if ISKRA_X_STANDALONE
            if changesSelection, before != (try? selectedWorkspaceIdentity()) { Self.mediaScopeChanged() }
            #endif
            return response
        }
    }

    public enum VaultExportFormat: String, Sendable { case html, json }

    public func previewVaultFile(_ url: URL, revision: UInt64, hash: String) async throws -> Data {
        try await requestVaultFile(url, revision: revision, hash: hash)
    }

    public func exportVaultFile(_ url: URL, revision: UInt64, hash: String,
                                to folder: URL, format: VaultExportFormat) async throws -> Data {
        try await requestVaultFile(url, revision: revision, hash: hash, export: (folder, format))
    }

    func previewVaultWebDAV(_ request: Data) async throws -> Data {
        try await requestVaultRead(request)
    }

    private func requestVaultFile(_ url: URL, revision: UInt64, hash: String,
                                  export: (URL, VaultExportFormat)? = nil) async throws -> Data {
        var input: [String: Any] = [
            "command": "preview_vault_file", "path": url.path, "revision": revision, "hash": hash
        ]
        if let (folder, format) = export {
            input["command"] = "export_vault_file"
            input["destination"] = folder.path
            input["format"] = format.rawValue
        }
        let body = try JSONSerialization.data(withJSONObject: input)
        return try await requestVaultRead(body, scopedURLs: [url] + (export.map { [$0.0] } ?? []))
    }

    private func requestVaultRead(_ body: Data, scopedURLs: [URL] = []) async throws -> Data {
        let account = try Self.lifecycle.withLock {
            guard id != 0, scope.state == nil else {
                throw IskraXFixtureClient.Failure.storage
            }
            return id
        }
        let library = self.library
        let pending = Task.detached {
            try Task.checkCancellation()
            let secured = scopedURLs.filter { $0.startAccessingSecurityScopedResource() }
            defer { secured.forEach { $0.stopAccessingSecurityScopedResource() } }
            return try Self.accountRequest(library, id: account, body: body)
        }
        let response = try await withTaskCancellationHandler {
            try await pending.value
        } onCancel: { pending.cancel() }
        try Task.checkCancellation()
        return try Self.lifecycle.withLock {
            guard id == account, scope.state == nil else {
                throw IskraXFixtureClient.Failure.storage
            }
            return response
        }
    }

    private func accountRequest(_ body: Data) throws -> Data {
        try Self.accountRequest(library, id: id, body: body)
    }

    private static func accountRequest(_ library: IskraXLibrary, id: UInt64, body: Data) throws -> Data {
        let output = body.withUnsafeBytes { buffer in
            library.request(id, buffer.bindMemory(to: UInt8.self).baseAddress, buffer.count)
        }
        guard let output else { throw IskraXFixtureClient.Failure.invalidResponse }
        defer { library.free(output) }
        return Data(bytes: output, count: strlen(output))
    }

    public func close() {
        Self.lifecycle.withLock { closeAccount() }
    }

    private func closeAccount() {
        Self.classicSessions.close(classicSessionID)
        Self.vaultSessions.close(vaultSessionID)
        Self.groupSessions.close(groupSessionID)
        Self.attachmentSessions.close(attachmentSessionID)
        guard id != 0 else { return }
        library.close(id)
        id = 0
    }

    public func supportsClassic() -> Bool {
        Self.lifecycle.withLock {
            id != 0 && scope.state == nil &&
                library.symbol("iskra_x_accounts_open_classic") != nil &&
                library.symbol("iskra_x_accounts_request_classic") != nil &&
                (try? IskraXClassicLibrary()) != nil
        }
    }

    public func openClassic(relay: URL) throws {
        try openClassic(relay: relay, fixtureCertificate: nil)
    }

    public func openClassicFixture(relay: URL, certificate: String) throws {
        let host = URLComponents(url: relay, resolvingAgainstBaseURL: false)?.host
        guard relay.scheme == "wss", let host, ["localhost", "127.0.0.1", "::1", "[::1]"].contains(host),
              certificate.utf8.count <= 16_384, Data(base64Encoded: certificate) != nil else {
            throw IskraXFixtureClient.Failure.invalidResponse
        }
        try openClassic(relay: relay, fixtureCertificate: certificate)
    }

    private func openClassic(relay: URL, fixtureCertificate: String?) throws {
        try Task.checkCancellation()
        try Self.lifecycle.withLock {
            guard id != 0, scope.state == nil, fixtureCertificate == nil || scope.probeID != nil,
                  let open = library.symbol("iskra_x_accounts_open_classic"),
                  var master = try AppEnvironment.iskraXAccountKeychain.data(for: scope.keyName), master.count == 32 else {
                throw IskraXFixtureClient.Failure.storage
            }
            defer { master.resetBytes(in: 0..<master.count) }
            let classic = try IskraXClassicLibrary()
            var options = ["relay": relay.absoluteString, "consent": "marmot_classic"]
            options["tls_certificate"] = fixtureCertificate
            let configuration = try JSONSerialization.data(withJSONObject: options)
            let directory = scope.accountDirectory.appending(component: "classic", directoryHint: .isDirectory)
            let bridge = unsafeBitCast(open, to: IskraXClassicLibrary.BridgeOpen.self)
            Self.classicSessions.close(classicSessionID)
            let handle = directory.path.withCString { path in
                master.withUnsafeBytes { bytes in
                    configuration.withUnsafeBytes { config in
                        bridge(id, path, bytes.bindMemory(to: UInt8.self).baseAddress!,
                               config.bindMemory(to: UInt8.self).baseAddress, config.count, classic.open)
                    }
                }
            }
            guard handle != 0 else { throw IskraXFixtureClient.Failure.storage }
            Self.classicSessions.add(classicSessionID, scope: scope.directory, session: .init(library: classic, handle: handle)) {
                $0.library.close($0.handle)
            }
        }
    }

    public func requestClassic(_ body: Data) throws -> Data {
        try Task.checkCancellation()
        return try Self.lifecycle.withLock {
            guard id != 0, scope.state == nil, let session = Self.classicSessions.get(classicSessionID),
                  let request = library.symbol("iskra_x_accounts_request_classic") else {
                throw IskraXFixtureClient.Failure.storage
            }
            let bridge = unsafeBitCast(request, to: IskraXClassicLibrary.BridgeRequest.self)
            let output = body.withUnsafeBytes { bytes in
                bridge(id, session.handle, bytes.bindMemory(to: UInt8.self).baseAddress, bytes.count, session.library.request)
            }
            guard let output else { throw IskraXFixtureClient.Failure.invalidResponse }
            defer { session.library.free(output) }
            return Data(bytes: output, count: strlen(output))
        }
    }

    public func closeClassic() {
        Self.lifecycle.withLock { Self.classicSessions.close(classicSessionID) }
    }

    public func supportsGroupWorkspace() -> Bool {
        Self.lifecycle.withLock {
            id != 0 && scope.state == nil &&
                ["open", "request", "free", "close"].allSatisfy { library.symbol("iskra_x_group_workspace_\($0)") != nil }
        }
    }

    public func openGroupWorkspace() throws {
        _ = try openWorkspace(.groups, sessions: Self.groupSessions, sessionID: groupSessionID)
    }

    public func openAttachmentWorkspace() throws {
        _ = try openWorkspace(.attachments, sessions: Self.attachmentSessions, sessionID: attachmentSessionID)
    }

    #if ISKRA_X_STANDALONE
    func supportsBoundAttachmentWorkspace() -> Bool {
        Self.lifecycle.withLock {
            id != 0 && scope.state == nil && library.symbol("iskra_x_attachment_open_for_group") != nil
        }
    }

    static let mediaScopeChange = Notification.Name("IskraX.mediaScopeChange")
    private static let accountSelectionCommands: Set<String> = [
        "select", "confirm_export", "confirm_witness", "recover", "pair_finish", "sync_ledger", "observe"
    ]

    private static func mediaScopeChanged() {
        Task { @MainActor in NotificationCenter.default.post(name: mediaScopeChange, object: nil) }
    }

    func activeMediaIdentity() throws -> String {
        try Self.lifecycle.withLock {
            guard id != 0, scope.state == nil else { throw IskraXFixtureClient.Failure.storage }
            return try selectedWorkspaceIdentity()
        }
    }

    func savedStickerIDs() throws -> [String] {
        try Self.lifecycle.withLock {
            let folder = try stickerDirectory()
            guard FileManager.default.fileExists(atPath: folder.path) else { return [] }
            return try FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: [])
                .filter { $0.pathExtension == "png" }
                .map(\.lastPathComponent).sorted(by: >)
        }
    }

    func savedSticker(_ id: String) throws -> Data {
        guard id.utf8.count <= 100, id.hasSuffix(".png"),
              id.dropLast(4).utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) || $0 == 45 }) else {
            throw IskraXFixtureClient.Failure.invalidResponse
        }
        return try Self.lifecycle.withLock {
            let file = try stickerDirectory().appending(component: id)
            let values = try file.resourceValues(forKeys: [.fileSizeKey, .isRegularFileKey, .isSymbolicLinkKey])
            guard values.isRegularFile == true, values.isSymbolicLink == false, let size = values.fileSize,
                  (1...512 * 1024).contains(size) else { throw IskraXFixtureClient.Failure.invalidResponse }
            let bytes = try Data(contentsOf: file)
            guard PhotoMetadata.cleanEditedExtension(bytes) == "png" else {
                throw IskraXFixtureClient.Failure.invalidResponse
            }
            return bytes
        }
    }

    func saveSticker(_ bytes: Data, identity: String) throws {
        guard bytes.count <= 512 * 1024, PhotoMetadata.cleanEditedExtension(bytes) == "png" else {
            throw IskraXFixtureClient.Failure.invalidResponse
        }
        try Self.lifecycle.withLock {
            let folder = try stickerDirectory()
            guard folder.lastPathComponent == identity else { throw IskraXFixtureClient.Failure.storage }
            try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            let hash = SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined()
            let entries = try FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: [])
            if entries.contains(where: { $0.deletingPathExtension().lastPathComponent.hasSuffix("-" + hash) }) { return }
            let time = UInt64(max(0, Date().timeIntervalSince1970 * 1000))
            let file = folder.appending(component: "\(time)-\(hash).png")
            #if os(iOS)
            try bytes.write(to: file, options: [.atomic, .completeFileProtection])
            #else
            try bytes.write(to: file, options: .atomic)
            #endif
        }
    }

    private func stickerDirectory() throws -> URL {
        guard id != 0, scope.state == nil else { throw IskraXFixtureClient.Failure.storage }
        return scope.accountDirectory.appending(component: "stickers", directoryHint: .isDirectory)
            .appending(component: try selectedWorkspaceIdentity(), directoryHint: .isDirectory)
    }

    func supportsVaultCapture() -> Bool {
        Self.lifecycle.withLock {
            id != 0 && scope.state == nil && library.symbol("iskra_x_vault_capture_open") != nil
        }
    }

    func openVaultCapture() throws -> UInt64 {
        try openWorkspace(.vault, sessions: Self.vaultSessions, sessionID: vaultSessionID)
    }

    func requestVaultCapture(_ body: Data, lease: UInt64, folder: URL? = nil) async throws -> Data {
        try await requestWorkspace(body, sessions: Self.vaultSessions, sessionID: vaultSessionID,
                                   closeOnCancellation: true, requiredHandle: lease, securityScopedURL: folder)
    }

    func closeVaultCapture(_ lease: UInt64) {
        Self.lifecycle.withLock {
            if Self.vaultSessions.get(vaultSessionID)?.handle == lease { Self.vaultSessions.close(vaultSessionID) }
        }
    }
    #endif

    private func openWorkspace(_ kind: WorkspaceKind, sessions: IskraXScopedSessions<WorkspaceSession>,
                               sessionID: UUID) throws -> UInt64 {
        try Task.checkCancellation()
        return try Self.lifecycle.withLock {
            let prefix = kind.symbolPrefix
            guard id != 0, scope.state == nil,
                  let open = library.symbol("\(prefix)_open"),
                  let request = library.symbol("\(prefix)_request"),
                  let free = library.symbol("\(prefix)_free"),
                  let close = library.symbol("\(prefix)_close"),
                  var master = try AppEnvironment.iskraXAccountKeychain.data(for: scope.keyName), master.count == 32 else {
                throw IskraXFixtureClient.Failure.storage
            }
            defer { master.resetBytes(in: 0..<master.count) }
            let identity = try selectedWorkspaceIdentity()
            let directory = scope.accountDirectory.appending(component: kind.folder, directoryHint: .isDirectory)
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                                     attributes: [.posixPermissions: 0o700])
            let location = switch kind {
            case .groups, .vault: directory.appending(component: "\(identity).sqlite3")
            case .attachments: directory.appending(component: identity, directoryHint: .isDirectory)
            }
            let storageKey = HKDF<SHA256>.deriveKey(inputKeyMaterial: SymmetricKey(data: master),
                                                    salt: Data(kind.keySalt.utf8),
                                                    info: Data(identity.utf8), outputByteCount: 32)
            sessions.close(sessionID)
            let handle = location.path.withCString { path in
                storageKey.withUnsafeBytes { key -> UInt64 in
                    let secret = key.bindMemory(to: UInt8.self).baseAddress!
                    if kind == .vault {
                        guard let group = Self.groupSessions.get(groupSessionID) else { return 0 }
                        return unsafeBitCast(open, to: OpenGroupCompanion.self)(id, group.handle, path, secret)
                    }
                    if kind == .attachments, let group = Self.groupSessions.get(groupSessionID),
                       let boundOpen = library.symbol("iskra_x_attachment_open_for_group") {
                        return unsafeBitCast(boundOpen, to: OpenGroupCompanion.self)(id, group.handle, path, secret)
                    }
                    return unsafeBitCast(open, to: OpenWorkspace.self)(id, path, secret)
                }
            }
            guard handle != 0 else { throw IskraXFixtureClient.Failure.storage }
            let session = WorkspaceSession(library: library, handle: handle,
                                           request: unsafeBitCast(request, to: IskraXLibrary.Request.self),
                                           free: unsafeBitCast(free, to: IskraXLibrary.Free.self),
                                           close: unsafeBitCast(close, to: IskraXLibrary.Close.self))
            sessions.add(sessionID, scope: scope.directory, session: session) { $0.close($0.handle) }
            return handle
        }
    }

    private func selectedWorkspaceIdentity() throws -> String {
        try Self.workspaceIdentity(accountRequest(Self.accountList))
    }

    private static let accountList = Data(#"{"command":"list"}"#.utf8)

    private static func workspaceIdentity(_ data: Data) throws -> String {
        struct Device: Decodable { let id: String; let local: Bool }
        struct Account: Decodable { let id: String; let active: Bool; let devices: [Device] }
        struct List: Decodable { let selected: String?; let accounts: [Account] }
        struct Reply: Decodable { let version: Int; let data: List? }

        let reply = try JSONDecoder().decode(Reply.self, from: data)
        guard reply.version == 1, let list = reply.data, let root = list.selected,
              let record = list.accounts.first(where: { $0.id == root && $0.active }),
              let device = record.devices.first(where: \.local)?.id,
              [root, device].allSatisfy({ value in
                  value.utf8.count == 64 && value.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
              }) else { throw IskraXFixtureClient.Failure.invalidResponse }
        return "\(root)-\(device)"
    }

    #if ISKRA_X_STANDALONE
    func reserveLibraryImport() throws -> IskraXMediaLease {
        try reservePrivateMedia(prefix: "Media-Pick")
    }

    func reserveVoiceCapture() throws -> IskraXMediaLease {
        try reservePrivateMedia(prefix: "Voice-Record")
    }

    private func reservePrivateMedia(prefix: String) throws -> IskraXMediaLease {
        try Task.checkCancellation()
        return try Self.lifecycle.withLock {
            guard id != 0, scope.state == nil else { throw IskraXFixtureClient.Failure.storage }
            let identity = try selectedWorkspaceIdentity()
            var directory = scope.accountDirectory.appending(component: "\(prefix)-\(UUID())", directoryHint: .isDirectory)
            var protection: [FileAttributeKey: Any] = [.posixPermissions: 0o700]
            #if os(iOS)
            protection[.protectionKey] = FileProtectionType.complete
            #endif
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false,
                                                    attributes: protection)
            var backup = URLResourceValues()
            backup.isExcludedFromBackup = true
            do { try directory.setResourceValues(backup) }
            catch { try? removeIfPresent(directory); throw error }
            return IskraXMediaLease(account: id, directory: directory) { [account = id, library, scope, directory] in
                try Self.lifecycle.withLock {
                    guard scope.state == nil, FileManager.default.fileExists(atPath: directory.path),
                          try Self.workspaceIdentity(Self.accountRequest(library, id: account, body: Self.accountList)) == identity else {
                        throw IskraXFixtureClient.Failure.storage
                    }
                }
            }
        }
    }

    func validateMediaLease(_ handoff: IskraXMediaLease, file: URL) throws {
        try Task.checkCancellation()
        guard id == handoff.account, file.deletingLastPathComponent() == handoff.directory else {
            throw IskraXFixtureClient.Failure.storage
        }
        try handoff.validate()
        let attributes = try file.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey])
        guard attributes.isRegularFile == true, attributes.isSymbolicLink != true else {
            throw IskraXFixtureClient.Failure.storage
        }
    }
    #endif

    public func requestGroupWorkspace(_ body: Data) async throws -> Data {
        try await requestWorkspace(body, sessions: Self.groupSessions, sessionID: groupSessionID)
    }

    public func requestAttachmentWorkspace(_ body: Data) async throws -> Data {
        try await requestWorkspace(body, sessions: Self.attachmentSessions, sessionID: attachmentSessionID,
                                   closeOnCancellation: true)
    }

    /// Materialize a verified editor result only while Rust prepares its encrypted copy.
    public func prepareEditedPhoto(_ photo: Data, room: String, operation: String) async throws
        -> (reply: Data, fileExtension: String) {
        try Task.checkCancellation()
        guard photo.count <= 80 * 1024 * 1024, let suffix = PhotoMetadata.cleanEditedExtension(photo) else {
            throw IskraXFixtureClient.Failure.invalidResponse
        }
        let folder = try Self.lifecycle.withLock {
            guard id != 0, scope.state == nil,
                  Self.attachmentSessions.get(attachmentSessionID) != nil else {
                throw IskraXFixtureClient.Failure.storage
            }
            let directory = scope.accountDirectory.appending(component: "Photo-Edit-\(UUID())",
                                                             directoryHint: .isDirectory)
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false,
                                                    attributes: [.posixPermissions: 0o700])
            return directory
        }
        defer { try? removeIfPresent(folder) }
        let file = folder.appending(component: "edited.\(suffix)")
        var attributes: [FileAttributeKey: Any] = [.posixPermissions: 0o600]
        #if os(iOS)
        attributes[.protectionKey] = FileProtectionType.complete
        #endif
        // The parent is unique. If emergency erasure removes it during the write,
        // this call cannot recreate the path, and the workspace request will fail.
        guard FileManager.default.createFile(atPath: file.path, contents: nil, attributes: attributes) else {
            throw IskraXFixtureClient.Failure.storage
        }
        let handle = try FileHandle(forWritingTo: file)
        defer { try? handle.close() }
        try handle.write(contentsOf: photo)
        try handle.close()
        let command = try JSONSerialization.data(withJSONObject: [
            "command": "prepare", "room": room, "operation": operation, "source": file.path
        ])
        let reply = try await requestAttachmentWorkspace(command)
        return (reply, suffix)
    }

    public func stageGroupAttachment(_ body: Data) async throws -> Data {
        try await requestWorkspace(body, sessions: Self.groupSessions, sessionID: groupSessionID,
                                   companion: .attachments)
    }

    public func restoreGroupAttachment(_ body: Data) async throws -> Data {
        try await requestWorkspace(body, sessions: Self.attachmentSessions, sessionID: attachmentSessionID,
                                   companion: .groups, closeOnCancellation: true)
    }

    private func requestWorkspace(_ body: Data, sessions: IskraXScopedSessions<WorkspaceSession>,
                                  sessionID: UUID, companion: WorkspaceKind? = nil,
                                  closeOnCancellation: Bool = false, requiredHandle: UInt64? = nil,
                                  securityScopedURL: URL? = nil) async throws -> Data {
        try Task.checkCancellation()
        let binding: (sessions: IskraXScopedSessions<WorkspaceSession>, id: UUID, field: String)? = switch companion {
        case .groups: (Self.groupSessions, groupSessionID, "group_handle")
        case .attachments: (Self.attachmentSessions, attachmentSessionID, "attachment_handle")
        case .vault, nil: nil
        }
        let (session, requestBody, companionHandle) = try Self.lifecycle.withLock {
            guard id != 0, scope.state == nil, let session = sessions.get(sessionID),
                  requiredHandle == nil || requiredHandle == session.handle else {
                throw IskraXFixtureClient.Failure.storage
            }
            guard let binding else { return (session, body, nil as UInt64?) }
            guard let companion = binding.sessions.get(binding.id),
                  var object = try JSONSerialization.jsonObject(with: body) as? [String: Any] else {
                throw IskraXFixtureClient.Failure.storage
            }
            object[binding.field] = companion.handle
            return (session, try JSONSerialization.data(withJSONObject: object), companion.handle)
        }
        // Keep the loaded ABI alive while Rust is working. Closing its session
        // cancels in-flight relay I/O without holding the app lifecycle lock.
        let pending = Task.detached {
            try Task.checkCancellation()
            let secured = securityScopedURL?.startAccessingSecurityScopedResource() == true
            defer { if secured { securityScopedURL?.stopAccessingSecurityScopedResource() } }
            return try withExtendedLifetime(session.library) {
                let output = requestBody.withUnsafeBytes { bytes in
                    session.request(session.handle, bytes.bindMemory(to: UInt8.self).baseAddress, bytes.count)
                }
                guard let output else { throw IskraXFixtureClient.Failure.invalidResponse }
                defer { session.free(output) }
                return Data(bytes: output, count: strlen(output))
            }
        }
        let response = try await withTaskCancellationHandler {
            try await pending.value
        } onCancel: {
            pending.cancel()
            if closeOnCancellation {
                Self.lifecycle.withLock {
                    if sessions.get(sessionID)?.handle == session.handle { sessions.close(sessionID) }
                }
            }
        }
        try Task.checkCancellation()
        return try Self.lifecycle.withLock {
            guard id != 0, scope.state == nil,
                  sessions.get(sessionID)?.handle == session.handle else {
                throw IskraXFixtureClient.Failure.storage
            }
            if let binding, binding.sessions.get(binding.id)?.handle != companionHandle {
                throw IskraXFixtureClient.Failure.storage
            }
            return response
        }
    }

    public func closeGroupWorkspace() {
        Self.lifecycle.withLock {
            Self.vaultSessions.close(vaultSessionID)
            Self.groupSessions.close(groupSessionID)
        }
    }

    public func closeAttachmentWorkspace() {
        Self.lifecycle.withLock { Self.attachmentSessions.close(attachmentSessionID) }
    }

    public func removeProbeData(_ probeID: UUID) throws {
        try Self.lifecycle.withLock {
            guard id == 0, scope.probeID == probeID else { throw IskraXFixtureClient.Failure.storage }
            try AppEnvironment.iskraXAccountKeychain.removeItem(for: scope.keyName)
            try AppEnvironment.iskraXAccountKeychain.removeItem(for: scope.pinKey)
            try removeErasureLocations()
            try removeIfPresent(scope.marker)
        }
    }

    #if DEBUG
    public func erasureProbeState(_ probeID: UUID) throws -> (locations: [URL], marker: URL, hasKey: Bool, hasPIN: Bool) {
        try Self.lifecycle.withLock {
            guard scope.probeID == probeID else { throw IskraXFixtureClient.Failure.storage }
            let keychain = AppEnvironment.iskraXAccountKeychain
            return (scope.erasureLocations, scope.marker, try keychain.data(for: scope.keyName) != nil,
                    try keychain.data(for: scope.pinKey) != nil)
        }
    }
    #endif

    /// Scope is every Iskra X account under the local storage key. The account
    /// marker is outside the database, so an interrupted erasure cannot open it.
    public func emergencyLock() throws {
        try Self.lifecycle.withLock {
            guard id != 0 || scope.state != nil else { throw IskraXFixtureClient.Failure.storage }
            try scope.write(.erasing)
            try completeErasure()
        }
    }

    public func isEmergencyLocked() -> Bool {
        Self.lifecycle.withLock { scope.state != nil }
    }

    public func hasEmergencyPIN() throws -> Bool {
        try Self.lifecycle.withLock {
            guard scope.state == nil else { return false }
            return try AppEnvironment.iskraXAccountKeychain.data(for: scope.pinKey)?.count == 48
        }
    }

    public func configureEmergencyPIN(_ pin: String?) throws {
        try Self.lifecycle.withLock {
            guard id != 0, scope.state == nil else { throw IskraXFixtureClient.Failure.storage }
            let keychain = AppEnvironment.iskraXAccountKeychain
            guard let pin else {
                try keychain.removeItem(for: scope.pinKey)
                return
            }
            var stored = Data(count: 48)
            defer { stored.resetBytes(in: 0..<stored.count) }
            let randomStatus = stored.withUnsafeMutableBytes { bytes in
                SecRandomCopyBytes(kSecRandomDefault, 16, bytes.baseAddress!)
            }
            guard randomStatus == errSecSuccess, validPIN(pin, stored: &stored, verify: false) else {
                throw IskraXFixtureClient.Failure.invalidKey
            }
            try keychain.set(stored, for: scope.pinKey)
        }
    }

    public func submitEmergencyPIN(_ pin: String) throws -> Bool {
        try Self.lifecycle.withLock {
            guard scope.state == nil,
                  var stored = try AppEnvironment.iskraXAccountKeychain.data(for: scope.pinKey),
                  stored.count == 48 else { return false }
            defer { stored.resetBytes(in: 0..<stored.count) }
            guard validPIN(pin, stored: &stored, verify: true) else { return false }
            try scope.write(.erasing)
            try completeErasure()
            return true
        }
    }

    private func validPIN(_ pin: String, stored: inout Data, verify: Bool) -> Bool {
        guard let function = library.emergencyPIN else { return false }
        var input = Data(pin.utf8)
        defer { input.resetBytes(in: 0..<input.count) }
        return input.withUnsafeBytes { passcode in
            stored.withUnsafeMutableBytes { record in
                let base = record.bindMemory(to: UInt8.self).baseAddress!
                return function(passcode.bindMemory(to: UInt8.self).baseAddress, passcode.count,
                                UnsafePointer(base), base.advanced(by: 16), verify ? 1 : 0) != 0
            }
        }
    }

    private func completeErasure() throws {
        Self.classicSessions.close(scope: scope.directory)
        Self.vaultSessions.close(scope: scope.directory)
        Self.groupSessions.close(scope: scope.directory)
        Self.attachmentSessions.close(scope: scope.directory)
        guard let invalidate = library.invalidate, invalidate() != 0 else {
            throw IskraXFixtureClient.Failure.storage
        }
        id = 0
        let keychain = AppEnvironment.iskraXAccountKeychain
        let keyRemoval = Result { try keychain.removeItem(for: scope.keyName) }
        let pinRemoval = Result { try keychain.removeItem(for: scope.pinKey) }
        #if ISKRA_X_STANDALONE
        if scope.probeID == nil {
            Self.mediaScopeChanged()
            Self.removeNotificationsForEmergencyLock()
            Self.resetStandalonePreferences()
        }
        #endif
        // Attempt both erasures even if the Keychain is temporarily unavailable.
        // Keep the marker in .erasing if any step failed so startup can resume.
        try removeErasureLocations()
        try keyRemoval.get()
        try pinRemoval.get()
        try removeIfPresent(scope.marker)
        #if ISKRA_X_STANDALONE
        if scope.probeID == nil { Self.notifyLocalDataReset() }
        #endif
    }

    private func removeUninstalledAccountKeys() throws {
        #if ISKRA_X_STANDALONE
        guard scope.probeID == nil else { return }
        do {
            _ = try FileManager.default.attributesOfItem(atPath: scope.accountDirectory.path)
        } catch let error as CocoaError where error.code == .fileNoSuchFile || error.code == .fileReadNoSuchFile {
            // An uninstall can leave Keychain items behind. Only remove them when
            // the entire account directory is missing, never on a storage-access error.
            let keychain = AppEnvironment.iskraXAccountKeychain
            try keychain.removeItem(for: scope.keyName)
            try keychain.removeItem(for: scope.pinKey)
        }
        #endif
    }

    #if ISKRA_X_STANDALONE
    static let localDataReset = Notification.Name("IskraX.localDataReset")

    private static func notifyLocalDataReset() {
        Task { @MainActor in NotificationCenter.default.post(name: localDataReset, object: nil) }
    }

    private static func resetStandalonePreferences() {
        guard let domain = Bundle.main.bundleIdentifier else { return }
        UserDefaults.standard.removePersistentDomain(forName: domain)
        URLCache.shared.removeAllCachedResponses()
    }

    static func removeNotificationsForEmergencyLock() {
        let notifications = UNUserNotificationCenter.current()
        notifications.removeAllPendingNotificationRequests()
        notifications.removeAllDeliveredNotifications()
    }
    #endif

    private func removeErasureLocations() throws {
        var firstFailure: Error?
        for location in scope.erasureLocations {
            do {
                try removeIfPresent(location)
            } catch {
                firstFailure = firstFailure ?? error
            }
        }
        if let firstFailure { throw firstFailure }
    }

    private func removeIfPresent(_ location: URL) throws {
        do {
            try FileManager.default.removeItem(at: location)
        } catch let error as CocoaError where error.code == .fileNoSuchFile || error.code == .fileReadNoSuchFile {
            // A completed removal is safe to repeat and this also removes dangling
            // symlinks, which fileExists(atPath:) reports as absent.
        }
    }

    deinit {
        let account = id
        Self.lifecycle.withLock {
            Self.classicSessions.close(classicSessionID)
            Self.vaultSessions.close(vaultSessionID)
            Self.groupSessions.close(groupSessionID)
            Self.attachmentSessions.close(attachmentSessionID)
            if account != 0 { library.close(account) }
        }
    }
}
#endif
