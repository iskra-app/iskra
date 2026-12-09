import AudioToolbox
import AVFoundation
import Foundation
import Speech
import Synchronization

/// Local Apple Speech recognition with an explicit authorization policy.
public enum OnDeviceSpeech {
    public enum Authorization: Sendable { case userRequested, alreadyAuthorized }

    public enum Failure: Error, Equatable {
        case invalidAudio, notAllowed, unavailable, nothingHeard, timedOut, failed
    }

    public static var preferredLocales: [Locale] { [Locale.current] + Locale.preferredLanguages.map(Locale.init(identifier:)) }

    public static func transcribeLocalAudio(at url: URL, mimeType: String? = nil, locales: [Locale] = preferredLocales,
                                            authorization: Authorization) async throws -> String {
        _ = try await localAudioMIME(at: url, declaredMIME: mimeType)
        guard let locale = availableLocale(in: locales) else { throw Failure.unavailable }
        try Task.checkCancellation()
        guard await authorize(authorization) else { throw Failure.notAllowed }
        try Task.checkCancellation()
        return try await recognize(url, locale: locale)
    }

    /// Inspect the local container and decoder. A filename or a declared MIME type alone is insufficient.
    public static func localAudioMIME(at url: URL, declaredMIME: String? = nil) async throws(Failure) -> String {
        let keys: Set<URLResourceKey> = [.isRegularFileKey, .isUbiquitousItemKey, .ubiquitousItemDownloadingStatusKey]
        guard url.isFileURL, let values = try? url.resourceValues(forKeys: keys), values.isRegularFile == true else {
            throw .invalidAudio
        }
        if values.isUbiquitousItem == true,
           values.ubiquitousItemDownloadingStatus != .current, values.ubiquitousItemDownloadingStatus != .downloaded {
            throw .invalidAudio
        }
        let container = try audioContainer(at: url)
        let types: [String]
        switch container {
        case kAudioFileWAVEType: types = ["audio/wav", "audio/x-wav", "audio/wave", "audio/vnd.wave"]
        case kAudioFileAIFFType, kAudioFileAIFCType: types = ["audio/aiff", "audio/x-aiff", "audio/aifc"]
        case kAudioFileCAFType: types = ["audio/x-caf", "audio/caf"]
        case kAudioFileM4AType, kAudioFileMPEG4Type: types = ["audio/mp4", "audio/m4a", "audio/x-m4a"]
        case kAudioFileMP3Type: types = ["audio/mpeg", "audio/mp3"]
        case kAudioFileAAC_ADTSType: types = ["audio/aac", "audio/aacp"]
        case kAudioFileFLACType: types = ["audio/flac", "audio/x-flac"]
        default: throw .invalidAudio
        }
        if let declaredMIME {
            let normalized = declaredMIME.split(separator: ";", maxSplits: 1).first?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            guard let normalized, types.contains(normalized) || normalized == "application/octet-stream" else { throw .invalidAudio }
        }
        if container == kAudioFileM4AType || container == kAudioFileMPEG4Type {
            let asset = AVURLAsset(url: url)
            guard let video = try? await asset.loadTracks(withMediaType: .video), video.isEmpty else { throw .invalidAudio }
        }
        guard let audio = try? AVAudioFile(forReading: url), audio.length > 0 else { throw .invalidAudio }
        return types[0]
    }

    static func availableLocale(in locales: [Locale]) -> Locale? {
        locales.first { availableRecognizer(for: $0) != nil }
    }

    static func authorize(_ mode: Authorization) async -> Bool {
        switch SFSpeechRecognizer.authorizationStatus() {
        case .authorized: return true
        case .denied, .restricted: return false
        case .notDetermined:
            guard mode == .userRequested else { return false }
            return await withCheckedContinuation { continuation in
                SFSpeechRecognizer.requestAuthorization { @Sendable status in
                    continuation.resume(returning: status == .authorized)
                }
            }
        @unknown default: return false
        }
    }

