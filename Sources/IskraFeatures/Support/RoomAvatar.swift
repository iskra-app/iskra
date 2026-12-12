import IskraCore
import IskraDesign
import SwiftUI

/// The face beside a conversation.
///
/// Three answers, in order, and the order is the whole of it:
///
/// - the room's own picture, when somebody set one;
/// - the people in it, when it is a group and the server has named a few — the cluster below;
/// - one stand-in for the room itself, which is initials or a creature depending on the switch.
///
/// A personal chat never reaches the middle case, because it has already borrowed the other
/// person's picture and the other person's seed a layer down in `RoomSummary` — the face beside
/// a chat with Аня is Аня's, in every form it can take.
struct RoomAvatar: View {
    let name: String
    let url: String?
    let size: CGFloat
    var shape: AvatarShape = .circle
    /// What a stand-in creature for the *room* is computed from. See `RoomSummary.avatarSeed`.
    var seed: String?
    /// The few members the server names as a description of this room. Empty for anything that
    /// is not a group.
    var faces: [RoomFace] = []

    @Environment(\.currentUserID) private var currentUserID
    @Environment(\.currentUserName) private var currentUserName
    @Environment(\.currentUserAvatarURL) private var currentUserAvatarURL

    var body: some View {
        if url == nil, !faces.isEmpty {
            FaceCluster(faces: cluster, size: size, shape: shape)
        } else {
            Avatar(name: name, url: url, size: size, shape: shape, seed: seed, usesMixedMode: !faces.isEmpty)
        }
    }

    private var cluster: [RoomFace] {
        guard !currentUserID.isEmpty else { return Array(faces.prefix(5)) }
        let me = RoomFace(id: currentUserID,
                          name: currentUserName.isEmpty ? currentUserID : currentUserName,
                          avatarURL: currentUserAvatarURL)
        return Array(faces.filter { $0.id != currentUserID }.prefix(4)) + [me]
    }
}

/// The same group fits in the list, toolbar and profile header.
private struct FaceCluster: View {
    let faces: [RoomFace]
    let size: CGFloat
    let shape: AvatarShape
    @TextScale private var textScale
    @Environment(\.colorScheme) private var colorScheme

    private var places: [(CGFloat, CGFloat)] {
        switch faces.count {
        case 1: [(0.5, 0.5)]
        case 2: [(0.34, 0.39), (0.66, 0.61)]
        case 3: [(0.5, 0.31), (0.31, 0.62), (0.69, 0.62)]
        case 4: [(0.32, 0.32), (0.68, 0.32), (0.32, 0.68), (0.68, 0.68)]
        default: [(0.35, 0.28), (0.65, 0.28), (0.24, 0.55), (0.76, 0.55), (0.5, 0.71)]
        }
    }

    var body: some View {
        let diameter = size * textScale
        let fraction: CGFloat = [0.65, 0.55, 0.49, 0.44, 0.38][faces.count - 1]
        ZStack {
            Color(white: colorScheme == .dark ? 0.23 : 0.87)
            ForEach(Array(zip(faces, places)), id: \.0.id) { face, place in
                Avatar(name: face.name, url: face.avatarURL, size: size * fraction,
                       seed: face.id, usesMixedMode: true)
                    .position(x: diameter * place.0, y: diameter * place.1)
            }
        }
        .frame(width: diameter, height: diameter)
        .clipShape(AvatarOutline(shape: shape))
        .accessibilityHidden(true)
    }
}
