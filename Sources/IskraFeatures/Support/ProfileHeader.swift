import IskraCore
import SwiftUI
import IskraDesign

/// The top of a profile: a large round picture, the name under it, and one quiet line under
/// that saying which account or how many people this is.
///
/// The same three things in the same arrangement for a person and for a room, because they are
/// the same question — *who is this* — and answering it two different ways on two screens is how
/// an app starts to look assembled rather than designed.
///
/// Nothing here is editable, and that is the change this header made. Both screens used to put a
/// text field where the name is and hang a menu off the picture, so the profile was permanently
/// half in edit mode: a name you could delete by leaning on the screen, and a picture that opened
/// a menu when you only wanted a closer look. The pencil in the corner moved both of those to a
/// screen you have to mean to open — see `ProfileEditView` and `RoomEditView`.
struct ProfileHeader: View {
    let name: String
    /// The `mxc://` URL, or nil — `Avatar` draws the initials either way.
    let avatarURL: String?
    /// A Matrix ID under a person, a count of people under a room. Nil when there is nothing
    /// worth saying: an empty line under the name leaves the name looking as though it lost
    /// something.
    var subtitle: String?
    var shape: AvatarShape = .circle
    /// What a generated stand-in face is computed from — a Matrix user ID, or a room ID. Nil
    /// where one would make no sense, which is a space. See `Avatar`.
    var seed: String?
    /// Whether the line underneath is the kind of thing somebody opened this screen to copy.
    /// A Matrix ID is; "12 participants" is not, and a count that highlights under a long press
    /// is a small piece of nonsense.
    var isSubtitleSelectable = false
    /// A group's faces, drawn as the same cluster the chat list shows. Empty for a person, and for
    /// the settings screen, where the header is the user's own.
    var faces: [RoomFace] = []
    /// One small line under everything else — whether a chat is encrypted. Nil on the screens that
    /// have nothing of the kind to say, which is a person's own settings.
    var note: LocalizedStringResource?
    var noteIcon: String?
    /// The icon's colour: grey for the ordinary state, a warning colour for the one worth noticing.
    var noteTint: Color = .secondary

    /// The picture, opened full screen — Telegram's: a tap on the portrait shows the photograph
    /// itself rather than the circle cut out of it. Only where there is a photograph; initials and
    /// a drawn creature have nothing more to show.
    @State private var opened: MediaItem?

    private var picture: MediaItem? {
        guard let avatarURL, let attachment = Attachment.picture(url: avatarURL) else { return nil }
        return MediaItem(id: avatarURL, attachment: attachment, kind: .photo,
                         sender: name, timestamp: .now)
    }

    var body: some View {
        ProfileHeaderLayout(name: name, subtitle: subtitle, isSubtitleSelectable: isSubtitleSelectable,
                            note: note, noteIcon: noteIcon, noteTint: noteTint) {
            RoomAvatar(name: name, url: avatarURL, size: Theme.Size.avatarProfile, shape: shape,
                       seed: seed, faces: faces)
                .contentShape(.circle)
                .onTapGesture {
                    if let picture { opened = picture }
                }
            .mediaViewer(item: $opened) { item in
                MediaPager(items: [item], startIndex: 0)
            }
        }
    }
}
