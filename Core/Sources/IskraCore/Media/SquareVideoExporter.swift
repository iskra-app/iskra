#if !ISKRA_X_STANDALONE || DEBUG
import Foundation
import AVFoundation
#if targetEnvironment(simulator)
import CoreImage
#endif

/// Crops a recorded clip to a perfect square, and blacks out the corners.
///
/// This is not cosmetic. A video note is recognised on the receiving side by being
/// exactly square and under a minute — see `VideoNote` for why it cannot simply be
/// tagged with a custom field. So "roughly square" is not good enough: if the file
/// comes off the camera as 1080×1920 and we merely *display* it in a circle, everyone
/// else sees a portrait video, and our own client would not recognise it on the way
/// back either. The bytes have to be square.
///
/// ## Why the corners are painted out rather than merely hidden
///
/// The circle the app draws is a mask on a *player*: the pixels outside it are still in
/// the file, and every other Matrix client shows them. What is in those corners is the
/// room the person is sitting in — the part of the frame they never looked at, because
/// the viewfinder they were framing themselves in was round. So the corners go into the
/// file black, and what was never meant to be sent is not sent.
///
/// They are black and not transparent because H.264 in an MP4 carries no alpha channel,
/// and the one format that would (HEVC with alpha) plays almost nowhere outside Apple.
/// A colour is the only option a corner has.
public enum SquareVideoExporter {
    public enum Failure: Error {
        case noVideoTrack
        case exportFailed(Error?)
    }

    /// The blacked-out corners are cut by a circle slightly *wider* than the frame, so the
    /// black never reaches the edge of the circle the app itself masks the player with.
    ///
    /// If the two circles were the same size they would fight: the video is scaled to
    /// whatever diameter the bubble gives it, the edges of both are antialiased, and the
    /// black would show as a dark fringe biting into our own mask. Oversizing it puts the
    /// black strictly out in the corners, where nothing of ours ever draws — the four
    /// corner points sit at 0.707 of the side from the centre, so a circle of radius 0.52
    /// still leaves them well covered.
    private static let maskOvershoot: CGFloat = 1.04

    /// Centre-crops `url` to a square, paints its corners black, and writes a new file.
    /// Returns its location.
    ///
    /// The caller owns the result and should delete it once it has been sent: in an
    /// encrypted room this is plaintext video sitting in a temporary directory.
    public static func square(_ url: URL, side: Int = VideoNote.captureDimension) async throws -> URL {
        let destination = URL.temporaryDirectory.appending(component: "\(UUID().uuidString).mp4")
        return try await square(url, side: side, destination: destination, report: { _ in })
    }

    #if DEBUG && ISKRA_X_STANDALONE
    static func probeSquare(_ url: URL, destination: URL, report: @escaping @Sendable (String) -> Void) async throws -> URL {
        try await square(url, side: VideoNote.captureDimension, destination: destination, report: report)
    }
    #endif

    private static func square(_ url: URL, side: Int, destination: URL,
                               report: @escaping @Sendable (String) -> Void) async throws -> URL {
        report("square read track")
        let asset = AVURLAsset(url: url)

        guard let track = try await asset.loadTracks(withMediaType: .video).first else {
            throw Failure.noVideoTrack
        }

        report("square source geometry")
        let naturalSize = try await track.load(.naturalSize)
        let preferredTransform = try await track.load(.preferredTransform)

        // The camera records in its own orientation and describes the rest with a
        // transform. Applying it first means we crop what the user actually saw, not
        // what the sensor happened to store.
        let oriented = naturalSize.applying(preferredTransform)
        let width = abs(oriented.width)
        let height = abs(oriented.height)
        let edge = min(width, height)

        // A track that claims no size — zero, or NaN, which a damaged file is entitled to say and
        // `AVFoundation` is entitled to repeat. Dividing by it gives an infinite scale, and an
        // infinite scale goes into a `CGAffineTransform` without complaint and comes out the other
        // end as an export that produces a file nobody can play. Refusing it here means the send
        // fails with a reason, which is what the caller already knows how to say.
        // Both dimensions, not only their minimum. `min` returns the finite operand when the other
        // is NaN, so a track that reports one good side and one NaN side slips past a guard that
        // checks `edge` alone — and then `width`/`height` carry the NaN straight into `centring`
        // below, producing the very NaN transform this guard exists to refuse.
        guard width.isFinite, height.isFinite, edge > 0 else {
            throw Failure.noVideoTrack
        }

        let output = CGSize(width: CGFloat(side), height: CGFloat(side))
        let composition: AVMutableVideoComposition
        #if targetEnvironment(simulator)
        // The Core Animation export stalled on the iOS simulator. Apply the same
        // centre crop and opaque circular mask in Core Image before encoding.
        report("square Core Image composition")
        composition = try await imageComposition(asset, size: output, report: report)
        #else
        let scale = CGFloat(side) / edge

        // Centre the square on the middle of the frame, then scale it to the output.
        let centring = CGAffineTransform(translationX: -(width - edge) / 2 * scale,
                                         y: -(height - edge) / 2 * scale)

        let layer = AVMutableVideoCompositionLayerInstruction(assetTrack: track)
        layer.setTransform(preferredTransform
                            .concatenating(CGAffineTransform(scaleX: scale, y: scale))
                            .concatenating(centring),
                           at: .zero)

        let instruction = AVMutableVideoCompositionInstruction()
        report("square source duration")
        instruction.timeRange = CMTimeRange(start: .zero, duration: try await asset.load(.duration))
        instruction.layerInstructions = [layer]

        report("square Core Animation composition")
        composition = AVMutableVideoComposition()
        composition.instructions = [instruction]
        composition.animationTool = corners(over: output)
        #endif
        composition.renderSize = output
        composition.frameDuration = CMTime(value: 1, timescale: CMTimeScale(VideoNote.frameRate))

        // Medium and not highest, which is not a shrug at quality — it is the one dial an
        // export session has. There is no bit-rate setting on it at all, so the choice is between
        // the preset that encodes a 480-point circle of somebody's face as though it were going
        // to be projected and the one that encodes it as though it were going to be watched on a
        // phone. The frames arriving here have already been written at the rate this app
        // considers right (see `VideoNote.bitsPerPixel`), and "highest" would spend several times
        // that putting them back together.
        //
        // The render size is the composition's, not the preset's: a preset only resizes an export
        // that has no video composition to say otherwise, and `SquareVideoExporterTests` pins the
        // output at exactly 480 x 480 precisely so that this line cannot quietly change the shape
        // of a video note — which is the one property the whole feature is recognised by.
        report("square open export session")
        guard let session = AVAssetExportSession(asset: asset, presetName: AVAssetExportPresetMediumQuality) else {
            throw Failure.exportFailed(nil)
        }
        session.videoComposition = composition

        do {
            report("square AVAssetExportSession.export")
            try await session.export(to: destination, as: .mp4)
        } catch {
            // A failed export can still have written part of a file — the user's face, in the
            // clear, in the temp directory. The caller's `defer` that sweeps the finished square
            // is only armed once this returns a URL, so on the throw nobody else deletes it.
            try? FileManager.default.removeItem(at: destination)
            throw Failure.exportFailed(error)
        }

        return destination
    }

