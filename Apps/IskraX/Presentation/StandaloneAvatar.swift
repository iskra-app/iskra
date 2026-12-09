import IskraDesign
import SwiftUI

struct IskraXAvatar: View {
    let name: String
    let size: CGFloat
    var picture: Data?
    @TextScale private var textScale

    var body: some View {
        Group {
            if let picture, let image = Image(mediaData: picture) {
                image.resizable().scaledToFill()
            } else {
                InitialsFace(name: name)
            }
        }
        .frame(width: size * textScale, height: size * textScale)
        .clipShape(.circle)
    }
}