    static func recognize(_ url: URL, locale: Locale) async throws -> String {
        do {
            return try await withTimeout(.seconds(65)) {
                try Task.checkCancellation()
                guard let recognizer = availableRecognizer(for: locale) else { throw Failure.unavailable }
                let request = SFSpeechURLRecognitionRequest(url: url)
                request.requiresOnDeviceRecognition = true
                request.shouldReportPartialResults = false
                request.addsPunctuation = true
                return try await Recognition().run(recognizer, request: request)
            }
        } catch is TimeoutError {
            throw Failure.timedOut
        }
    }

    private static func availableRecognizer(for locale: Locale) -> SFSpeechRecognizer? {
        guard let recognizer = SFSpeechRecognizer(locale: locale),
              recognizer.supportsOnDeviceRecognition, recognizer.isAvailable else { return nil }
        return recognizer
    }

    private static func audioContainer(at url: URL) throws(Failure) -> AudioFileTypeID {
        var audio: AudioFileID?
        guard AudioFileOpenURL(url as CFURL, .readPermission, 0, &audio) == noErr, let audio else { throw .invalidAudio }
        defer { AudioFileClose(audio) }
        var container: AudioFileTypeID = 0
        var size = UInt32(MemoryLayout<AudioFileTypeID>.size)
        guard AudioFileGetProperty(audio, kAudioFilePropertyFileFormat, &size, &container) == noErr else { throw .invalidAudio }
        return container
    }

    private final class Recognition: Sendable {
        private typealias Outcome = Result<String, any Error>

        // Speech delivers results on its own queue. The shared handle only cancels the task.
        private struct CancellationHandle: @unchecked Sendable {
            let task: SFSpeechRecognitionTask
            func cancel() { task.cancel() }
        }

        private struct State {
            var continuation: CheckedContinuation<Outcome, Never>?
            var task: CancellationHandle?
            var outcome: Outcome?
        }

        private let state = Mutex(State())

        func run(_ recognizer: SFSpeechRecognizer, request: SFSpeechURLRecognitionRequest) async throws -> String {
            defer { withExtendedLifetime(recognizer) {} }
            let result = await withTaskCancellationHandler {
                await withCheckedContinuation { continuation in
                    let early = state.withLock { state -> Outcome? in
                        if let outcome = state.outcome { return outcome }
                        state.continuation = continuation
                        return nil
                    }
                    if let early {
                        continuation.resume(returning: early)
                        return
                    }
                    let task = recognizer.recognitionTask(with: request) { @Sendable [self] result, error in
                        if let result, result.isFinal {
                            let text = result.bestTranscription.formattedString.trimmingCharacters(in: .whitespacesAndNewlines)
                            finish(text.isEmpty ? .failure(Failure.nothingHeard) : .success(text))
                        } else if let error = error as NSError? {
                            let nothingHeard = error.domain == "kAFAssistantErrorDomain" && error.code == 1110
                            finish(.failure(nothingHeard ? Failure.nothingHeard : Failure.failed))
                        }
                    }
                    let handle = CancellationHandle(task: task)
                    let ended = state.withLock { state in
                        guard state.outcome == nil else { return true }
                        state.task = handle
                        return false
                    }
                    if ended { handle.cancel() }
                }
            } onCancel: { finish(.failure(CancellationError()), cancel: true) }
            return try result.get()
        }

        private func finish(_ outcome: Outcome, cancel: Bool = false) {
            let settled = state.withLock { state -> (CheckedContinuation<Outcome, Never>?, CancellationHandle?) in
                guard state.outcome == nil else { return (nil, nil) }
                let handles = (state.continuation, state.task)
                state = State(outcome: outcome)
                return handles
            }
            if cancel { settled.1?.cancel() }
            settled.0?.resume(returning: outcome)
        }
    }
}
