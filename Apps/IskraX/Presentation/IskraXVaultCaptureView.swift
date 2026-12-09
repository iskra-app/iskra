#if ISKRA_X_STANDALONE
import Foundation
import SwiftUI
import UniformTypeIdentifiers

enum IskraXVaultCaptureWire {
    struct Head: Codable, Equatable {
        let revision: UInt64
        let hash: String

        var valid: Bool {
            revision > 0 && hash.utf8.count == 64 && hash.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
        }
    }

    struct Pending: Decodable, Equatable {
        let room: String
        let head: Head?
        let cursor: String
    }

    struct State: Decodable {
        let head: Head?
        let pending: Pending?
        let complete: Bool?
        let webdav: Bool?
    }

    enum Failure: Error {
        case invalid, rejected, fileExists
    }

    private struct Reply<Body: Decodable>: Decodable {
        let version: Int
        let data: Body?
        let error: String?
    }

    static func send(_ command: String, lease: UInt64, to account: IskraXAccountClient,
                     room: String? = nil, expected: Head? = nil, cursor: String? = nil,
                     folder: URL? = nil) async throws -> State {
        var request: [String: Any] = ["command": command]
        if command != "status" {
            if let expected { request["expected"] = ["revision": expected.revision, "hash": expected.hash] }
            else { request["expected"] = NSNull() }
        }
        if let room { request["room"] = room }
        if let cursor { request["cursor"] = cursor }
        if let folder, let expected {
            request["destination"] = folder.appending(component: filename(expected)).path
        }
        let bytes = try JSONSerialization.data(withJSONObject: request)
        let response = try await account.requestVaultCapture(bytes, lease: lease, folder: folder)
        let reply = try JSONDecoder().decode(Reply<State>.self, from: response)
        guard reply.version == 1 else { throw Failure.invalid }
        if let error = reply.error { throw error == "file_exists" ? Failure.fileExists : Failure.rejected }
        guard let state = reply.data, state.head?.valid != false else { throw Failure.invalid }
        if command == "export" {
            guard state.head == expected, state.head != nil else { throw Failure.invalid }
        } else {
            guard state.complete == (state.pending == nil) else { throw Failure.invalid }
            if let pending = state.pending {
                guard pending.head == state.head, !pending.room.isEmpty, !pending.cursor.isEmpty else { throw Failure.invalid }
            }
        }
        return state
    }

    static func synchronize(_ mirror: IskraXVaultMirrorConfiguration, head: Head, lease: UInt64,
                            to account: IskraXAccountClient) async throws {
        struct Request: Encodable {
            let command = "sync_webdav"
            let expected: Head
            let mirror: IskraXVaultMirrorConfiguration
        }
        struct Report: Decodable {
            let head: Head
            let confirmed: Int
            let remaining: Int
            let complete: Bool
        }

        var input = try JSONEncoder().encode(Request(expected: head, mirror: mirror))
        defer { input.resetBytes(in: input.startIndex..<input.endIndex) }
        var previousRemaining: Int?
        repeat {
            try Task.checkCancellation()
            let response = try await account.requestVaultCapture(input, lease: lease)
            let reply = try JSONDecoder().decode(Reply<Report>.self, from: response)
            guard reply.version == 1, reply.error == nil, let report = reply.data, report.head == head,
                  report.confirmed >= 0, report.remaining >= 0, report.complete == (report.remaining == 0) else {
                throw Failure.rejected
            }
            if report.complete { return }
            guard report.confirmed > 0, previousRemaining.map({ report.remaining < $0 }) ?? true else {
                throw Failure.invalid
            }
            previousRemaining = report.remaining
        } while true
    }

    static func filename(_ head: Head) -> String { "Iskra-X-\(head.revision).iskravault" }
}

struct IskraXVaultCaptureView: View {
    private typealias Wire = IskraXVaultCaptureWire

    let account: IskraXAccountClient
    let room: String

    @Environment(\.scenePhase) private var phase
    @Environment(\.appLock) private var appLock
    @State private var state: Wire.State?
    @State private var lease: UInt64?
    @State private var work: Task<Void, Never>?
    @State private var confirmingDiscard = false
    @State private var importing = false
    @State private var error: String.LocalizationValue?
    @State private var exported: Wire.Head?
    @State private var mirrored: Wire.Head?
    @State private var showingMirror = false
    @State private var mirrorTransport: IskraXGroupWire.Transport?
    @State private var invalidated = false

    private var usable: Bool {
        !invalidated && phase != .background && appLock?.isLocked != true && !IskraXEmergencyPresentation.shared.erasingLocalData
    }

