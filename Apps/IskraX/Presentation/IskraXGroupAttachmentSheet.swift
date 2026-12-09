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

    private struct EditingAttachment: Identifiable {
        let id = UUID()
        let photo: EditablePhoto
    }

    private struct EditedPhoto {
        let bytes: Data
        let fileExtension: String
    }

    let account: IskraXAccountClient
    let room: String
    let mode: Mode
    let didStage: ([IskraXGroupWire.Line]) -> Void

    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var phase
    @Environment(\.appLock) private var appLock
    @AppStorage("iskra-x.blossom-route.v1") private var savedRoute = Data()
    @State private var route = Route()
    @State private var source: URL?
    @State private var choosingFromLibrary = false
    @State private var libraryImport: UUID?
    @State private var pendingLibraryPhoto: IskraXPhotoImport?
    @State private var libraryProgress: Progress?
    @State private var libraryPhoto: IskraXPhotoImport?
    @State private var libraryFailed = false
    @State private var editing: EditingAttachment?
    @State private var editedPhoto: EditedPhoto?
    @State private var photoTask: Task<Void, Never>?
    @State private var photoFailed = false
    @State private var operation: String?
    @State private var nonce: String?
    @State private var input = Input.file
    @State private var importing = false
    @State private var failed = false
    @State private var task: Task<Void, Never>?
    @State private var savedFile: URL?
    @State private var showRoute = false
    @State private var speechTask: Task<Void, Never>?
    @State private var transcript: String?
    @State private var speechProblem: String.LocalizationValue?

    var body: some View {
        NavigationStack {
            Form {
                switch mode {
                case .send:
                    Button { pick(.file) } label: {
                        if editedPhoto != nil {
                            Label { Text(IskraXGroupAttachmentStrings.label("Edited photo")) } icon: { Image(systemName: "photo") }
                        } else if let source {
                            Label(source.lastPathComponent, systemImage: "doc")
                        } else {
                            Text(IskraXGroupAttachmentStrings.label("Choose a file"))
                        }
                    }
                    .disabled(task != nil || operation != nil || photoTask != nil || libraryImport != nil)
                    photoLibraryActions
                    if mayEditPhoto { photoActions }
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
                    if mayTranscribe(savedFile) { transcription }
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
        .sheet(item: $editing) { selected in
            PhotoEditor(photo: selected.photo, onDone: finishPhotoEdit) { editing = nil }
                .privacySensitive()
        }
        .sheet(isPresented: $choosingFromLibrary) {
            IskraXPhotoLibraryPicker(didPick: importLibraryPhoto)
                #if os(macOS)
                .frame(minWidth: 480, minHeight: 480)
                #endif
        }
        .onChange(of: phase) { _, next in
            if next == .background {
                clearSpeech()
                closePhotoEditor()
                cancelLibraryImport()
            }
        }
        .onChange(of: speechLocked) { _, locked in
            if locked {
                clearSpeech()
                closePhotoEditor()
                cancelLibraryImport()
            }
        }
        .onDisappear {
            task?.cancel()
            clearSpeech()
            closePhotoEditor()
            cancelLibraryImport()
            libraryPhoto?.discard()
        }
    }

    private var speechLocked: Bool {
        appLock?.isLocked == true || IskraXEmergencyPresentation.shared.recoveryOnly
    }

    private var mayEditPhoto: Bool {
        guard !speechLocked, let source, let type = UTType(filenameExtension: source.pathExtension) else { return false }
        return type.conforms(to: .image)
    }

    private var photoLibraryActions: some View {
        Group {
            Button { choosingFromLibrary = true } label: {
                Label { Text(IskraXGroupAttachmentStrings.label("Choose from photo library")) } icon: { Image(systemName: "photo.on.rectangle") }
            }
            .disabled(speechLocked || task != nil || operation != nil || photoTask != nil || libraryImport != nil)
            if libraryImport != nil {
                ProgressView()
                Button(role: .cancel, action: cancelLibraryImport) { Text(Strings.PhotoEditor.cancel) }
            }
            if libraryFailed {
                Text(IskraXGroupAttachmentStrings.label("Could not import this photo."))
                    .foregroundStyle(.secondary)
            }
        }
    }

    private func importLibraryPhoto(_ provider: NSItemProvider?) {
        guard choosingFromLibrary else { return }
        choosingFromLibrary = false
        guard let provider, !speechLocked, libraryImport == nil else { return }
        let token = UUID()
        libraryImport = token
        libraryFailed = false
        Task {
            do {
                let handoff = try await account.reservePhotoImport()
                guard libraryImport == token, !speechLocked else {
                    handoff.discard()
                    if libraryImport == token { cancelLibraryImport() }
                    return
                }
                pendingLibraryPhoto = handoff
                libraryProgress = IskraXPhotoLibraryPicker.copySelection(provider, into: handoff) { result in
                    Task { await finishLibraryImport(result, handoff: handoff, token: token) }
                }
                guard libraryProgress != nil else { throw IskraXGroupWire.Failure.invalid }
            } catch {
                guard libraryImport == token else { return }
                cancelLibraryImport()
                libraryFailed = true
            }
        }
    }

    private func finishLibraryImport(_ result: Result<URL, any Error>, handoff: IskraXPhotoImport, token: UUID) async {
        guard libraryImport == token else {
            handoff.discard()
            return
        }
        do {
            let file = try result.get()
            try await account.validatePhotoImport(handoff, file: file)
            guard libraryImport == token, !speechLocked else {
                handoff.discard()
                if libraryImport == token { cancelLibraryImport() }
                return
            }
            pendingLibraryPhoto = nil
            libraryImport = nil
            libraryProgress = nil
            selectSource(file, handoff: handoff)
        } catch {
            guard libraryImport == token else {
                handoff.discard()
                return
            }
            cancelLibraryImport()
            libraryFailed = true
        }
    }

    private func cancelLibraryImport() {
        choosingFromLibrary = false
        libraryImport = nil
        pendingLibraryPhoto?.discard()
        pendingLibraryPhoto = nil
        libraryProgress?.cancel()
        libraryProgress = nil
    }

    private func selectSource(_ file: URL, handoff: IskraXPhotoImport? = nil) {
        libraryPhoto?.discard()
        libraryPhoto = handoff
        source = file
        editedPhoto = nil
        photoFailed = false
        libraryFailed = false
    }

    private var photoActions: some View {
        Group {
            Button { openPhotoEditor() } label: {
                Label { Text(Strings.PhotoEditor.edit) } icon: { Image(systemName: "pencil") }
            }
            if editedPhoto != nil {
                Button { editedPhoto = nil } label: { Text(IskraXGroupAttachmentStrings.label("Use original photo")) }
            }
            if photoTask != nil { ProgressView() }
            if photoFailed {
                Text(IskraXGroupAttachmentStrings.label("Could not open this photo for editing."))
                    .foregroundStyle(.secondary)
            }
        }
        .disabled(task != nil || operation != nil || photoTask != nil || libraryImport != nil)
    }

    private func openPhotoEditor() {
        guard mayEditPhoto, task == nil, operation == nil, photoTask == nil, let source else { return }
        photoFailed = false
        let currentEdit = editedPhoto
        let handoff = libraryPhoto
        photoTask = Task {
            defer { photoTask = nil }
            do {
                if let handoff { try await account.validatePhotoImport(handoff, file: source) }
                let bytes: Data
                if let currentEdit {
                    bytes = currentEdit.bytes
                } else {
                    let reader = Task.detached { try Self.readPhotoForEditing(source) }
                    bytes = try await withTaskCancellationHandler {
                        try await reader.value
                    } onCancel: { reader.cancel() }
                }
                try Task.checkCancellation()
                if let handoff { try await account.validatePhotoImport(handoff, file: source) }
                guard !speechLocked, self.source == source else { return }
                guard let photo = EditablePhoto(attachmentData: bytes) else { throw IskraXGroupWire.Failure.invalid }
                editing = EditingAttachment(photo: photo)
            } catch is CancellationError {
            } catch { photoFailed = true }
        }
    }

    private nonisolated static func readPhotoForEditing(_ url: URL) throws -> Data {
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        let maximum = 64 * 1024 * 1024
        let attributes = try url.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey])
        guard attributes.isRegularFile == true, let size = attributes.fileSize, (1...maximum).contains(size) else {
            throw IskraXGroupWire.Failure.invalid
        }
        let stream = try FileHandle(forReadingFrom: url)
        defer { try? stream.close() }
        guard let bytes = try stream.read(upToCount: size + 1), bytes.count == size else {
            throw IskraXGroupWire.Failure.invalid
        }
        return bytes
    }

    private func finishPhotoEdit(_ data: Data) {
        defer { editing = nil }
        guard !speechLocked, let suffix = PhotoMetadata.cleanEditedExtension(data) else {
            photoFailed = true
            return
        }
        editedPhoto = EditedPhoto(bytes: data, fileExtension: suffix)
    }

    private func closePhotoEditor() {
        photoTask?.cancel()
        editing = nil
    }

    private func mayTranscribe(_ file: URL) -> Bool {
        guard case .download = mode, !speechLocked,
              let type = UTType(filenameExtension: file.pathExtension) else { return false }
        return type.conforms(to: .audio)
    }

    private var transcription: some View {
        Section {
            Button { transcribe() } label: {
                Label { Text(IskraXGroupAttachmentStrings.label("Transcribe on this device")) } icon: {
                    Image(systemName: "text.bubble")
                }
            }
            .disabled(task != nil || speechTask != nil)
            if speechTask != nil {
                ProgressView { Text(IskraXGroupAttachmentStrings.label("Transcribing")) }
                Button(role: .cancel) { clearSpeech() } label: { Text(Strings.Folders.cancel) }
            }
            if let transcript {
                Text(verbatim: transcript).privacySensitive()
            }
            if let speechProblem {
                Text(IskraXGroupAttachmentStrings.label(speechProblem)).foregroundStyle(.secondary)
            }
        }
    }

    private func clearSpeech() {
        speechTask?.cancel()
        transcript = nil
        speechProblem = nil
    }

    private func transcribe() {
        guard speechTask == nil, task == nil, let savedFile, mayTranscribe(savedFile),
              case .download(let event, let file) = mode else { return }
        clearSpeech()
        speechTask = Task {
            defer { speechTask = nil }
            do {
                let url = try await restoreForTranscription(event: event, expectedBytes: file.bytes)
                try Task.checkCancellation()
                guard !speechLocked else { return }
                let words = try await OnDeviceSpeech.transcribeLocalAudio(at: url, authorization: .userRequested)
                try Task.checkCancellation()
                let current = try await IskraXGroupWire.send(.init(command: "timeline", room: room), via: account)
                try Task.checkCancellation()
                guard !speechLocked, current.messages?.contains(where: {
                    $0.id == event && !$0.deleted && $0.attachment == file
                }) == true else { return }
                transcript = words
            } catch is CancellationError {
            } catch {
                guard !Task.isCancelled, !speechLocked else { return }
                speechProblem = switch error as? OnDeviceSpeech.Failure {
                case .notAllowed: "Speech recognition permission is off."
                case .nothingHeard: "No speech was recognized."
                default: "On-device transcription is unavailable for this file."
                }
            }
        }
    }

    private func restoreForTranscription(event: String, expectedBytes: Int64) async throws -> URL {
        try await account.openAttachmentWorkspace()
        let response: Reply.Payload
        do {
            response = try await request(["command":"restore_mls", "room":room, "event_id":event,
                                          "routes":[] as [String]], restoring: true)
        } catch {
            await account.closeAttachmentWorkspace()
            throw error
        }
        await account.closeAttachmentWorkspace()
        guard let path = response.path, response.bytes == expectedBytes else {
            throw IskraXGroupWire.Failure.invalid
        }
        return URL(filePath: path)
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
        case .send: source != nil && route.configured && photoTask == nil && editing == nil && libraryImport == nil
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
                selectSource(file)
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
        if let libraryPhoto { try await account.validatePhotoImport(libraryPhoto, file: source) }
        let operation = try operation ?? IskraXNativeConversationClient.nonce()
        let nonce = try nonce ?? IskraXNativeConversationClient.nonce()
        self.operation = operation
        self.nonce = nonce
        let filename: String
        if let editedPhoto {
            let prepared = try await account.prepareEditedPhoto(editedPhoto.bytes, room: room, operation: operation)
            guard prepared.fileExtension == editedPhoto.fileExtension else { throw IskraXGroupWire.Failure.invalid }
            _ = try payload(prepared.reply)
            filename = "\(source.deletingPathExtension().lastPathComponent).\(prepared.fileExtension)"
        } else {
            let scoped = source.startAccessingSecurityScopedResource()
            defer { if scoped { source.stopAccessingSecurityScopedResource() } }
            _ = try await request(["command":"prepare", "room":room, "operation":operation, "source":source.path])
            filename = source.lastPathComponent
        }
        let published = try await request(["command":"publish_mls", "room":room, "operation":operation,
                                           "filename":filename, "route":route])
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
        return try payload(output)
    }

    private func payload(_ output: Data) throws -> Reply.Payload {
        let reply = try JSONDecoder().decode(Reply.self, from: output)
        guard reply.version == 1, reply.error == nil, let payload = reply.data else {
            throw IskraXGroupWire.Failure.invalid
        }
        return payload
    }
}
#endif
