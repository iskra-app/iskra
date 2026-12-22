import SwiftUI
import IskraCore
import IskraDesign

/// Server discovery is shared, but only a new account needs a list of public servers.
public struct SignInView: View {
    @State private var model: SignInModel
    @FocusState private var focus: Field?
    @State private var isPickingServer = false
    @State private var isReadingAboutMatrix = false

    private enum Field { case address, username, password, code }

    /// - Parameters:
    ///   - authentication: the app's shared service handles replacement of an old session.
    ///     Under `--mock-signin`, the root supplies the isolated service from `MockSignIn`.
    ///   - address: what the field starts with.
    public init(authentication: AuthenticationService = AuthenticationService(),
                address: String = "",
                onSignedIn: @escaping @MainActor (UserSession) -> Void) {
        _model = State(initialValue: SignInModel(authentication: authentication,
                                                 address: address,
                                                 onSignedIn: onSignedIn))
    }

    public var body: some View {
        GeometryReader { proxy in
            ScrollViewReader { scroll in
                ScrollView {
                    VStack(spacing: Theme.Spacing.generous) {
                        if model.step != .welcome { backButton }
                        switch model.step {
                        case .welcome:
                            header
                            welcome
                        case let .enteringAddress(intent):
                            address(intent)
                        case let .methods(options):
                            methods(options)
                        case let .credentials(_, intent):
                            credentials(intent)
                        }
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
        .animation(.smooth, value: model.step)
        .animation(.smooth, value: model.problem)
        .overlay(alignment: .topTrailing) {
            if model.step == .welcome {
                SignInConnectionButton(authentication: model.authentication, server: model.serverName)
                    .disabled(model.isBusy)
            }
        }
        .pageSheet(isPresented: $isPickingServer) {
            ServerPickerView { model.address = $0 }
        }
        .pageSheet(isPresented: $isReadingAboutMatrix) {
            AboutMatrixView()
        }
    }

    private static let foot = "sign-in-foot"

    private func showFoot(_ scroll: ScrollViewProxy) {
        Task {
            // After the keyboard's own animation has settled the new height.
            try? await Task.sleep(for: Theme.Timing.timelineSettles)
            withAnimation(.smooth(duration: Theme.Timing.chrome)) { scroll.scrollTo(Self.foot, anchor: .bottom) }
        }
    }

    private var backButton: some View {
        Button {
            Task { await model.back() }
        } label: {
            Label(String(app: Strings.SignIn.back), systemImage: "chevron.backward")
                .font(.body.weight(.medium))
        }
        .buttonStyle(.plain)
        .foregroundStyle(.tint)
        .disabled(model.isBusy)
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var welcome: some View {
        VStack(spacing: Theme.Spacing.normal) {
            Button { model.begin(.signIn) } label: {
                Text(Strings.SignIn.signIn).frame(maxWidth: .infinity)
            }
            .buttonStyle(.glassAction)
            Button { model.begin(.createAccount) } label: {
                Text(Strings.SignIn.createAccount).frame(maxWidth: .infinity)
            }
            .buttonStyle(.glassSecondary)
            aboutMatrixButton
        }
        .disabled(model.isBusy)
    }

    private var aboutMatrixButton: some View {
        Button(String(app: Strings.SignIn.whatIsMatrix)) {
            isReadingAboutMatrix = true
        }
        .font(.footnote)
        .buttonStyle(.plain)
        .foregroundStyle(.secondary)
        .padding(.top, Theme.Spacing.close)
        .frame(maxWidth: .infinity)
        .disabled(model.isBusy)
    }

    private func address(_ intent: SignInModel.Intent) -> some View {
        let creating = intent == .createAccount
        return VStack(alignment: .leading, spacing: Theme.Spacing.normal) {
            Text(creating ? Strings.SignIn.whereToRegister : Strings.SignIn.whereIsAccount)
                .font(.largeTitle.bold())
                .fixedSize(horizontal: false, vertical: true)
            Text(creating ? Strings.SignIn.registrationHelp : Strings.SignIn.addressHelp)
                .font(.subheadline)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            TextField(String(app: Strings.SignIn.addressPlaceholder), text: $model.address)
                .textContentType(.URL)
                #if !os(macOS)
                .textInputAutocapitalization(.never)
                .keyboardType(creating ? .URL : .emailAddress)
                #endif
                .autocorrectionDisabled()
                .focused($focus, equals: .address)
                .submitLabel(.next)
                .onSubmit { Task { await model.findServer() } }
                .disabled(model.isBusy)
                .entryField()
                .accessibilityLabel(Text(creating ? Strings.SignIn.serverAddress : Strings.SignIn.addressLabel))

            if let problem = model.problem { problemPanel(problem) }

            Button {
                Task { await model.findServer() }
            } label: {
                busyLabel(Strings.SignIn.next)
            }
            .buttonStyle(.glassAction)
            .frame(maxWidth: .infinity)
            .disabled(!model.canContinue)

            if creating {
                Button {
                    isPickingServer = true
                } label: {
                    Text(Strings.SignIn.chooseServer)
                        .lineLimit(nil)
                        .multilineTextAlignment(.center)
                        .fixedSize(horizontal: false, vertical: true)
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.glassSecondary)
                .frame(maxWidth: .infinity)
                .disabled(model.isBusy)
                aboutMatrixButton
            }
        }
        .onAppear { focus = .address }
    }

    private func methods(_ options: SignInOptions) -> some View {
        VStack(alignment: .leading, spacing: Theme.Spacing.normal) {
            Text(Strings.SignIn.signInTo(model.serverName))
                .font(.largeTitle.bold())
                .fixedSize(horizontal: false, vertical: true)
            Text(Strings.SignIn.browserHelp)
                .font(.subheadline)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            if let problem = model.problem { problemPanel(problem) }
            Button {
                Task { await model.continueWithSingleSignOn() }
            } label: {
                busyLabel(Strings.SignIn.signIn)
            }
            .buttonStyle(.glassAction)
            .frame(maxWidth: .infinity)
            .disabled(model.isBusy)

            if options.supportsPassword {
                Button { model.usePassword() } label: {
                    Text(Strings.SignIn.usePasswordInstead)
                        .lineLimit(nil)
                        .multilineTextAlignment(.center)
                        .fixedSize(horizontal: false, vertical: true)
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.glassSecondary)
                .frame(maxWidth: .infinity)
                .disabled(model.isBusy)
            }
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

            Text(Strings.SignIn.title)
                .font(.largeTitle.bold())

            Text(Strings.SignIn.tagline)
                .font(.body)
                .foregroundStyle(.secondary)
        }
        .multilineTextAlignment(.center)
    }

    private func problemPanel(_ problem: LocalizedStringResource) -> some View {
        // Red on the red wash is under 4.5:1, so the colour is spent on the symbol only and the
        // sentence stays in the colour sentences are — the way `RecoveryBanner` does it.
        Label {
            Text(problem)
                .foregroundStyle(.primary)
        } icon: {
            Image(systemName: "exclamationmark.triangle.fill")
                .foregroundStyle(.red)
        }
        .font(.callout.weight(.medium))
        .multilineTextAlignment(.leading)
        .padding(Theme.Spacing.normal)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: Theme.Radius.bubble, style: .continuous)
            .fill(.red.opacity(Theme.Backdrop.wash)))
        .transition(.move(edge: .top).combined(with: .opacity))
        .accessibilityAddTraits(.isStaticText)
        // And *said*, rather than merely present.
        //
        // This carried a comment claiming `.isStaticText` announced it "the moment it appears".
        // It does not: a trait describes what an element is, and it makes VoiceOver say nothing at
        // all. So the panel arrived in silence, and a blind user got exactly the failure the long
        // comment above worries about for everybody else — type the password, nothing appears to
        // happen, type it again.
        //
        // An announcement is the one thing that does speak without being swiped onto, and this is
        // the moment it is for: something has gone wrong, the screen has not changed shape, and
        // the user is waiting to be told.
        .onAppear {
            AccessibilityNotification.Announcement(String(app: problem)).post()
        }
    }

    private func credentials(_ intent: SignInModel.Intent) -> some View {
        let creating = intent == .createAccount
        return VStack(alignment: .leading, spacing: Theme.Spacing.normal) {
            Text(creating ? Strings.SignIn.registerOn(model.serverName) : Strings.SignIn.signInTo(model.serverName))
                .font(.largeTitle.bold())
                .fixedSize(horizontal: false, vertical: true)
            if !creating {
                Text(Strings.SignIn.passwordHelp)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Group {
                TextField(String(app: Strings.SignIn.username), text: $model.username)
                    .textContentType(.username)
                    #if !os(macOS)
                    .textInputAutocapitalization(.never)
                    #endif
                    .autocorrectionDisabled()
                    .focused($focus, equals: .username)
                    .submitLabel(.next)
                    .onSubmit { focus = .password }

                SecureField(String(app: Strings.SignIn.password), text: $model.password)
                    .textContentType(creating ? .newPassword : .password)
                    .focused($focus, equals: .password)
                    .submitLabel(model.needsCode ? .next : .go)
                    .onSubmit {
                        if model.needsCode {
                            focus = .code
                        } else {
                            Task { await model.submitCredentials() }
                        }
                    }
                if model.needsCode {
                    SecureField(String(app: Strings.SignIn.registrationCode), text: $model.registrationCode)
                        .focused($focus, equals: .code)
                        .submitLabel(.go)
                        .onSubmit { Task { await model.submitCredentials() } }
                }
            }
            .entryField()
            .disabled(model.isBusy)

            if let problem = model.problem { problemPanel(problem) }
            Button {
                Task { await model.submitCredentials() }
            } label: {
                busyLabel(creating ? Strings.SignIn.createAccount : Strings.SignIn.signIn)
            }
            .buttonStyle(.glassAction)
            .frame(maxWidth: .infinity)
            .disabled(!model.canSubmit)
        }
        .onAppear { focus = model.username.isEmpty ? .username : .password }
    }

    @ViewBuilder
    private func busyLabel(_ title: LocalizedStringResource) -> some View {
        if model.isBusy {
            ProgressView()
                .controlSize(.small)
                .frame(maxWidth: .infinity)
        } else {
            Text(title).frame(maxWidth: .infinity)
        }
    }
}