    var body: some View {
        Form {
            Section {
                if let state {
                    if state.pending?.room == nil || state.pending?.room == room {
                        Button(label(state.pending == nil ? "Collect chat history" : "Continue collecting history"), action: collect)
                            .disabled(work != nil)
                    }
                    if state.pending != nil {
                        if state.pending?.room != room { Text(label("An unfinished copy belongs to another chat.")) }
                        Button(label("Discard unfinished copy"), role: .destructive) { confirmingDiscard = true }
                            .disabled(work != nil)
                    }
                    if let head = state.head, state.complete == true {
                        Button(label("Save encrypted Vault file")) { importing = true }
                            .disabled(work != nil)
                        if exported == head { Text(Wire.filename(head)).font(.caption).foregroundStyle(.secondary) }
                        if state.webdav == true {
                            Button(label("Sync WebDAV mirror"), action: configureMirror)
                                .disabled(work != nil)
                            if mirrored == head {
                                Text(label("WebDAV mirror is up to date")).font(.caption).foregroundStyle(.secondary)
                            }
                        }
                        Text(label("Save this checkpoint separately from the archive."))
                        LabeledContent {
                            Text(head.revision, format: .number.grouping(.never))
                        } label: { Text(label("Revision")) }
                        LabeledContent {
                            Text(head.hash).font(.caption.monospaced()).textSelection(.enabled)
                        } label: { Text(label("Checkpoint hash")) }
                        Button(label("Copy checkpoint")) { copy(head) }
                    }
                } else if error != nil {
                    Button(String(app: Strings.Room.tryAgain)) { start(refresh) }
                        .disabled(work != nil)
                }
                if work != nil || (state == nil && error == nil && usable) { ProgressView() }
                if let error { Text(label(error)).foregroundStyle(.secondary) }
            } footer: {
                Text(label("Collect the verified text from this chat into your Vault. The encrypted file contains all chats already collected in this Vault. To open it, use your Recovery Kit and the separately saved checkpoint."))
            }
        }
        .formStyle(.groupedRows)
        .navigationTitle(label("Encrypted history archive"))
        .privacySensitive()
        .disabled(!usable)
        .task(id: usable) {
            if usable { await refresh() }
            else { stop() }
        }
        .onDisappear(perform: stop)
        .onReceive(NotificationCenter.default.publisher(for: IskraXAccountClient.mediaScopeChange)) { _ in
            invalidated = true
            stop()
        }
        .sheet(isPresented: $showingMirror, onDismiss: { start(refresh) }) {
            if let transport = mirrorTransport, let head = state?.head, state?.complete == true {
                IskraXVaultMirrorForm(actionTitle: "Sync WebDAV mirror", inheritedTransport: transport) { mirror, _ in
                    guard let lease, usable, state?.head == head else { throw Wire.Failure.invalid }
                    try await Wire.synchronize(mirror, head: head, lease: lease, to: account)
                    try Task.checkCancellation()
                    guard usable, self.lease == lease, state?.head == head else { throw Wire.Failure.invalid }
                    mirrored = head
                }
            }
        }
        .fileImporter(isPresented: $importing, allowedContentTypes: [.folder]) { result in
            guard let folder = try? result.get(), let head = state?.head, state?.complete == true else { return }
            start {
                guard let lease else { throw Wire.Failure.invalid }
                let reply = try await Wire.send("export", lease: lease, to: account, expected: head, folder: folder)
                try Task.checkCancellation()
                guard usable else { return }
                exported = reply.head
            }
        }
        .confirmationDialog(label("Discard unfinished copy?"), isPresented: $confirmingDiscard) {
            Button(label("Discard unfinished copy"), role: .destructive, action: discard)
            Button(String(app: Strings.Folders.cancel), role: .cancel) {}
        } message: {
            Text(label("Your last completed archive will remain available."))
        }
    }

    private func label(_ key: String.LocalizationValue) -> LocalizedStringResource {
        LocalizedStringResource(key, table: "IskraXVaultCapture", bundle: .atURL(Bundle.main.bundleURL))
    }

    private func refresh() async {
        do {
            let current = try await account.openVaultCapture()
            guard !Task.isCancelled, usable else { await account.closeVaultCapture(current); return }
            lease = current
            let result = try await Wire.send("status", lease: current, to: account)
            try Task.checkCancellation()
            if usable, lease == current { state = result }
        } catch is CancellationError {
        } catch { if usable { self.error = "Could not open the local Vault." } }
    }

    private func collect() {
        start {
            guard let lease, var current = state else { throw Wire.Failure.invalid }
            repeat {
                try Task.checkCancellation()
                guard usable, current.pending?.room == nil || current.pending?.room == room else { return }
                let next = try await Wire.send("step", lease: lease, to: account, room: room, expected: current.head)
                try Task.checkCancellation()
                guard usable else { return }
                if let pending = next.pending, pending == current.pending { throw Wire.Failure.invalid }
                current = next
                state = next
            } while current.pending != nil
        }
    }

    private func discard() {
        start {
            guard let lease, let pending = state?.pending else { throw Wire.Failure.invalid }
            let next = try await Wire.send("discard", lease: lease, to: account, room: pending.room,
                                           expected: pending.head, cursor: pending.cursor)
            try Task.checkCancellation()
            if usable { state = next }
        }
    }

    private func configureMirror() {
        start {
            let settings = try await IskraXGroupWire.send(.init(command: "delivery_settings"), via: account)
            guard usable, let transport = settings.transport else { throw Wire.Failure.invalid }
            mirrored = nil
            mirrorTransport = transport
            showingMirror = true
        }
    }

    private func start(_ operation: @escaping @MainActor () async throws -> Void) {
        guard usable, work == nil else { return }
        error = nil
        work = Task {
            defer { if !Task.isCancelled { work = nil } }
            do { try await operation() }
            catch is CancellationError {}
            catch Wire.Failure.fileExists { error = "This folder already contains a Vault file with that revision." }
            catch {
                if usable { self.error = "Could not save this archive. Check the Vault and try again." }
            }
        }
    }

    private func stop() {
        work?.cancel()
        work = nil
        if let lease { Task { await account.closeVaultCapture(lease) } }
        lease = nil
        state = nil
        exported = nil
        mirrored = nil
        showingMirror = false
        mirrorTransport = nil
        error = nil
    }

    private func copy(_ head: Wire.Head) {
        let value = "\(head.revision)\n\(head.hash)"
        #if os(macOS)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(value, forType: .string)
        #else
        UIPasteboard.general.setItems([[UTType.utf8PlainText.identifier: value]], options: [.localOnly: true])
        #endif
    }
}
#endif
