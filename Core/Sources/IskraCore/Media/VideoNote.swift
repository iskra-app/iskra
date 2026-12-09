#if !ISKRA_X_STANDALONE || DEBUG
import Foundation
#if !ISKRA_X_STANDALONE
import MatrixRustSDK
#endif

/// Round video messages — the thing Telegram calls a "circle".
///
/// ## Why these are recognised by shape rather than by a flag
///
/// Matrix has no round-video event type, and no MSC proposes one. The obvious move
/// would be to send `m.video` with a custom field like `app.iskra.video_note: true`
/// and read it back. We deliberately do not, and the reason is worth keeping:
///
/// Setting a custom field means building the event by hand, which means calling
/// `Client.uploadMedia` and `Room.sendRaw` instead of `Timeline.sendVideo`. But
/// `uploadMedia` returns a plain `mxc://` URI — it does *not* encrypt the file. In
/// an encrypted room the SDK's `sendVideo` performs attachment encryption (AES-CTR,
/// with the key travelling inside the encrypted event); `uploadMedia` + `sendRaw`
/// would upload the user's face to the homeserver in the clear. Reimplementing
/// attachment encryption to work around that is exactly the kind of hand-rolled
/// crypto that has no place in this app.
///
/// So we send a perfectly ordinary `m.video` through the SDK, which encrypts it
/// properly, and we make it *recognisably* a video note: exactly square, and at most
/// 60 seconds. On receipt we detect those two properties.
///
/// The trade-off, stated plainly: a square clip under a minute sent by another
/// client will render as a circle here, and our circles render as ordinary square
/// videos in Element and other clients. Both are cosmetic. Neither leaks anything.
public enum VideoNote {
    /// The cap the recorder enforces and the detector trusts.
    public static let maximumDuration: TimeInterval = 60

    /// Video notes are recorded square so they can be masked to a circle without
    /// cropping surprises.
    public static let captureDimension = 480

    /// How much a video note is compressed, expressed the only way that survives a change of
    /// resolution: bits per pixel of frame, per second.
    ///
    /// A minute of camera is the largest thing this app sends without being asked to, and until
    /// this existed nobody was asking how large. The take went to disk at whatever the encoder
    /// felt like for a 1080p frame — a good ten megabits a second — and was then re-encoded at
    /// "highest quality" down to a circle 480 points across, which is a lot of work to arrive at
    /// a file several times bigger than the picture in it deserves. On a phone that is the
    /// user's own data going up, and on the far side somebody's data coming down, for a clip of
    /// a face in a small round window.
    ///
    /// A tenth of a bit per pixel is the usual working figure for H.264 at ordinary frame rates
    /// — visibly clean on a talking head, which is the only thing this ever points at. At the
    /// 480-point square that is about 700 kbit/s, so a full sixty seconds arrives at around five
    /// megabytes instead of thirty.
    public static let bitsPerPixel: Double = 0.1

    /// The frame rate everything here is written and exported at. The composition says so too —
    /// see `SquareVideoExporter` — and the bit rate below is worked out against it.
    public static let frameRate = 30

    /// What a frame of this size is worth, in bits per second.
    public static func bitRate(width: Int, height: Int) -> Int {
        Int(Double(width * height) * bitsPerPixel * Double(frameRate))
    }

    #if !ISKRA_X_STANDALONE
    static func isVideoNote(_ content: VideoMessageContent) -> Bool {
        guard let info = content.info,
              let width = info.width,
              let height = info.height,
              let duration = info.duration
        else { return false }

        return width == height && width > 0 && duration <= maximumDuration
    }
    #endif
}
#endif
