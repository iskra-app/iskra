#if DEBUG
import AVFoundation
import Foundation
import Synchronization

/// Exercises the existing Matrix-independent writer and crop on synthetic buffers.
/// The probe never constructs a capture session or invokes an attachment API.
@MainActor
enum IskraXVideoNoteWriterProbe {
    static var wasRequested: Bool { CommandLine.arguments.contains("--probe-iskra-x-video-note-writer") }

    nonisolated static func runAndExit() -> Never {
        Task { @MainActor in await runInScene() }
        while true { RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.1)) }
    }

    static func runInScene() async -> Never {
        let progress = Progress()
        Task.detached {
            try? await Task.sleep(for: .seconds(45))
            let stage = progress.stage.withLock { $0 }
            print("Iskra X video note writer: timed out at \(stage)")
            exit(2)
        }
        do {
            try await run(progress: progress)
            print("Iskra X video note writer: synthetic format change, one duration cap, centre crop, black corners, AAC and cleanup verified")
            exit(0)
        } catch let failure as CheckFailure {
            print("Iskra X video note writer: failed at \(failure.check)")
            exit(1)
        } catch is TimeoutError {
            let stage = progress.stage.withLock { $0 }
            print("Iskra X video note writer: export deadline exceeded at \(stage)")
            exit(2)
        } catch SquareVideoExporter.Failure.exportFailed(let failure) {
            let stage = progress.stage.withLock { $0 }
            if let error = failure as NSError? {
                print("Iskra X video note writer: \(error.domain) \(error.code) at \(stage)")
            } else {
                print("Iskra X video note writer: export could not be configured at \(stage)")
            }
            exit(1)
        } catch {
            let stage = progress.stage.withLock { $0 }
            print("Iskra X video note writer: verification failed at \(stage)")
            exit(1)
        }
    }

    private struct CheckFailure: Error {
        let check: String
    }

    private enum Take: String, Sendable { case full, cancel, empty }

    private final class Caps: Sendable {
        let value = Mutex(0)
    }

    private final class Progress: Sendable {
        let stage = Mutex("startup")
    }

    private static func run(progress: Progress) async throws {
        let manager = FileManager.default
        let folder = manager.temporaryDirectory.appending(component: "Iskra-X-Video-Note-Probe-\(UUID())", directoryHint: .isDirectory)
        try manager.createDirectory(at: folder, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
        defer { try? manager.removeItem(at: folder) }
        let cancelled = folder.appending(component: "cancelled.mov")
        let empty = folder.appending(component: "empty.mov")
        let caps = Caps()
        guard try await write(.cancel, to: cancelled, caps: caps, progress: progress) == nil,
              try await write(.empty, to: empty, caps: caps, progress: progress) == nil,
              !manager.fileExists(atPath: cancelled.path), !manager.fileExists(atPath: empty.path) else {
            throw CheckFailure(check: "cancelled and empty takes")
        }
        let source = folder.appending(component: "synthetic.mov")
        guard try await write(.full, to: source, caps: caps, progress: progress) == source,
              caps.value.withLock({ $0 }) == 1 else {
            throw CheckFailure(check: "write and duration cap")
        }
        let original = AVURLAsset(url: source)
        progress.stage.withLock { $0 = "source tracks" }
        guard let sourceTrack = try await original.loadTracks(withMediaType: .video).first,
              try await sourceTrack.load(.naturalSize) == CGSize(width: 640, height: 480),
              try await original.load(.duration).seconds < 1.5,
              try await original.loadTracks(withMediaType: .audio).count == 1 else {
            throw CheckFailure(check: "source dimensions, cap and audio")
        }
        progress.stage.withLock { $0 = "square export" }
        let destination = folder.appending(component: "export.mp4")
        let square = try await withTimeout(.seconds(30)) {
            try await SquareVideoExporter.probeSquare(source, destination: destination) { stage in
                progress.stage.withLock { $0 = stage }
            }
        }
        defer { try? manager.removeItem(at: square) }
        let asset = AVURLAsset(url: square)
        progress.stage.withLock { $0 = "exported tracks" }
        guard let track = try await asset.loadTracks(withMediaType: .video).first,
              try await track.load(.naturalSize) == CGSize(width: 480, height: 480),
              let soundtrack = try await asset.loadTracks(withMediaType: .audio).first,
              let audioFormat = try await soundtrack.load(.formatDescriptions).first,
              CMFormatDescriptionGetMediaSubType(audioFormat) == kAudioFormatMPEG4AAC else {
            throw CheckFailure(check: "square dimensions and AAC track")
        }
        let generator = AVAssetImageGenerator(asset: asset)
        generator.requestedTimeToleranceBefore = .zero
        generator.requestedTimeToleranceAfter = CMTime(value: 3, timescale: 30)
        progress.stage.withLock { $0 = "pixel decode" }
        let first = try await generator.image(at: CMTime(value: 4, timescale: 30)).image
        let second = try await generator.image(at: CMTime(value: 23, timescale: 30)).image
        guard try brightness(of: first, x: 4, y: 4) < 16,
              try brightness(of: second, x: 4, y: 4) < 16,
              try (60...125).contains(brightness(of: first, x: 240, y: 240)),
              try (60...125).contains(brightness(of: first, x: 12, y: 240)),
              try (60...125).contains(brightness(of: first, x: 468, y: 240)),
              try (60...125).contains(brightness(of: first, x: 240, y: 6)),
              try brightness(of: second, x: 240, y: 240) > 140 else {
            throw CheckFailure(check: "decoded round mask and second frame format")
        }
        progress.stage.withLock { $0 = "cleanup" }
        try manager.removeItem(at: square)
        try manager.removeItem(at: folder)
        guard !manager.fileExists(atPath: square.path), !manager.fileExists(atPath: folder.path) else {
            throw CheckFailure(check: "synthetic file cleanup")
        }
    }

    private nonisolated static func write(_ take: Take, to url: URL, caps: Caps, progress: Progress) async throws -> URL? {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<URL?, any Error>) in
            DispatchQueue(label: "wtf.iskra.x.video-note.probe.frames").async {
                progress.stage.withLock { $0 = "\(take.rawValue) writer setup" }
                let settings: [String: Any] = [
                    AVFormatIDKey: kAudioFormatMPEG4AAC, AVSampleRateKey: 44_100,
                    AVNumberOfChannelsKey: 1, AVEncoderBitRateKey: 64_000,
                ]
                guard let writer = VideoNoteWriter(url: url, audioSettings: settings, onCap: {
                    caps.value.withLock { $0 += 1 }
                }) else {
                    continuation.resume(throwing: CheckFailure(check: "create writer"))
                    return
                }
                do {
                    if take != .empty {
                        progress.stage.withLock { $0 = "\(take.rawValue) video frames" }
                        for index in 0..<(take == .cancel ? 5 : 30) {
                            let wide = index < 15
                            let stamp = CMTime(value: Int64(index), timescale: 30)
                            writer.append(video: try frame(width: wide ? 640 : 480, height: wide ? 480 : 640,
                                                           value: wide ? 92 : 182, sideStripes: wide, at: stamp))
                            Thread.sleep(forTimeInterval: 0.004)
                        }
                    }
                    if take == .cancel {
                        progress.stage.withLock { $0 = "cancel writing" }
                        writer.cancel()
                        continuation.resume(returning: nil)
                        return
                    }
                    if take == .full {
                        progress.stage.withLock { $0 = "audio and duration cap" }
                        writer.append(audio: try silence())
                        for offset in 0...1 {
                            let time = CMTime(seconds: VideoNote.maximumDuration + Double(offset), preferredTimescale: 30)
                            writer.append(video: try frame(width: 640, height: 480, value: 255, at: time))
                        }
                    }
                    progress.stage.withLock { $0 = "\(take.rawValue) finish writing" }
                    writer.finish { continuation.resume(returning: $0) }
                } catch {
                    writer.cancel()
                    continuation.resume(throwing: error)
                }
            }
        }
    }

    private nonisolated static func frame(width: Int, height: Int, value: UInt8, sideStripes: Bool = false,
                                          at time: CMTime) throws -> CMSampleBuffer {
        var pixelBuffer: CVPixelBuffer?
        guard CVPixelBufferCreate(nil, width, height, kCVPixelFormatType_32BGRA, nil, &pixelBuffer) == kCVReturnSuccess,
              let pixelBuffer, CVPixelBufferLockBaseAddress(pixelBuffer, []) == kCVReturnSuccess else {
            throw CheckFailure(check: "create synthetic pixels")
        }
        if let bytes = CVPixelBufferGetBaseAddress(pixelBuffer) {
            let stride = CVPixelBufferGetBytesPerRow(pixelBuffer)
            memset(bytes, Int32(value), stride * height)
            // A stretched landscape frame would keep these bright exterior strips.
            if sideStripes {
                for row in 0..<height {
                    memset(bytes.advanced(by: row * stride), 220, 4 * 64)
                    memset(bytes.advanced(by: row * stride + 4 * (width - 64)), 220, 4 * 64)
                }
            }
        }
        CVPixelBufferUnlockBaseAddress(pixelBuffer, [])
        var description: CMVideoFormatDescription?
        let format = CMVideoFormatDescriptionCreateForImageBuffer(allocator: nil, imageBuffer: pixelBuffer,
                                                                  formatDescriptionOut: &description)
        guard format == noErr, let description else { throw CheckFailure(check: "describe pixels") }
        var timing = CMSampleTimingInfo(duration: CMTime(value: 1, timescale: 30), presentationTimeStamp: time, decodeTimeStamp: .invalid)
        var sample: CMSampleBuffer?
        let result = CMSampleBufferCreateReadyWithImageBuffer(allocator: nil, imageBuffer: pixelBuffer,
                                                              formatDescription: description, sampleTiming: &timing, sampleBufferOut: &sample)
        guard result == noErr, let sample else { throw CheckFailure(check: "make video sample") }
        return sample
    }

    private nonisolated static func silence() throws -> CMSampleBuffer {
        var asbd = AudioStreamBasicDescription(mSampleRate: 44_100, mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked,
            mBytesPerPacket: 2, mFramesPerPacket: 1, mBytesPerFrame: 2, mChannelsPerFrame: 1, mBitsPerChannel: 16, mReserved: 0)
        var description: CMAudioFormatDescription?
        guard CMAudioFormatDescriptionCreate(allocator: nil, asbd: &asbd, layoutSize: 0, layout: nil, magicCookieSize: 0,
                                              magicCookie: nil, extensions: nil, formatDescriptionOut: &description) == noErr,
              let description else { throw CheckFailure(check: "describe synthetic audio") }
        let samples = 44_100
        var block: CMBlockBuffer?
        guard CMBlockBufferCreateWithMemoryBlock(allocator: nil, memoryBlock: nil, blockLength: samples * 2, blockAllocator: nil,
            customBlockSource: nil, offsetToData: 0, dataLength: samples * 2, flags: kCMBlockBufferAssureMemoryNowFlag,
            blockBufferOut: &block) == noErr, let block,
              CMBlockBufferFillDataBytes(with: 0, blockBuffer: block, offsetIntoDestination: 0, dataLength: samples * 2) == noErr else {
            throw CheckFailure(check: "make synthetic PCM")
        }
        var sample: CMSampleBuffer?
        guard CMAudioSampleBufferCreateReadyWithPacketDescriptions(allocator: nil, dataBuffer: block, formatDescription: description,
            sampleCount: samples, presentationTimeStamp: .zero, packetDescriptions: nil, sampleBufferOut: &sample) == noErr,
            let sample else { throw CheckFailure(check: "make audio sample") }
        return sample
    }

    private static func brightness(of image: CGImage, x: Int, y: Int) throws -> Int {
        guard let cropped = image.cropping(to: CGRect(x: x, y: y, width: 1, height: 1)) else {
            throw CheckFailure(check: "crop decoded pixel")
        }
        var pixel = [UInt8](repeating: 0, count: 4)
        let drew = pixel.withUnsafeMutableBytes { bytes in
            guard let context = CGContext(data: bytes.baseAddress, width: 1, height: 1, bitsPerComponent: 8,
                bytesPerRow: 4, space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return false }
            context.draw(cropped, in: CGRect(x: 0, y: 0, width: 1, height: 1))
            return true
        }
        guard drew else { throw CheckFailure(check: "read decoded pixel") }
        return (Int(pixel[0]) + Int(pixel[1]) + Int(pixel[2])) / 3
    }
}
#endif