    #if targetEnvironment(simulator)
    private static func imageComposition(_ asset: AVAsset, size: CGSize,
                                         report: @escaping @Sendable (String) -> Void) async throws -> AVMutableVideoComposition {
        let bounds = CGRect(origin: .zero, size: size)
        let center = CIVector(x: bounds.midX, y: bounds.midY)
        let radius = bounds.width * maskOvershoot / 2
        let black = CIImage(color: .black).cropped(to: bounds)
        let context = CIContext(options: [.useSoftwareRenderer: true])
        guard let gradient = CIFilter(name: "CIRadialGradient", parameters: [
            "inputCenter": center, "inputRadius0": radius - 0.5, "inputRadius1": radius + 0.5,
            "inputColor0": CIColor.white, "inputColor1": CIColor.black,
        ])?.outputImage else { throw Failure.exportFailed(nil) }
        let mask = gradient.cropped(to: bounds)
        return try await AVMutableVideoComposition.videoComposition(with: asset, applyingCIFiltersWithHandler: { request in
            report("square Core Image frame request")
            let source = request.sourceImage
            let extent = source.extent
            let edge = min(extent.width, extent.height)
            guard edge > 0, extent.midX.isFinite, extent.midY.isFinite,
                  extent.width.isFinite, extent.height.isFinite else {
                request.finish(with: Failure.noVideoTrack)
                return
            }
            let scale = bounds.width / edge
            let transform = CGAffineTransform(scaleX: scale, y: scale)
                .concatenating(CGAffineTransform(translationX: bounds.midX - extent.midX * scale,
                                                y: bounds.midY - extent.midY * scale))
            guard let masked = CIFilter(name: "CIBlendWithMask", parameters: [
                kCIInputImageKey: source.transformed(by: transform).cropped(to: bounds),
                kCIInputBackgroundImageKey: black, kCIInputMaskImageKey: mask,
            ])?.outputImage else { request.finish(with: Failure.exportFailed(nil)); return }
            request.finish(with: masked.cropped(to: bounds), context: context)
            report("square Core Image frame submitted")
        })
    }
    #else
    /// The black that fills everything outside the circle: one square path with a circular
    /// hole cut in it by the even-odd rule, laid over the video and rendered into every frame.
    ///
    /// The layers are handed to `AVVideoCompositionCoreAnimationTool`, which draws them for
    /// each frame during the export. Note that the video layer is *not* added to the parent
    /// here — `postProcessingAsVideoLayer:in:` does that itself, and adding it twice puts the
    /// picture on top of the mask.
    private static func corners(over size: CGSize) -> AVVideoCompositionCoreAnimationTool {
        let bounds = CGRect(origin: .zero, size: size)

        let video = CALayer()
        video.frame = bounds

        let parent = CALayer()
        parent.frame = bounds
        parent.addSublayer(video)

        let diameter = min(size.width, size.height) * maskOvershoot
        let hole = CGRect(x: (size.width - diameter) / 2,
                          y: (size.height - diameter) / 2,
                          width: diameter,
                          height: diameter)

        let path = CGMutablePath()
        path.addRect(bounds)
        path.addEllipse(in: hole)

        let mask = CAShapeLayer()
        mask.frame = bounds
        mask.path = path
        mask.fillRule = .evenOdd
        mask.fillColor = CGColor(red: 0, green: 0, blue: 0, alpha: 1)
        parent.addSublayer(mask)

        return AVVideoCompositionCoreAnimationTool(postProcessingAsVideoLayer: video, in: parent)
    }
    #endif
}
#endif
