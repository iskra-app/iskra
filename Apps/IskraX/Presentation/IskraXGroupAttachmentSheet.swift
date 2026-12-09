#if ISKRA_X_STANDALONE
import Foundation
import IskraDesign
import SwiftUI
import UniformTypeIdentifiers

enum IskraXGroupAttachmentStrings {
    static func label(_ key: String.LocalizationValue) -> LocalizedStringResource {
        LocalizedStringResource(key, table: "IskraXAttachments", bundle: .atURL(Bundle.main.bundleURL))
    }
}

struct IskraXGroupAttachmentSheet: View {
    enum Mode: Identifiable {
        case send(String?)
        case download(String, IskraXGroupWire.Attachment)

        var id: String {
            switch self {
            case .send: "send"
            case .download(let id, _): id
            }
        }
    }

    private struct Route: Codable, Equatable {
        enum Upload: String, Codable, CaseIterable {
            case bud02, bud13
            var title: String { self == .bud13 ? "BUD-13" : "BUD-02" }
        }

        var origin = ""
        var address = ""
        var certificate = ""
        var upload = Upload.bud02

        var configured: Bool { !origin.isEmpty && !address.isEmpty && !certificate.isEmpty }
    }

    private struct Reply: Decodable {
        struct Payload: Decodable {
            let path: String?
            let bytes: Int64?
            let ready: Bool?
        }
        let version: Int
        let data: Payload?
        let error: String?
    }

    private enum Input { case file, certificate }

    let account: IskraXAccountClient
    let room: String
    let mode: Mode
    let didStage: ([IskraXGroupWire.Line]) -> Void

    @Environment(\.dismiss) private var dismiss
    @AppStorage("iskra-x.blossom-route.v1") private var savedRoute = Data()
    @State private var route = Route()
    @State private var source: URL?
    @State private var operation: String?
    @State private var nonce: String?
    @State private var input = Input.file
    @State private var importing = false
    @State private var failed = false
    @State private var task: Task<Void, Never>?
    @State private var savedFile: URL?
    @State private var showRoute = false

