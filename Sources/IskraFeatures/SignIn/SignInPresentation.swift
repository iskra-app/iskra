import IskraDesign
import SwiftUI

struct SignInLayout<Focus: Equatable, Content: View>: View {
    let focus: Focus?
    @ViewBuilder let content: Content

    var body: some View {
        GeometryReader { proxy in
            ScrollViewReader { scroll in
                ScrollView {
                    VStack(spacing: Theme.Spacing.generous) {
                        content
                        // The foot of the form — what is scrolled to when the keyboard comes up.
                        Color.clear.frame(height: 0).id(Self.foot)
                    }
                    .padding(Theme.Spacing.generous)
                    .frame(maxWidth: Theme.Size.signInColumn)
                    .frame(maxWidth: .infinity, minHeight: proxy.size.height)
                }
                .scrollBounceBehavior(.basedOnSize)
                // The keyboard takes the bottom half of the screen, which is exactly where "Next" is:
                // the column is centred in the whole height, and nothing moved it out from under the
                // keys. So whenever a field is focused, or the keyboard changes size, the foot of the
                // form — the button that answers the field — is brought into view above it.
                .onChange(of: focus) { _, field in
                    guard field != nil else { return }
                    showFoot(scroll)
                }
                .onChange(of: proxy.size.height) { _, _ in
                    if focus != nil { showFoot(scroll) }
                }
            }
        }
    }

    private static var foot: String { "sign-in-foot" }

    private func showFoot(_ scroll: ScrollViewProxy) {
        Task {
            // After the keyboard's own animation has settled the new height.
            try? await Task.sleep(for: Theme.Timing.timelineSettles)
            withAnimation(.smooth(duration: Theme.Timing.chrome)) { scroll.scrollTo(Self.foot, anchor: .bottom) }
        }
    }
}

struct SignInDoor<Content: View>: View {
    let title: Text
    let tagline: Text
    @ViewBuilder let content: Content

    var body: some View {
        VStack(spacing: Theme.Spacing.generous) {
            Spacer(minLength: Theme.Spacing.generous)

            header

            Spacer(minLength: Theme.Spacing.generous)

            content
        }
    }

    private var header: some View {
        VStack(spacing: Theme.Spacing.normal) {
            Group {
                if let artwork = AppIcon.artwork {
                    artwork
                        .resizable()
                        .scaledToFit()
                } else {
                    Image(systemName: "bubble.left.and.bubble.right.fill")
                        .font(.system(size: Theme.Size.signInMark))
                        .foregroundStyle(.tint)
                }
            }
            .frame(width: Theme.Size.signInLogo, height: Theme.Size.signInLogo)
            .accessibilityHidden(true)

            title
                .font(.largeTitle.bold())

            tagline
                .font(.body)
                .foregroundStyle(.secondary)
        }
        .multilineTextAlignment(.center)
    }
}
