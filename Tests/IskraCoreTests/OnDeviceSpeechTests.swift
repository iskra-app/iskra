import AVFoundation
import Foundation
import IskraCore
import Testing

struct OnDeviceSpeechTests {
    @Test("Local speech verifies the audio container and decoder before considering authorization")
    func actualAudioMIME() async throws {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appending(component: UUID().uuidString)
        try manager.createDirectory(at: directory, withIntermediateDirectories: false)
        defer { try? manager.removeItem(at: directory) }
        let wav = directory.appending(component: "fixture.wav")
        try writePCM(to: wav)
        #expect(try await OnDeviceSpeech.localAudioMIME(at: wav) == "audio/wav")
        #expect(try await OnDeviceSpeech.localAudioMIME(at: wav, declaredMIME: "Audio/X-Wav; ignored=1") == "audio/wav")
        await #expect(throws: OnDeviceSpeech.Failure.invalidAudio) {
            try await OnDeviceSpeech.localAudioMIME(at: wav, declaredMIME: "audio/mpeg")
        }

        let fake = directory.appending(component: "text.wav")
        try Data("Not audio".utf8).write(to: fake)
        await #expect(throws: OnDeviceSpeech.Failure.invalidAudio) {
            try await OnDeviceSpeech.transcribeLocalAudio(at: fake, mimeType: "audio/wav", authorization: .alreadyAuthorized)
        }
        let remote = try #require(URL(string: "https://example.invalid/audio.wav"))
        await #expect(throws: OnDeviceSpeech.Failure.invalidAudio) {
            try await OnDeviceSpeech.transcribeLocalAudio(at: remote, authorization: .alreadyAuthorized)
        }
    }

    private func writePCM(to url: URL) throws {
        let format = try #require(AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 16_000, channels: 1, interleaved: true))
        let buffer = try #require(AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 256))
        buffer.frameLength = 256
        let samples = try #require(buffer.int16ChannelData?.pointee)
        samples.update(repeating: 0, count: Int(buffer.frameLength))
        let file = try AVAudioFile(forWriting: url, settings: format.settings, commonFormat: .pcmFormatInt16, interleaved: true)
        try file.write(from: buffer)
    }
}
