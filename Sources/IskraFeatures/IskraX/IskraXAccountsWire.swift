#if DEBUG || ISKRA_X_STANDALONE
import Foundation
#if !ISKRA_X_STANDALONE
import IskraCore
#endif
import IskraDesign
import SwiftUI
import UniformTypeIdentifiers
#if os(iOS)
import AVFoundation
#endif

enum IskraXAccountsWire {
    enum Failure: Error, Equatable {
        case invalid
        case refused(String)
    }

    static let maxFileSize = 8 * 1024 * 1024

    struct VaultPreview: Decodable {
        struct Message: Decodable, Identifiable {
            let id: String
            let text: String
            let truncated: Bool
        }

        let messages: [Message]
        let total: Int
        let missing: Int
    }

    private struct VaultReply: Decodable {
        let version: Int
        let data: VaultPreview?
        let error: String?
    }

    static func decodeVaultPreview(_ raw: inout Data) throws -> VaultPreview {
        defer { raw.resetBytes(in: 0..<raw.count) }
        let reply = try JSONDecoder().decode(VaultReply.self, from: raw)
        guard reply.version == 1 else { throw Failure.invalid }
        if let error = reply.error { throw Failure.refused(error) }
        guard let data = reply.data else { throw Failure.invalid }
        return data
    }

    static func decodeVaultExport(_ raw: Data) throws -> String {
        let reply = try object(in: raw)
        guard reply["version"] as? Int == 1 else { throw Failure.invalid }
        if let error = reply["error"] as? String { throw Failure.refused(error) }
        guard let fields = reply["data"] as? [String: Any], let filename = fields["filename"] as? String else {
            throw Failure.invalid
        }
        return filename
    }

    /// Only serializable bytes cross to the SDK actor. Keep JSON dictionaries on the caller's actor.
    @MainActor
    static func send(_ command: String, to client: IskraXAccountClient,
                     fields: [String: Any] = [:]) async throws -> [String: Any] {
        var object = fields
        object["command"] = command
        var request = try JSONSerialization.data(withJSONObject: object)
        defer { request.resetBytes(in: 0..<request.count) }
        var response = try await client.request(request)
        defer { response.resetBytes(in: 0..<response.count) }
        guard let reply = try JSONSerialization.jsonObject(with: response) as? [String: Any],
              reply["version"] as? Int == 1 else { throw Failure.invalid }
        if let error = reply["error"] as? String { throw Failure.refused(error) }
        guard let fields = reply["data"] as? [String: Any] else { throw Failure.invalid }
        return fields
    }

    static func object(in data: Data) throws -> [String: Any] {
        guard let result = try JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            throw Failure.invalid
        }
        return result
    }

    static func read(_ url: URL, maxSize: Int = maxFileSize) throws -> Data {
        let secured = url.startAccessingSecurityScopedResource()
        defer { if secured { url.stopAccessingSecurityScopedResource() } }
        let file = try FileHandle(forReadingFrom: url)
        defer { try? file.close() }
        let data = try file.read(upToCount: maxSize + 1) ?? Data()
        guard !data.isEmpty, data.count <= maxSize else { throw Failure.invalid }
        return data
    }

    static func bytes(_ fields: [String: Any], key: String) throws -> Data {
        guard let text = fields[key] as? String, let data = Data(base64Encoded: text) else {
            throw Failure.invalid
        }
        return data
    }
}

#if os(iOS)
struct IskraXCodeScanner: View {
    let accept: (String) -> Bool
    @State private var allowed: Bool?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            VStack(spacing: Theme.Spacing.generous) {
                if allowed == true {
                    CameraScanner { code in
                        if accept(code) { dismiss() }
                    }
                    .aspectRatio(1, contentMode: .fit)
                    .clipShape(RoundedRectangle(cornerRadius: Theme.Radius.card))
                } else if allowed == false {
                    Text(Strings.QR.noCamera)
                } else {
                    ProgressView()
                }
            }
            .padding(Theme.Spacing.roomy)
            .navigationTitle(Text(Strings.QR.scan))
            .toolbarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(role: .cancel) { dismiss() } label: { Text(Strings.Recovery.close) }
                }
            }
        }
        .task {
            guard AVCaptureDevice.default(for: .video) != nil else {
                allowed = false
                return
            }
            switch AVCaptureDevice.authorizationStatus(for: .video) {
            case .authorized: allowed = true
            case .notDetermined: allowed = await AVCaptureDevice.requestAccess(for: .video)
            default: allowed = false
            }
        }
    }
}
#endif

