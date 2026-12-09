import SwiftUI

/// The two silhouettes an avatar can wear. A round one is a person or an ordinary chat; a
/// square-cornered one is a space — so a space is told apart from a conversation at a glance, before
/// a single word is read.
enum AvatarShape {
    case circle
    case roundedSquare
}

/// The outline of an avatar of either shape, at whatever size it is drawn. A space's corners are
/// rounded at a fixed fraction of its size, so the square scales with the face and never turns
/// into a sharp-cornered tile at the large accessibility sizes.
struct AvatarOutline: Shape {
    let shape: AvatarShape

    func path(in rect: CGRect) -> Path {
        switch shape {
        case .circle:
            Circle().path(in: rect)
        case .roundedSquare:
            RoundedRectangle(cornerRadius: rect.width * 0.28, style: .continuous).path(in: rect)
        }
    }
}
