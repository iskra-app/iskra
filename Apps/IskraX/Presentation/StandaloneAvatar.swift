import IskraDesign
import SwiftUI

struct IskraXAvatar: View {
    let name: String
    let size: CGFloat
    @TextScale private var textScale

    var body: some View {
        InitialsFace(name: name)
            .frame(width: size * textScale, height: size * textScale)
    }
}
