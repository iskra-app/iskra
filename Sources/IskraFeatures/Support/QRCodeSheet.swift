import SwiftUI
import IskraCore
import IskraDesign

/// A face, a name and a code to point a camera at — yours from settings, a person's or a public
/// room's from its info screen. A white card held up to the viewer, after Threads' invitation:
/// it holds its place as the phone turns (on a Mac, it sways a little by itself), turns under a
/// finger to show the spark on its back, and a rainbow comes up across it as it tilts.
///
/// What the code holds is an `s.iskra.wtf` link, not the bare ID — see `MatrixLink`, which is
/// where that choice is argued. The ID is written under the code as well, for the person standing next
/// to you who would rather type it.
struct QRCodeSheet: View {
    let name: String
    /// The Matrix ID or the room's address, written out under the code.
    let subtitle: String
    let avatarURL: String?
    var seed: String?
    var shape: AvatarShape = .circle
    let link: MatrixLink

    @Environment(\.mediaLoader) private var loader
    @AppStorage(BetaFeatures.blobatarKey, store: BetaFeatures.faceStore) private var blobatarEnabled = BetaFeatures.blobatarByDefault
    @AppStorage(BetaFeatures.forceBlobatarKey, store: BetaFeatures.faceStore) private var forceBlobatar = BetaFeatures.forceBlobatarByDefault
    @State private var avatar: Image?

    var body: some View {
        ProfileQRCodeSheet(name: name, subtitle: subtitle, payload: link.url.absoluteString) {
            face
        }
        .task(id: avatarURL) { await loadAvatar() }
    }

    private var face: QRCardFace {
        QRCardFace(name: name, picture: avatar, seed: seed, shape: shape,
                   blobatarEnabled: blobatarEnabled, forceBlobatar: forceBlobatar)
    }

    /// From the avatar cache when the face was on screen a moment ago — it nearly always was, on
    /// the profile this sheet was opened from — and from the server otherwise. Not at all when a
    /// creature is going to be drawn over it: see `Avatar.load`.
    private func loadAvatar() async {
        guard let avatarURL, !(forceBlobatar && blobatarEnabled && seed != nil) else { return }
        if let cached = AvatarCache.shared.image(for: avatarURL) {
            avatar = cached
            return
        }
        guard let loader,
              let data = try? await loader.avatar(url: avatarURL, size: Int(Theme.Size.qrCardFace * 3)),
              let loaded = Image(mediaData: data) else { return }
        AvatarCache.shared.store(loaded, for: avatarURL)
        avatar = loaded
    }
}

extension QRCodeSheet {
    /// The front of the card, flat, as a picture — a `CGImage`, so a test can read the code back
    /// out of it. White whatever the appearance, because a QR code on a dark background is one a
    /// camera may not read, and transparent past the rounded corners, so it is a card wherever it
    /// lands and not a white rectangle.
    @MainActor
    static func card(name: String, subtitle: String, link: MatrixLink, face: QRCardFace,
                     holo: Holo = .resting) -> CGImage? {
        renderQRCodeCard(name: name, subtitle: subtitle, payload: link.url.absoluteString, holo: holo) { face }
    }
}

/// The face at the top of the card: the picture, the creature or the initials, by the same rule as
/// `Avatar` — but drawn from what it is handed, so the renderer that makes the shared picture sees
/// the same face as the screen.
struct QRCardFace: View {
    let name: String
    let picture: Image?
    let seed: String?
    let shape: AvatarShape
    let blobatarEnabled: Bool
    let forceBlobatar: Bool

    var body: some View {
        let outline = AvatarOutline(shape: shape)
        let creature = Avatar.drawsBlobatar(enabled: blobatarEnabled, forced: forceBlobatar,
                                            seed: seed, hasPicture: picture != nil)
        outline
            .fill(creature ? AnyShapeStyle(.clear) : AnyShapeStyle(.quaternary))
            .overlay {
                if creature, let seed {
                    BlobatarView(seed: seed)
                } else if let picture {
                    picture
                        .resizable()
                        .scaledToFill()
                        .clipShape(outline)
                } else {
                    Text(Initials.of(name))
                        .font(.system(size: Theme.Size.qrCardFace * 0.4, weight: .medium))
                        .foregroundStyle(.secondary)
                }
            }
            .frame(width: Theme.Size.qrCardFace, height: Theme.Size.qrCardFace)
            .accessibilityHidden(true)
    }
}

