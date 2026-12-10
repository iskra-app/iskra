#if ISKRA_X_STANDALONE
import AVFoundation
import AVKit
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
    enum Source: Hashable, Sendable { case photos, file, voice }

    enum Mode: Identifiable {
        case send(String?, sticker: Data? = nil, source: Source? = nil)
        case download(String, IskraXGroupWire.Attachment, saveSticker: Bool = false)

        var id: String {
            switch self {
            case .send: "send"
            case .download(let id, _, _): id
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

        func configured(usingProxy: Bool) -> Bool {
            !origin.isEmpty && !certificate.isEmpty && (usingProxy || !address.isEmpty)
        }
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
    var threadRoot: String?
    var didOpenSticker: (String, Data) -> Void = { _, _ in }
    let didStage: ([IskraXGroupWire.Line]) -> Void

    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var phase
    @Environment(\.appLock) private var appLock
    @AppStorage("iskra-x.blossom-route.v1") private var savedRoute = Data()
    @State private var route = Route()
    @State private var routeLoaded = false
    @State private var usingGroupProxy = false
    @State private var source: URL?
    @State private var choosingFromLibrary = false
    @State private var libraryImport: UUID?
    @State private var pendingLibrarySelection: IskraXMediaLease?
    @State private var libraryProgress: Progress?
    @State private var librarySelection: IskraXMediaLease?
    @State private var libraryFailed = false
    @State private var recorder = VoiceRecorder()
    @State private var recordingTask: Task<Void, Never>?
    @State private var recordingLease: IskraXMediaLease?
    @State private var voiceSource: IskraXMediaLease?
    @State private var voicePrepared = false
    @State private var voiceFailure: String.LocalizationValue?
    @State private var audioPlayer: AVAudioPlayer?
    @State private var playback: Task<Void, Never>?
    @State private var playbackFailed = false
    @State private var videoTask: Task<Void, Never>?
    @State private var video: AVPlayer?
    @State private var videoFailed = false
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
    @State private var asSticker = false
    @State private var stickerPreview: Data?
    @State private var stickerSaved = false
    @State private var stickerIdentity: String?
    @State private var showRoute = false
    @State private var startedSource = false
    @State private var speechTask: Task<Void, Never>?
    @State private var transcript: String?
    @State private var speechProblem: String.LocalizationValue?

    var body: some View {
        NavigationStack {
            Form {
                switch mode {
                case .send(_, let sticker, _):
                    if let sticker, let image = Image(mediaData: sticker) {
                        image.resizable().scaledToFit().frame(height: 110).accessibilityLabel(Text("iskraX.sticker.title"))
                    } else if recording {
                        voiceActions
                    } else {
                        Button { pick(.file) } label: {
                            if editedPhoto != nil {
                                Label { Text(IskraXGroupAttachmentStrings.label("Edited photo")) } icon: { Image(systemName: "photo") }
                            } else if voiceSource != nil || voicePrepared {
                                Label { Text(IskraXGroupAttachmentStrings.label("Voice message")) } icon: { Image(systemName: "waveform") }
                            } else if let source {
                                Label(source.lastPathComponent, systemImage: "doc")
                            } else {
                                Text(IskraXGroupAttachmentStrings.label("Choose a file"))
                            }
                        }
                        .disabled(task != nil || operation != nil || photoTask != nil || libraryImport != nil || recording)
                        photoLibraryActions
                        if mayEditPhoto { photoActions }
                        voiceActions
                        if mayEditPhoto {
                            Toggle("iskraX.sticker.send", isOn: $asSticker).accentControl()
                                .disabled(task != nil || operation != nil)
                        }
                    }
                case .download(_, let file, _):
                    LabeledContent(file.filename,
                                   value: ByteCountFormatter.string(fromByteCount: file.bytes, countStyle: .file))
                }

                DisclosureGroup(isExpanded: $showRoute) {
                    TextField("https://", text: $route.origin).autocorrectionDisabled()
                    if !usingGroupProxy {
                        TextField(String(localized: IskraXGroupAttachmentStrings.label("Server socket address")), text: $route.address)
                            .autocorrectionDisabled()
                    }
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
                .disabled(task != nil || !routeLoaded)

                if let savedFile {
                    if let stickerPreview, let image = Image(mediaData: stickerPreview) {
                        image.resizable().scaledToFit().frame(height: 140).accessibilityLabel(Text("iskraX.sticker.title"))
                        Button {
                            Task {
                                do {
                                    guard let stickerIdentity else { throw IskraXGroupWire.Failure.rejected }
                                    try await account.saveSticker(stickerPreview, identity: stickerIdentity)
                                    stickerSaved = true
                                } catch { failed = true }
                            }
                        } label: {
                            Label(LocalizedStringKey(stickerSaved ? "iskraX.sticker.saved" : "iskraX.sticker.save"),
                                  systemImage: "face.smiling")
                        }
                        .disabled(stickerSaved)
                    }
                    ShareLink(item: savedFile) { Text(IskraXGroupAttachmentStrings.label("Share verified file")) }
                    if mayTranscribe(savedFile) {
                        audioPlayback
                        transcription
                    }
                    if IskraXLocalVideo.supports(savedFile) { videoPlayback }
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
                    if !routeLoaded { Button(String(app: Strings.Room.tryAgain)) { Task { await loadRoute() } } }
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
            await loadRoute()
            guard !startedSource, !Task.isCancelled else { return }
            startedSource = true
            switch mode {
            case .send(_, let sticker, _) where sticker != nil:
                if mayStart { start() }
            case .send(_, _, .photos): choosingFromLibrary = true
            case .send(_, _, .file): pick(.file)
            case .send(_, _, .voice): record()
            case .download(_, _, let saveSticker) where saveSticker:
                if mayStart { start() }
            default: break
            }
        }
        .fileImporter(isPresented: $importing, allowedContentTypes: input == .file ? [.item] : [.data]) { result in
            loadInput(result)
        }
        .sheet(item: $editing) { selected in
            PhotoEditor(photo: selected.photo, onDone: finishPhotoEdit) { editing = nil }
                .privacySensitive()
        }
        .sheet(isPresented: $choosingFromLibrary) {
            IskraXPhotoLibraryPicker(didPick: importLibraryMedia)
                #if os(macOS)
                .frame(minWidth: 480, minHeight: 480)
                #endif
        }
        .onChange(of: phase) { _, next in
            if next == .background {
                clearSpeech()
                stopPlayback()
                stopVideo()
                clearUnsealedVoice()
                closePhotoEditor()
                cancelLibraryImport()
            }
        }
        .onChange(of: speechLocked) { _, locked in
            if locked {
                clearSpeech()
                stopPlayback()
                stopVideo()
                clearUnsealedVoice()
                closePhotoEditor()
                cancelLibraryImport()
            }
        }
        .onReceive(NotificationCenter.default.publisher(for: IskraXAccountClient.mediaScopeChange)) { _ in
            task?.cancel()
            stopPlayback()
            stopVideo()
            clearSpeech()
            clearUnsealedVoice()
            savedFile = nil
            dismiss()
        }
        .onDisappear {
            task?.cancel()
            clearSpeech()
            stopPlayback()
            stopVideo()
            clearUnsealedVoice()
            closePhotoEditor()
            cancelLibraryImport()
            librarySelection?.discard()
        }
    }

    private var speechLocked: Bool {
        appLock?.isLocked == true || IskraXEmergencyPresentation.shared.erasingLocalData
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
            .disabled(speechLocked || task != nil || operation != nil || photoTask != nil || libraryImport != nil || recording)
            if libraryImport != nil {
                ProgressView()
                Button(role: .cancel, action: cancelLibraryImport) { Text(Strings.PhotoEditor.cancel) }
            }
            if libraryFailed {
                Text(IskraXGroupAttachmentStrings.label("Could not import this photo or video."))
                    .foregroundStyle(.secondary)
            }
        }
    }

    private func importLibraryMedia(_ provider: NSItemProvider?) {
        guard choosingFromLibrary else { return }
        choosingFromLibrary = false
        guard let provider, !speechLocked, libraryImport == nil else { return }
        let token = UUID()
        libraryImport = token
        libraryFailed = false
        Task {
            do {
                let handoff = try await account.reserveLibraryImport()
                guard libraryImport == token, !speechLocked else {
                    handoff.discard()
                    if libraryImport == token { cancelLibraryImport() }
                    return
                }
                pendingLibrarySelection = handoff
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

    private func finishLibraryImport(_ result: Result<URL, any Error>, handoff: IskraXMediaLease, token: UUID) async {
        guard libraryImport == token else {
            handoff.discard()
            return
        }
        do {
            let file = try result.get()
            try await account.validateMediaLease(handoff, file: file)
            guard libraryImport == token, !speechLocked else {
                handoff.discard()
                if libraryImport == token { cancelLibraryImport() }
                return
            }
            pendingLibrarySelection = nil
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
        pendingLibrarySelection?.discard()
        pendingLibrarySelection = nil
        libraryProgress?.cancel()
        libraryProgress = nil
    }

    private func selectSource(_ file: URL, handoff: IskraXMediaLease? = nil) {
        voiceSource?.discard()
        voiceSource = nil
        voicePrepared = false
        librarySelection?.discard()
        librarySelection = handoff
        source = file
        editedPhoto = nil
        photoFailed = false
        libraryFailed = false
    }

    private var recording: Bool { recordingTask != nil || recordingLease != nil }

    private var voiceActions: some View {
        Group {
            if recording {
                if recorder.state == .recording || recorder.state == .stopped {
                    RecordingStrip(elapsed: recorder.elapsed, waveform: recorder.waveform,
                                   isLive: recorder.state == .recording, onCancel: cancelRecording)
                    Button(action: finishRecording) {
                        Label { Text(IskraXGroupAttachmentStrings.label("Finish recording")) } icon: {
                            Image(systemName: "stop.circle")
                        }
                    }
                } else {
                    ProgressView { Text(IskraXGroupAttachmentStrings.label("Opening microphone")) }
                    Button(role: .cancel, action: cancelRecording) { Text(Strings.Folders.cancel) }
                }
            } else {
                Button(action: record) {
                    Label { Text(IskraXGroupAttachmentStrings.label("Record a voice message")) } icon: { Image(systemName: "mic") }
                }
                .disabled(speechLocked || task != nil || operation != nil || photoTask != nil || libraryImport != nil)
            }
            if let voiceFailure {
                Text(IskraXGroupAttachmentStrings.label(voiceFailure)).foregroundStyle(.secondary)
            }
        }
    }

    private func record() {
        guard !recording, !speechLocked else { return }
        voiceFailure = nil
        recordingTask = Task {
            defer { recordingTask = nil }
            do {
                let lease = try await account.reserveVoiceCapture()
                guard !Task.isCancelled, !speechLocked else { lease.discard(); return }
                recordingLease = lease
                let output = lease.directory.appending(component: "voice.m4a")
                await recorder.start(output: output) { (try? lease.validate()) != nil }
                try Task.checkCancellation()
                try lease.validate()
                if recorder.state != .recording && recorder.state != .stopped {
                    voiceFailure = recorder.state == .denied ? "Microphone permission is off." : "Could not record a voice message."
                    cancelRecording()
                }
            } catch is CancellationError {
            } catch {
                voiceFailure = "Could not record a voice message."
                cancelRecording()
            }
        }
    }

    private func finishRecording() {
        guard !speechLocked else { cancelRecording(); return }
        guard let lease = recordingLease else { return }
        recordingLease = nil
        guard let finished = recorder.finish() else {
            lease.discard()
            voiceFailure = "The recording is too short."
            return
        }
        selectSource(finished.url)
        voiceSource = lease
    }

    private func cancelRecording() {
        guard recording || recorder.state != .idle else { return }
        recordingTask?.cancel()
        recorder.cancel()
        recordingLease?.discard()
        recordingLease = nil
    }

    private func clearUnsealedVoice() {
        cancelRecording()
        if voiceSource != nil || voicePrepared { task?.cancel() }
        guard let voiceSource else { return }
        voiceSource.discard()
        self.voiceSource = nil
        source = nil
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
        .disabled(task != nil || operation != nil || photoTask != nil || libraryImport != nil || recording)
    }

    private func openPhotoEditor() {
        guard mayEditPhoto, task == nil, operation == nil, photoTask == nil, let source else { return }
        photoFailed = false
        let currentEdit = editedPhoto
        let handoff = librarySelection
        photoTask = Task {
            defer { photoTask = nil }
            do {
                if let handoff { try await account.validateMediaLease(handoff, file: source) }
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
                if let handoff { try await account.validateMediaLease(handoff, file: source) }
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
            .disabled(task != nil || speechTask != nil || playback != nil)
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

    private var audioPlayback: some View {
        Group {
            Button {
                if playback == nil { playAudio() } else { stopPlayback() }
            } label: {
                Label {
                    Text(IskraXGroupAttachmentStrings.label(playback == nil ? "Play verified audio" : "Stop playback"))
                } icon: { Image(systemName: playback == nil ? "play.fill" : "stop.fill") }
            }
            .disabled(task != nil || speechTask != nil)
            if playbackFailed {
                Text(IskraXGroupAttachmentStrings.label("Could not play this audio.")).foregroundStyle(.secondary)
            }
        }
    }

    private func playAudio() {
        guard playback == nil, task == nil, !speechLocked, case .download(let event, let file, _) = mode else { return }
        playbackFailed = false
        playback = Task {
            defer {
                audioPlayer?.stop()
                if audioPlayer != nil { AudioSession.release() }
                audioPlayer = nil
                playback = nil
            }
            do {
                let identity = try await account.activeMediaIdentity()
                let url = try await restoreCachedMedia(event: event, expectedBytes: file.bytes)
                try Task.checkCancellation()
                guard !speechLocked else { return }
                let player = try AVAudioPlayer(contentsOf: url)
                audioPlayer = player
                await AudioSession.prepare(for: .playback)
                let current = try await account.activeMediaIdentity()
                try Task.checkCancellation()
                guard !speechLocked, current == identity else { return }
                if !player.play() { playbackFailed = true; return }
                while player.isPlaying { try await Task.sleep(for: .milliseconds(150)) }
            } catch is CancellationError {
            } catch { if !speechLocked { playbackFailed = true } }
        }
    }

    private func stopPlayback() {
        playback?.cancel()
        audioPlayer?.stop()
    }

    private var videoPlayback: some View {
        Group {
            if let video {
                VideoPlayer(player: video)
                    .frame(minHeight: 160, idealHeight: 220)
                    .privacySensitive()
                Button(IskraXGroupAttachmentStrings.label("Close video"), action: stopVideo)
            } else {
                Button(action: openVideo) {
                    Label { Text(IskraXGroupAttachmentStrings.label("Open verified video")) } icon: { Image(systemName: "play.rectangle") }
                }
                .disabled(task != nil || videoTask != nil || speechLocked)
            }
            if videoTask != nil { ProgressView() }
            if videoFailed { Text(IskraXGroupAttachmentStrings.label("Could not play this video.")).foregroundStyle(.secondary) }
        }
    }

    private func openVideo() {
        guard videoTask == nil, task == nil, !speechLocked, case .download(let event, let file, _) = mode else { return }
        videoFailed = false
        videoTask = Task {
            defer { videoTask = nil }
            do {
                let identity = try await account.activeMediaIdentity()
                let url = try await restoreCachedMedia(event: event, expectedBytes: file.bytes)
                let asset = try await IskraXLocalVideo.open(url)
                let current = try await account.activeMediaIdentity()
                try Task.checkCancellation()
                guard !speechLocked, current == identity else { return }
                await AudioSession.prepare(for: .playback)
                guard !Task.isCancelled, !speechLocked else { AudioSession.release(); return }
                let player = AVPlayer(playerItem: AVPlayerItem(asset: asset))
                #if os(iOS)
                player.allowsExternalPlayback = false
                #endif
                video = player
            } catch is CancellationError {
            } catch { if !speechLocked { videoFailed = true } }
        }
    }

    private func stopVideo() {
        videoTask?.cancel()
        if let video {
            video.pause()
            video.replaceCurrentItem(with: nil)
            self.video = nil
            AudioSession.release()
        }
    }

    private func clearSpeech() {
        speechTask?.cancel()
        transcript = nil
        speechProblem = nil
    }

    private func transcribe() {
        guard speechTask == nil, task == nil, let savedFile, mayTranscribe(savedFile),
              case .download(let event, let file, _) = mode else { return }
        clearSpeech()
        speechTask = Task {
            defer { speechTask = nil }
            do {
                let url = try await restoreCachedMedia(event: event, expectedBytes: file.bytes)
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

    private func restoreCachedMedia(event: String, expectedBytes: Int64) async throws -> URL {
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
        guard routeLoaded, !speechLocked else { return false }
        switch mode {
        case .send(_, let sticker, _):
            return (source != nil || voicePrepared || sticker != nil) && !recording && route.configured(usingProxy: usingGroupProxy)
                && photoTask == nil && editing == nil && libraryImport == nil
        case .download: return true
        }
    }

    private func loadRoute() async {
        failed = false
        do {
            if await account.supportsBoundAttachmentWorkspace() {
                let delivery = try await IskraXGroupWire.send(.init(command: "delivery_settings"), via: account)
                guard let transport = delivery.transport, (transport.proxy != nil) == (transport.mode == .proxied) else {
                    throw IskraXGroupWire.Failure.invalid
                }
                usingGroupProxy = transport.mode == .proxied
            }
            routeLoaded = true
            showRoute = !route.configured(usingProxy: usingGroupProxy)
        } catch is CancellationError {
        } catch { failed = true }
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
                guard var encodedRoute = try JSONSerialization.jsonObject(with: JSONEncoder().encode(route)) as? [String: Any] else {
                    throw IskraXGroupWire.Failure.invalid
                }
                if usingGroupProxy { encodedRoute.removeValue(forKey: "address") }
                let configured = route.configured(usingProxy: usingGroupProxy)
                switch mode {
                case .send(let reply, let sticker, _):
                    sent = try await stage(reply: reply, route: encodedRoute, sticker: sticker)
                case .download(let event, let file, let saveSticker):
                    let identity = file.sticker == true ? try await account.activeMediaIdentity() : nil
                    let response = try await request(["command":"restore_mls", "room":room, "event_id":event,
                                                      "routes":configured ? [encodedRoute] : []], restoring: true)
                    guard let path = response.path, response.bytes == file.bytes else {
                        throw IskraXGroupWire.Failure.invalid
                    }
                    let restored = URL(filePath: path)
                    if let identity {
                        guard file.bytes <= 512 * 1024 else { throw IskraXGroupWire.Failure.invalid }
                        let sticker = try IskraXSticker.prepare(restored)
                        stickerPreview = sticker
                        stickerIdentity = identity
                        didOpenSticker(event, sticker)
                        if saveSticker {
                            try await account.saveSticker(sticker, identity: identity)
                            stickerSaved = true
                        }
                    }
                    savedFile = restored
                }
                if configured { savedRoute = try JSONEncoder().encode(route) }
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

    private func stage(reply: String?, route: Any, sticker: Data?) async throws -> [IskraXGroupWire.Line] {
        if let source, let librarySelection { try await account.validateMediaLease(librarySelection, file: source) }
        let operation = try operation ?? IskraXNativeConversationClient.nonce()
        let nonce = try nonce ?? IskraXNativeConversationClient.nonce()
        self.operation = operation
        self.nonce = nonce
        let filename: String
        let publishAsSticker = sticker != nil || (asSticker && mayEditPhoto)
        if publishAsSticker {
            let bytes: Data
            if let sticker { bytes = sticker }
            else if let editedPhoto { bytes = try IskraXSticker.prepare(editedPhoto.bytes) }
            else if let source {
                let scoped = source.startAccessingSecurityScopedResource()
                defer { if scoped { source.stopAccessingSecurityScopedResource() } }
                bytes = try IskraXSticker.prepare(source)
            } else { throw IskraXGroupWire.Failure.invalid }
            let prepared = try await account.prepareEditedPhoto(bytes, room: room, operation: operation)
            guard prepared.fileExtension == "png" else { throw IskraXGroupWire.Failure.invalid }
            _ = try payload(prepared.reply)
            filename = "sticker.png"
        } else if voicePrepared {
            filename = "voice.m4a"
        } else if let source, let voiceSource {
            try await account.validateMediaLease(voiceSource, file: source)
            _ = try await request(["command":"prepare", "room":room, "operation":operation, "source":source.path])
            voiceSource.discard()
            self.voiceSource = nil
            self.source = nil
            voicePrepared = true
            filename = "voice.m4a"
        } else if let source, let editedPhoto {
            let prepared = try await account.prepareEditedPhoto(editedPhoto.bytes, room: room, operation: operation)
            guard prepared.fileExtension == editedPhoto.fileExtension else { throw IskraXGroupWire.Failure.invalid }
            _ = try payload(prepared.reply)
            filename = "\(source.deletingPathExtension().lastPathComponent).\(prepared.fileExtension)"
        } else if let source {
            let scoped = source.startAccessingSecurityScopedResource()
            defer { if scoped { source.stopAccessingSecurityScopedResource() } }
            _ = try await request(["command":"prepare", "room":room, "operation":operation, "source":source.path])
            filename = source.lastPathComponent
        } else {
            throw IskraXGroupWire.Failure.invalid
        }
        let published = try await request(["command":"publish_mls", "room":room, "operation":operation,
                                           "filename":filename, "sticker":publishAsSticker, "route":route])
        guard published.ready == true else { throw IskraXGroupWire.Failure.invalid }
        let response = try await IskraXGroupWire.send(.init(command: "send_attachment", room: room, nonce: nonce,
                                                           replyTo: reply, operation: operation, threadRoot: threadRoot),
                                                    via: account, includesAttachment: true)
        guard let messages = response.messages else { throw IskraXGroupWire.Failure.invalid }
        return messages
    }

    static func forwardFile(_ file: IskraXGroupWire.Attachment, event: String, from source: String,
                            to destination: String, nonce: String, operation: String,
                            via account: IskraXAccountClient) async throws {
        guard file.sticker != true, file.filename != "voice.m4a",
              let data = UserDefaults.standard.data(forKey: "iskra-x.blossom-route.v1"),
              let route = try? JSONDecoder().decode(Route.self, from: data) else {
            throw IskraXGroupWire.Failure.rejected
        }
        let delivery = try await IskraXGroupWire.send(.init(command: "delivery_settings"), via: account)
        guard let transport = delivery.transport, (transport.proxy != nil) == (transport.mode == .proxied),
              route.configured(usingProxy: transport.mode == .proxied),
              var endpoint = try JSONSerialization.jsonObject(with: JSONEncoder().encode(route)) as? [String: Any] else {
            throw IskraXGroupWire.Failure.rejected
        }
        if transport.mode == .proxied { endpoint.removeValue(forKey: "address") }

        try await account.openAttachmentWorkspace()
        do {
            let request = try JSONSerialization.data(withJSONObject: [
                "command": "restore_mls", "room": source, "event_id": event,
                "routes": [endpoint], "temporary": true
            ])
            let restored = try decodePayload(await account.restoreGroupAttachment(request))
            guard let path = restored.path else { throw IskraXGroupWire.Failure.invalid }
            defer { try? FileManager.default.removeItem(atPath: path) }
            guard restored.bytes == file.bytes else { throw IskraXGroupWire.Failure.invalid }
            let prepare = try JSONSerialization.data(withJSONObject: [
                "command": "prepare", "room": destination, "operation": operation, "source": path
            ])
            _ = try decodePayload(await account.requestAttachmentWorkspace(prepare))
            let publish = try JSONSerialization.data(withJSONObject: [
                "command": "publish_mls", "room": destination, "operation": operation,
                "filename": file.filename, "route": endpoint
            ])
            guard try decodePayload(await account.requestAttachmentWorkspace(publish)).ready == true else {
                throw IskraXGroupWire.Failure.invalid
            }
            _ = try await IskraXGroupWire.send(.init(command: "send_attachment", room: destination,
                                                    nonce: nonce, operation: operation),
                                              via: account, includesAttachment: true)
            await account.closeAttachmentWorkspace()
        } catch {
            await account.closeAttachmentWorkspace()
            throw error
        }
    }

    private func request(_ body: [String: Any], restoring: Bool = false) async throws -> Reply.Payload {
        let data = try JSONSerialization.data(withJSONObject: body)
        let output = if restoring { try await account.restoreGroupAttachment(data) }
        else { try await account.requestAttachmentWorkspace(data) }
        return try payload(output)
    }

    private func payload(_ output: Data) throws -> Reply.Payload {
        try Self.decodePayload(output)
    }

    private static func decodePayload(_ output: Data) throws -> Reply.Payload {
        let reply = try JSONDecoder().decode(Reply.self, from: output)
        guard reply.version == 1, reply.error == nil, let payload = reply.data else {
            throw IskraXGroupWire.Failure.invalid
        }
        return payload
    }
}
#endif
