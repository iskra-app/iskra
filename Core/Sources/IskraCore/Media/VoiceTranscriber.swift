import Foundation

/// A voice message, as words — on this device, and nowhere else.
///
/// `requiresOnDeviceRecognition` is the whole of the design. Without it the Speech framework is
/// free to send the recording to Apple to be recognised, and a voice message in an encrypted room
/// is exactly as private as the words typed beside it: the room's encryption would end at the
/// moment somebody pressed "transcribe". So recognition is on the device or it does not happen,
/// and when the device has no model for the language, that is what the person is told.
///
/// Which language: the device's, and then the person's other preferred ones, the first that has a
/// model here. Matrix does not say what language a voice message is in, and guessing from the room
/// would be guessing.
///
/// The words are kept in memory for as long as the app runs (`cached`) — pressing again on a
/// message already transcribed is instant — and never written anywhere: a transcript is the content
/// of a message, and this app keeps message content in one place, the SDK's encrypted store.
@MainActor
public final class VoiceTranscriber {
    public static let shared = VoiceTranscriber()

    public enum Failure: Error, Equatable {
        /// The person said no to speech recognition, or a profile does not allow it.
        case notAllowed
        /// No language the person reads has an on-device model on this device.
        case unavailable
        /// The recording had nothing in it the recogniser could make into words.
        case nothingHeard
        /// The file would not load, or recognition failed for its own reasons.
        case failed
    }

    private var transcripts: [String: String] = [:]

    public func cached(_ attachment: Attachment) -> String? {
        transcripts[attachment.mediaID]
    }

    public func transcribe(_ attachment: Attachment, using loader: MediaLoader) async throws(Failure) -> String {
        if let known = transcripts[attachment.mediaID] { return known }

        guard await OnDeviceSpeech.authorize(.userRequested) else { throw .notAllowed }
        guard let locale = OnDeviceSpeech.availableLocale(in: OnDeviceSpeech.preferredLocales) else { throw .unavailable }

        let file: MediaFile
        do {
            file = try await loader.file(for: attachment)
        } catch {
            throw .failed
        }

        let text: String
        do {
            text = try await OnDeviceSpeech.recognize(file.url, locale: locale)
        } catch OnDeviceSpeech.Failure.unavailable {
            throw .unavailable
        } catch OnDeviceSpeech.Failure.nothingHeard {
            throw .nothingHeard
        } catch {
            throw .failed
        }
        withExtendedLifetime(file) {}
        transcripts[attachment.mediaID] = text
        return text
    }
}