/// Where a link — scanned, tapped, opened from another app — leads: a person's page, or a room
/// to step into.
///
/// Never straight into a room. A QR code is somebody else's choice of where to send you, and
/// joining is visible to everyone already there; so a room is shown first, with what the server
/// will say about it, and entered with a press. A room this account is already in simply opens.
struct MatrixLinkView: View {
    let session: UserSession
    let link: MatrixLink
    /// The conversation to put on screen — the caller closes whatever this is standing in.
    var onOpen: (String) -> Void

    var body: some View {
        switch link {
        case .user(let userID):
            PersonLinkView(session: session, userID: userID, onOpen: onOpen)
        case .room(let room, let via):
            RoomLinkView(session: session, address: room, via: via, onOpen: onOpen)
        }
    }
}

private struct PersonLinkView: View {
    let session: UserSession
    let userID: String
    var onOpen: (String) -> Void

    @State private var person: PersonProfile?

    var body: some View {
        Group {
            if let person {
                MemberProfileView(member: RoomMemberSummary(person: person),
                                  roles: [], canRemove: false, canBlock: false,
                                  setRole: { _ in }, remove: {}, block: {},
                                  showsRole: false)
                    // "Write" ends here: the conversation is put on screen by whoever opened this.
                    .environment(\.openRoom, onOpen)
            } else {
                ProgressView()
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .task {
            // A name and a face to show while it loads would be a guess; the ID is enough to write
            // to, and the profile, when the server gives it, is the real one.
            person = await session.profile(of: userID)
        }
    }
}

private struct RoomLinkView: View {
    let session: UserSession
    let address: String
    let via: [String]
    var onOpen: (String) -> Void

    @State private var isLoading = true
    @State private var joined: String?
    @State private var preview: PublicRoom?
    @State private var isJoining = false
    @State private var failure: RoomJoinFailure?

    var body: some View {
        Form {
            Section {
                ProfileHeader(name: preview?.title ?? address,
                              avatarURL: preview?.avatarURL,
                              subtitle: subtitle,
                              seed: preview?.id ?? address,
                              isSubtitleSelectable: true)
                    .profileHeaderRow()
            }

            if let topic = preview?.topic, !topic.isEmpty {
                Section {
                    Text(topic)
                        .font(.callout)
                        .textSelection(.enabled)
                } header: {
                    Text(Strings.Room.about)
                }
            }

            Section {
                Button {
                    Task { await enter() }
                } label: {
                    HStack {
                        Spacer()
                        if isJoining {
                            ProgressView()
                        } else {
                            Text(joined == nil ? Strings.QR.joinRoom : Strings.QR.openRoom)
                        }
                        Spacer()
                    }
                }
                .disabled(isLoading || isJoining)
            } footer: {
                if !isLoading, joined == nil {
                    if preview == nil {
                        Text(Strings.QR.roomUnknown)
                    } else if preview?.isOpen == false {
                        Text(Strings.QR.inviteOnlyRoom)
                    }
                }
            }
        }
        .formStyle(.groupedRows)
        .profileScreen()
        .failureAlert($failure)
        .task {
            joined = await session.joinedRoom(address)
            if joined == nil {
                preview = await session.roomPreview(address, via: via)
            }
            isLoading = false
        }
    }

    private var subtitle: String {
        var parts = [preview?.alias ?? address]
        if let preview, preview.memberCount > 0 {
            parts.append(String(app: Strings.Room.participants(preview.memberCount)))
        }
        return parts.joined(separator: " · ")
    }

    private func enter() async {
        if let joined {
            onOpen(joined)
            return
        }
        isJoining = true
        do {
            onOpen(try await session.joinRoom(address, via: via))
        } catch {
            failure = error
        }
        isJoining = false
    }
}
