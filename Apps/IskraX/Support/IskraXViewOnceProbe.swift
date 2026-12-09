#if DEBUG
import CoreGraphics
import Foundation
import ImageIO
import SwiftUI
import UniformTypeIdentifiers

/// Synthetic screen lifecycle proof. This entry point opens no account, store, or file.
@MainActor
enum IskraXViewOnceProbe {
    nonisolated static func runAndExit() -> Never {
        Task { @MainActor in
            do {
                try run()
                print("Iskra X view-once image: bounded in-memory PNG rendered through SwiftUI")
                print("Iskra X view-once image: dismiss, lock, inactive, background and scope change cleared frame and refused late decode")
                exit(0)
            } catch let failure as CheckFailure {
                print("Iskra X view-once image: failed at \(failure.check)")
                exit(1)
            } catch {
                print("Iskra X view-once image: verification failed")
                exit(1)
            }
        }
        Task.detached {
            try? await Task.sleep(for: .seconds(15))
            print("Iskra X view-once image: timed out")
            exit(2)
        }
        while true { RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.1)) }
    }

    private struct CheckFailure: Error {
        let check: String
    }

    private enum Boundary: String, CaseIterable {
        case dismiss, lock, inactive, background, scopeChange

        @MainActor
        func deliver(to session: FrameSession, through notifications: NotificationCenter) {
            switch self {
            case .dismiss: session.dismissed()
            case .lock: session.lockChanged(true)
            case .inactive: session.sceneChanged(.inactive)
            case .background: session.sceneChanged(.background)
            case .scopeChange: notifications.post(name: IskraXAccountClient.mediaScopeChange, object: nil)
            }
        }
    }

    @MainActor
    private final class FrameSession {
        private enum State {
            case ready, decoding(UUID), displaying(CGImage), spent
        }

        private var state: State = .ready

        var image: CGImage? {
            if case .displaying(let image) = state { image } else { nil }
        }

        func beginDecode() -> UUID? {
            guard case .ready = state else { return nil }
            let ticket = UUID()
            state = .decoding(ticket)
            return ticket
        }

        func show(_ image: CGImage, ticket: UUID) -> Bool {
            guard case .decoding(let expected) = state, ticket == expected else { return false }
            state = .displaying(image)
            return true
        }

        func dismissed() { state = .spent }

        func lockChanged(_ locked: Bool) {
            if locked { dismissed() }
        }

        func sceneChanged(_ phase: ScenePhase) {
            if phase != .active { dismissed() }
        }
    }

    private struct Surface: View {
        let image: CGImage?

        var body: some View {
            ZStack {
                Color.black
                if let image {
                    Image(decorative: image, scale: 1)
                        .resizable()
                        .interpolation(.none)
                }
            }
            .frame(width: 32, height: 32)
        }
    }

    private static let maximumInput = 64 * 1024
    private static let maximumDimension = 64

    private static func run() throws {
        let png = try fixturePNG()
        guard decode(Data(repeating: 0, count: maximumInput + 1)) == nil,
              decode(Data(png.prefix(12))) == nil,
              decode(try fixturePNG(width: maximumDimension + 1)) == nil else {
            throw CheckFailure(check: "decode limits")
        }
        let notifications = NotificationCenter()
        for boundary in Boundary.allCases {
            for frameAlreadyShown in [true, false] {
                let session = FrameSession()
                let observer = notifications.addObserver(forName: IskraXAccountClient.mediaScopeChange,
                                                         object: nil, queue: .main) { [weak session] _ in
                    MainActor.assumeIsolated { session?.dismissed() }
                }
                defer { notifications.removeObserver(observer) }
                guard let ticket = session.beginDecode(), session.beginDecode() == nil else {
                    throw CheckFailure(check: "single viewer ticket")
                }
                if frameAlreadyShown {
                    guard let image = decode(png), session.show(image, ticket: ticket),
                          try drawsPhoto(session) else { throw CheckFailure(check: "before \(boundary.rawValue)") }
                    session.lockChanged(false)
                    session.sceneChanged(.active)
                    guard try drawsPhoto(session) else { throw CheckFailure(check: "active unlocked frame") }
                }
                boundary.deliver(to: session, through: notifications)
                session.lockChanged(false)
                session.sceneChanged(.active)
                guard let delayed = decode(png), session.image == nil, !session.show(delayed, ticket: ticket),
                      session.beginDecode() == nil, try isBlack(session) else {
                    throw CheckFailure(check: "after \(boundary.rawValue)")
                }
            }
        }
    }

    private static func fixturePNG(width: Int = 32) throws -> Data {
        let color = CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB()
        guard let raster = CGContext(data: nil, width: width, height: 32, bitsPerComponent: 8,
                                     bytesPerRow: 0, space: color, bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue) else {
            throw CheckFailure(check: "make raster")
        }
        raster.setFillColor(red: 0.12, green: 0.74, blue: 0.28, alpha: 1)
        raster.fill(CGRect(x: 0, y: 0, width: width, height: 32))
        let data = NSMutableData()
        guard let image = raster.makeImage(),
              let encoder = CGImageDestinationCreateWithData(data, UTType.png.identifier as CFString, 1, nil) else {
            throw CheckFailure(check: "encode synthetic PNG")
        }
        CGImageDestinationAddImage(encoder, image, nil)
        guard CGImageDestinationFinalize(encoder) else { throw CheckFailure(check: "finish synthetic PNG") }
        return data as Data
    }

    private static func decode(_ data: Data) -> CGImage? {
        guard (1...maximumInput).contains(data.count) else { return nil }
        let options = [kCGImageSourceShouldCache as String: false] as CFDictionary
        guard let source = CGImageSourceCreateWithData(data as CFData, options),
              CGImageSourceGetType(source) as String? == UTType.png.identifier,
              CGImageSourceGetCount(source) == 1, CGImageSourceGetStatus(source) == .statusComplete,
              let props = CGImageSourceCopyPropertiesAtIndex(source, 0, options) as? [String: Any],
              let width = props[kCGImagePropertyPixelWidth as String] as? Int,
              let height = props[kCGImagePropertyPixelHeight as String] as? Int,
              (1...maximumDimension).contains(width), (1...maximumDimension).contains(height) else { return nil }
        return CGImageSourceCreateImageAtIndex(source, 0, options)
    }

    private static func drawsPhoto(_ session: FrameSession) throws -> Bool {
        let pixel = try sample(session)
        return pixel[0] < 60 && pixel[1] > 170 && (50...100).contains(pixel[2]) && pixel[3] == 255
    }

    private static func isBlack(_ session: FrameSession) throws -> Bool {
        let pixel = try sample(session)
        return pixel == [0, 0, 0, 255]
    }

    private static func sample(_ session: FrameSession) throws -> [UInt8] {
        let renderer = ImageRenderer(content: Surface(image: session.image))
        renderer.scale = 1
        guard let rendered = renderer.cgImage, let sample = rendered.cropping(to: CGRect(x: 16, y: 16, width: 1, height: 1)) else {
            throw CheckFailure(check: "SwiftUI pixel capture")
        }
        var pixel = [UInt8](repeating: 0, count: 4)
        let drew = pixel.withUnsafeMutableBytes { bytes in
            guard let context = CGContext(data: bytes.baseAddress, width: 1, height: 1, bitsPerComponent: 8,
                                          bytesPerRow: 4, space: CGColorSpaceCreateDeviceRGB(),
                                          bitmapInfo: CGBitmapInfo.byteOrder32Big.rawValue | CGImageAlphaInfo.premultipliedLast.rawValue) else {
                return false
            }
            context.draw(sample, in: CGRect(x: 0, y: 0, width: 1, height: 1))
            return true
        }
        guard drew else { throw CheckFailure(check: "read SwiftUI pixel") }
        return pixel
    }
}
#endif