struct IskraXAccountsDocument: FileDocument {
    static var readableContentTypes: [UTType] { [.data] }
    let data: Data

    init(data: Data) { self.data = data }

    init(configuration: ReadConfiguration) throws {
        guard let data = configuration.file.regularFileContents,
              data.count <= IskraXAccountsWire.maxFileSize else {
            throw IskraXAccountsWire.Failure.invalid
        }
        self.data = data
    }

    func fileWrapper(configuration: WriteConfiguration) throws -> FileWrapper {
        FileWrapper(regularFileWithContents: data)
    }
}

#if DEBUG
extension IskraXAccountsWire {
    /// A signed-app smoke test uses a new account store and rereads a saved file, like the UI.
    @MainActor
    static func probe() async throws {
        let client = try IskraXAccountClient()
        let probeID = UUID()
        let folder = FileManager.default.temporaryDirectory.appending(component: "Iskra-X-\(probeID)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false,
                                                 attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: folder) }
        let file = folder.appending(component: "recovery.iskra")
        try await client.open(probeID: probeID)
        do {
            let empty = try await send("list", to: client)
            guard empty["selected"] is NSNull else { throw Failure.invalid }
            do {
                _ = try await send("register", to: client, fields: [
                    "name": "Account probe", "device": "Probe device", "password": "short"
                ])
                throw Failure.invalid
            } catch Failure.refused("invalid_request") {
                // A password below the SDK limit must leave the store ready for a second attempt.
            }
            let password = "Synthetic recovery fixture"
            let exported = try await send("register", to: client, fields: [
                "name": "Account probe", "device": "Probe device", "password": password
            ])
            guard let key = exported["recovery_key"] as? String else { throw Failure.invalid }
            try bytes(exported, key: "file").write(to: file, options: [.atomic])
            let before = try await send("list", to: client)
            guard before["selected"] is NSNull else { throw Failure.invalid }
            let reread = try read(file).base64EncodedString()
            let active = try await send("confirm_export", to: client, fields: [
                "file": reread, "password": password, "recovery_key": key
            ])
            guard let id = active["selected"] as? String else { throw Failure.invalid }
            await client.close()
            try await client.open(probeID: probeID)
            let after = try await send("list", to: client)
            guard after["selected"] as? String == id else { throw Failure.invalid }
            let recovery = try await send("open_recovery", to: client, fields: [
                "file": reread, "password": password, "recovery_key": key
            ])
            guard recovery["access"] as? String == "archive_only",
                  recovery["freshness_request"] is NSNull else { throw Failure.invalid }
            await client.close()
            try await client.removeProbeData(probeID)
        } catch {
            await client.close()
            try? await client.removeProbeData(probeID)
            throw error
        }
    }

    /// The client uses a dedicated test key, database and marker for this UUID.
    @MainActor
    static func probeEmergency() async throws {
        let client = try IskraXAccountClient()
        let probeID = UUID()
        try await client.open(probeID: probeID)
        do {
            let empty = try await send("list", to: client)
            guard empty["selected"] is NSNull,
                  (empty["accounts"] as? [[String: Any]])?.isEmpty == true,
                  !(await client.isEmergencyLocked()),
                  try await !client.hasEmergencyPIN() else { throw Failure.invalid }
            let password = "Synthetic emergency fixture"
            let register: [String: Any] = [
                "name": "Emergency probe", "device": "Probe device", "password": password
            ]
            let exported = try await send("register", to: client, fields: register)
            guard let file = exported["file"] as? String,
                  let key = exported["recovery_key"] as? String else { throw Failure.invalid }
            let active = try await send("confirm_export", to: client, fields: [
                "file": file, "password": password, "recovery_key": key
            ])
            guard let id = active["selected"] as? String else { throw Failure.invalid }

            try await client.configureEmergencyPIN("419673")
            let manager = FileManager.default
            let storage = try await client.erasureProbeState(probeID)
            guard let accounts = storage.locations.first, storage.hasKey, storage.hasPIN,
                  manager.fileExists(atPath: accounts.appending(component: "accounts.sqlite3").path)
            else { throw Failure.invalid }
            let retained = manager.temporaryDirectory.appending(component: "Iskra-X-Retained-\(probeID)")
            let link = accounts.appending(component: "attachment-link")
            let marker = Data("Synthetic attachment and recovery cache".utf8)
            try marker.write(to: retained)
            defer { try? manager.removeItem(at: retained) }
            try manager.createSymbolicLink(at: link, withDestinationURL: retained)
            for location in storage.locations.dropFirst() {
                try manager.createDirectory(at: location, withIntermediateDirectories: true)
                try marker.write(to: location.appending(component: "sample"))
            }
            guard try await client.hasEmergencyPIN(),
                  try await !client.submitEmergencyPIN("000000"),
                  storage.locations.allSatisfy({ manager.fileExists(atPath: $0.path) })
            else { throw Failure.invalid }
            let before = try await send("list", to: client)
            guard before["selected"] as? String == id,
                  !(await client.isEmergencyLocked()),
                  try await client.submitEmergencyPIN("419673"),
                  !(await client.isEmergencyLocked()) else { throw Failure.invalid }
            let erased = try await client.erasureProbeState(probeID)
            guard !erased.hasKey, !erased.hasPIN,
                  !manager.fileExists(atPath: erased.marker.path),
                  erased.locations.allSatisfy({ !manager.fileExists(atPath: $0.path) }),
                  try Data(contentsOf: retained) == marker else { throw Failure.invalid }

            await client.close()
            try await client.open(probeID: probeID)
            let after = try await send("list", to: client)
            guard after["selected"] is NSNull,
                  (after["accounts"] as? [[String: Any]])?.isEmpty == true,
                  after["pending_export"] is NSNull,
                  !(await client.isEmergencyLocked()),
                  try await !client.hasEmergencyPIN() else { throw Failure.invalid }

            let archive = try await send("open_recovery", to: client, fields: [
                "file": file, "password": password, "recovery_key": key
            ])
            guard archive["access"] as? String == "archive_only",
                  archive["freshness_request"] is NSNull else { throw Failure.invalid }
            _ = try await send("close_recovery", to: client)
            let fresh = try await send("register", to: client, fields: [
                "name": "New account after reset", "device": "Probe device", "password": password
            ])
            guard let freshFile = fresh["file"] as? String,
                  let freshKey = fresh["recovery_key"] as? String else { throw Failure.invalid }
            let activated = try await send("confirm_export", to: client, fields: [
                "file": freshFile, "password": password, "recovery_key": freshKey
            ])
            guard let freshID = activated["selected"] as? String, freshID != id else { throw Failure.invalid }
            await client.close()
            // Simulate the app stopping immediately after recording the intent to erase.
            try Data([1]).write(to: erased.marker, options: .atomic)
            try await client.open(probeID: probeID)
            let resumed = try await send("list", to: client)
            guard resumed["selected"] is NSNull,
                  (resumed["accounts"] as? [[String: Any]])?.isEmpty == true,
                  !manager.fileExists(atPath: erased.marker.path) else { throw Failure.invalid }
            await client.close()
            // Previous versions left an explicit recovery-only marker after erasing.
            try Data([2]).write(to: erased.marker, options: .atomic)
            try await client.open(probeID: probeID)
            guard !(await client.isEmergencyLocked()),
                  !manager.fileExists(atPath: erased.marker.path) else { throw Failure.invalid }
            await client.close()
            try await client.removeProbeData(probeID)
        } catch {
            await client.close()
            try? await client.removeProbeData(probeID)
            throw error
        }
    }
}
#endif
#endif
