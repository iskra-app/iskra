import SwiftUI
import IskraDesign

/// What the app darkens behind something lifted out of it — the message menu, and the peek.
struct MenuCurtain: View {
    var body: some View {
        #if os(macOS)
        Rectangle()
            .fill(Color.black.opacity(Theme.Backdrop.menuScrim))
        #else
        Rectangle()
            .fill(.ultraThinMaterial)
            .overlay(Color.black.opacity(Theme.Backdrop.menuScrim))
        #endif
    }
}
