//  The SwiftUI side of the blobatar port. The generator it draws is ported from blobatar
//  (https://blobatar.dev), MIT licence, Copyright (c) 2026 Alain. See Licenses/blobatar.txt.

import SwiftUI

/// Draws the creature a seed comes out as.
///
/// One `Canvas` and a handful of filled paths — no image decoding, no SVG parsing, no network.
/// Cheap enough to put in every row of a scrolling list, which is exactly where it goes.
public struct BlobatarView: View {
    /// The string the face is computed from. An identifier, not a display name — see `Blobatar`.
    public let seed: String
    public let backdrop: Blobatar.Backdrop

    public init(seed: String, backdrop: Blobatar.Backdrop = .circle) {
        self.seed = seed
        self.backdrop = backdrop
    }

    @Environment(\.colorScheme) private var colorScheme

    public var body: some View {
        Canvas { context, size in
            let drawing = BlobatarCache.shared.drawing(for: seed, backdrop: backdrop)
            let side = min(size.width, size.height)
            context.withCGContext { cg in
                cg.translateBy(x: (size.width - side) / 2, y: (size.height - side) / 2)
                cg.scaleBy(x: side / 100, y: side / 100)
                drawing.draw(in: cg, dark: colorScheme == .dark)
            }
        }
        .accessibilityHidden(true)
    }
}

/// The creatures already worked out.
///
/// A blobatar costs a hash and some trigonometry, which is nothing — until a chat list redraws
/// forty rows a frame while it scrolls and every one of them recomputes the same face. Bounded,
/// because a long-lived session sees a lot of senders and this is a convenience, not a store.
@MainActor
final class BlobatarCache {
    static let shared = BlobatarCache()

    private var drawings: [String: BlobatarDrawing] = [:]
    private var order: [String] = []
    private let limit = 512

    /// The creature and the size it is drawn at. Both are cached, and the second is the reason
    /// this is worth caching at all now: measuring how far a figure reaches means walking every
    /// path in it, which is cheap once and wasteful forty times a frame.
    func drawing(for seed: String, backdrop: Blobatar.Backdrop) -> BlobatarDrawing {
        let key = "\(backdrop)\u{0}\(seed)"
        if let cached = drawings[key] { return cached }

        let drawing = BlobatarDrawing(seed: seed, backdrop: backdrop)
        drawings[key] = drawing
        order.append(key)
        if order.count > limit {
            drawings.removeValue(forKey: order.removeFirst())
        }
        return drawing
    }
}
