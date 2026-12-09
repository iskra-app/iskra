#if DEBUG
import Foundation
import IskraDesign
import Speech
import SwiftUI
import UniformTypeIdentifiers

/// A separate Debug screen for local files before the chat attachment UI is connected.
struct IskraXSpeechLab: View {
    @State private var file: URL?
    @State private var picking = false
    @State private var transcription: Task<Void, Never>?
    @State private var result: String?
    @State private var error: String?

    var body: some View {
        NavigationStack {
            Form {
                Button("Choose audio file") { picking = true }
                    .accessibilityIdentifier("IskraX.speech.choose")
                    .disabled(transcription != nil)
                if let file {
                    Text(verbatim: file.lastPathComponent)
                    Button { transcribe(file) } label: { Label("Transcribe on this device", systemImage: "text.bubble") }
                        .accessibilityIdentifier("IskraX.speech.transcribe")
                        .disabled(transcription != nil)
                }
                if transcription != nil {
                    ProgressView("Transcribing")
                    Button("Cancel", role: .cancel) { transcription?.cancel() }
                }
                if let result {
                    Text(verbatim: result).textSelection(.enabled).accessibilityIdentifier("IskraX.speech.result")
                }
                if let error { Text(verbatim: error).foregroundStyle(.secondary) }
            }
            .formStyle(.groupedRows)
            .navigationTitle("Local transcription")
        }
        .interfaceWash()
        .fileImporter(isPresented: $picking, allowedContentTypes: [.audio]) { selection in
            if case let .success(url) = selection {
                file = url
                result = nil
                error = nil
            }
        }
        .onDisappear {
            transcription?.cancel()
            result = nil
        }
    }

    private func transcribe(_ file: URL) {
        guard transcription == nil else { return }
        result = nil
        error = nil
        transcription = Task {
            defer { transcription = nil }
            let scoped = file.startAccessingSecurityScopedResource()
            defer { if scoped { file.stopAccessingSecurityScopedResource() } }
            do {
                let words = try await OnDeviceSpeech.transcribeLocalAudio(at: file, authorization: .userRequested)
                try Task.checkCancellation()
                result = words
            } catch is CancellationError {
            } catch let failure as OnDeviceSpeech.Failure {
                error = switch failure {
                case .invalidAudio: "Choose a supported local audio file."
                case .notAllowed: "Speech recognition permission is off."
                case .unavailable: "On-device recognition is unavailable for your preferred languages."
                case .nothingHeard: "No speech was recognized."
                case .timedOut: "Transcription took too long."
                case .failed: "Transcription failed."
                }
            } catch {
                self.error = "Transcription failed."
            }
        }
    }
}

@MainActor
enum IskraXSpeechProbe {
    private static let flag = "--probe-iskra-x-speech"

    nonisolated static var wasRequested: Bool { CommandLine.arguments.contains("--probe-iskra-x-speech") }

    nonisolated static func runAndExit() -> Never {
        Task { @MainActor in
            do {
                exit(try await run())
            } catch {
                print("Iskra X speech: verification failed")
                exit(1)
            }
        }
        Task.detached {
            try? await Task.sleep(for: .seconds(90))
            print("Iskra X speech: verification timed out")
            exit(2)
        }
        dispatchMain()
    }

    private static func run() async throws -> Int32 {
        let arguments = CommandLine.arguments
        guard let index = arguments.firstIndex(of: flag), let payload = arguments.dropFirst(index + 1).first,
              payload.utf8.count <= 256 * 1024, let data = Data(base64Encoded: payload), !data.isEmpty else {
            throw OnDeviceSpeech.Failure.invalidAudio
        }
        let folder = FileManager.default.temporaryDirectory.appending(component: "Iskra-X-Speech-\(UUID())", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false,
                                                 attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: folder) }
        let file = folder.appending(component: "synthetic.aiff")
        try data.write(to: file, options: .atomic)
        guard try await OnDeviceSpeech.localAudioMIME(at: file, declaredMIME: "audio/aiff") == "audio/aiff" else {
            throw OnDeviceSpeech.Failure.invalidAudio
        }
        do {
            _ = try await OnDeviceSpeech.localAudioMIME(at: file, declaredMIME: "video/mp4")
            throw OnDeviceSpeech.Failure.failed
        } catch OnDeviceSpeech.Failure.invalidAudio {}
        print("Iskra X speech: synthetic audio decoded, conflicting MIME refused")

        let status = SFSpeechRecognizer.authorizationStatus()
        do {
            let text = try await OnDeviceSpeech.transcribeLocalAudio(at: file, mimeType: "audio/aiff",
                                                                    locales: [Locale(identifier: "en_US")],
                                                                    authorization: .alreadyAuthorized)
            let words = Set(text.lowercased().split { !$0.isLetter }.map(String.init))
            guard ["blue", "door", "open"].allSatisfy(words.contains), status == .authorized else {
                throw OnDeviceSpeech.Failure.failed
            }
            print("Iskra X speech: synthetic phrase recognized on-device")
            return 0
        } catch OnDeviceSpeech.Failure.notAllowed {
            guard status != .authorized, SFSpeechRecognizer.authorizationStatus() == status else {
                throw OnDeviceSpeech.Failure.failed
            }
            print("Iskra X speech: existing permission required; no prompt")
            return 3
        } catch OnDeviceSpeech.Failure.unavailable {
            guard SFSpeechRecognizer.authorizationStatus() == status else { throw OnDeviceSpeech.Failure.failed }
            print("Iskra X speech: no available on-device model; no prompt")
            return 3
        }
    }
}
#endif