    var body: some View {
        NavigationStack {
            Form {
                switch mode {
                case .send:
                    Button { pick(.file) } label: {
                        if let source {
                            Label(source.lastPathComponent, systemImage: "doc")
                        } else {
                            Text(IskraXGroupAttachmentStrings.label("Choose a file"))
                        }
                    }
                    .disabled(task != nil || operation != nil)
                case .download(_, let file):
                    LabeledContent(file.filename,
                                   value: ByteCountFormatter.string(fromByteCount: file.bytes, countStyle: .file))
                }

                DisclosureGroup(isExpanded: $showRoute) {
                    TextField("https://", text: $route.origin).autocorrectionDisabled()
                    TextField(String(localized: IskraXGroupAttachmentStrings.label("Server socket address")), text: $route.address)
                        .autocorrectionDisabled()
                    Button { pick(.certificate) } label: {
                        Text(IskraXGroupAttachmentStrings.label(route.certificate.isEmpty
                             ? "Choose trusted DER certificate" : "Replace trusted DER certificate"))
                    }
                    Picker(String(localized: IskraXGroupAttachmentStrings.label("Blossom upload mode")), selection: $route.upload) {
                        ForEach(Route.Upload.allCases, id: \.self) { Text($0.title).tag($0) }
                    }
                } label: {
                    Text(IskraXGroupAttachmentStrings.label("Blossom connection"))
                }
                .disabled(task != nil)

                if let savedFile {
                    ShareLink(item: savedFile) { Text(IskraXGroupAttachmentStrings.label("Share verified file")) }
                } else {
                    Button { start() } label: {
                        Text(IskraXGroupAttachmentStrings.label(primary))
                    }
                    .disabled(task != nil || !mayStart)
                }
                if task != nil { ProgressView() }
                if failed {
                    Text(IskraXGroupAttachmentStrings.label("Could not transfer the file. Check the Blossom connection and retry."))
                        .foregroundStyle(.secondary)
                }
            }
            .navigationTitle(Text(IskraXGroupAttachmentStrings.label(title)))
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(String(app: Strings.Folders.cancel)) { dismiss() }
                }
            }
        }
        .task {
            if let stored = try? JSONDecoder().decode(Route.self, from: savedRoute) { route = stored }
            showRoute = !route.configured
        }
        .fileImporter(isPresented: $importing, allowedContentTypes: input == .file ? [.item] : [.data]) { result in
            loadInput(result)
        }
        .onDisappear { task?.cancel() }
    }

    private var title: String.LocalizationValue {
        switch mode {
        case .send: "Attach file"
        case .download: "Download attachment"
        }
    }

    private var primary: String.LocalizationValue {
        switch mode {
        case .send: "Encrypt and queue file"
        case .download: "Verify and open file"
        }
    }

    private var mayStart: Bool {
        switch mode {
        case .send: source != nil && route.configured
        case .download: true
        }
    }

    private func pick(_ input: Input) {
        self.input = input
        importing = true
    }

    private func loadInput(_ result: Result<URL, Error>) {
        do {
            let file = try result.get()
            switch input {
            case .file:
                source = file
            case .certificate:
                let scoped = file.startAccessingSecurityScopedResource()
                defer { if scoped { file.stopAccessingSecurityScopedResource() } }
                let stream = try FileHandle(forReadingFrom: file)
                defer { try? stream.close() }
                guard let bytes = try stream.read(upToCount: 16_501), !bytes.isEmpty, bytes.count <= 16_500 else {
                    throw IskraXGroupWire.Failure.invalid
                }
                route.certificate = bytes.base64EncodedString()
            }
            failed = false
        } catch { failed = true }
    }

    private func start() {
        guard mayStart, task == nil else { return }
        failed = false
        task = Task {
            var sent: [IskraXGroupWire.Line]?
            do {
                try await account.openAttachmentWorkspace()
                let encodedRoute = try JSONSerialization.jsonObject(with: JSONEncoder().encode(route))
                switch mode {
                case .send(let reply):
                    sent = try await stage(reply: reply, route: encodedRoute)
                case .download(let event, let file):
                    let response = try await request(["command":"restore_mls", "room":room, "event_id":event,
                                                      "routes":route.configured ? [encodedRoute] : []], restoring: true)
                    guard let path = response.path, response.bytes == file.bytes else {
                        throw IskraXGroupWire.Failure.invalid
                    }
                    savedFile = URL(filePath: path)
                }
                if route.configured { savedRoute = try JSONEncoder().encode(route) }
            } catch is CancellationError {
            } catch { failed = true }
            await account.closeAttachmentWorkspace()
            task = nil
            if let sent {
                didStage(sent)
                dismiss()
            }
        }
    }

    private func stage(reply: String?, route: Any) async throws -> [IskraXGroupWire.Line] {
        guard let source else { throw IskraXGroupWire.Failure.invalid }
        let operation = try operation ?? IskraXNativeConversationClient.nonce()
        let nonce = try nonce ?? IskraXNativeConversationClient.nonce()
        self.operation = operation
        self.nonce = nonce
        let scoped = source.startAccessingSecurityScopedResource()
        defer { if scoped { source.stopAccessingSecurityScopedResource() } }
        _ = try await request(["command":"prepare", "room":room, "operation":operation, "source":source.path])
        let published = try await request(["command":"publish_mls", "room":room, "operation":operation,
                                           "filename":source.lastPathComponent, "route":route])
        guard published.ready == true else { throw IskraXGroupWire.Failure.invalid }
        let response = try await IskraXGroupWire.send(.init(command: "send_attachment", room: room, nonce: nonce,
                                                           replyTo: reply, operation: operation),
                                                    via: account, includesAttachment: true)
        guard let messages = response.messages else { throw IskraXGroupWire.Failure.invalid }
        return messages
    }

    private func request(_ body: [String: Any], restoring: Bool = false) async throws -> Reply.Payload {
        let data = try JSONSerialization.data(withJSONObject: body)
        let output = if restoring { try await account.restoreGroupAttachment(data) }
        else { try await account.requestAttachmentWorkspace(data) }
        let reply = try JSONDecoder().decode(Reply.self, from: output)
        guard reply.version == 1, reply.error == nil, let payload = reply.data else {
            throw IskraXGroupWire.Failure.invalid
        }
        return payload
    }
}
#endif
