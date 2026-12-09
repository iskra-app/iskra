#if ISKRA_X_STANDALONE
import CryptoKit
import SwiftUI
import UniformTypeIdentifiers

struct IskraXVaultMirrorConfiguration: Encodable, Sendable {
    struct Authentication: Encodable, Sendable {
        enum Kind: String, Encodable, Sendable { case anonymous, basic, bearer }

        let kind: Kind
        var username: String?
        var password: String?
        var token: String?
    }

    let collection: String
    let address: String?
    let certificate: String
    let slot: String
    let auth: Authentication

    func preview(revision: UInt64, hash: String, transport: IskraXGroupWire.Transport,
                 with client: IskraXAccountClient) async throws -> IskraXAccountsWire.VaultPreview {
        struct Request: Encodable {
            let command = "preview_vault_webdav"
            let revision: UInt64
            let hash: String
            let transport: IskraXGroupWire.Transport
            let mirrors: [IskraXVaultMirrorConfiguration]
        }

        var body = try JSONEncoder().encode(Request(revision: revision, hash: hash, transport: transport, mirrors: [self]))
        defer { body.resetBytes(in: body.startIndex..<body.endIndex) }
        var response = try await client.previewVaultWebDAV(body)
        return try IskraXAccountsWire.decodeVaultPreview(&response)
    }
}

struct IskraXVaultMirrorForm: View {
    typealias Transport = IskraXGroupWire.Transport
    typealias Configuration = IskraXVaultMirrorConfiguration

    private enum Route: String, CaseIterable {
        case direct, socks5, httpConnect
    }

    let actionTitle: String.LocalizationValue
    let inheritedTransport: Transport?
    let action: @MainActor (Configuration, Transport) async throws -> Void

    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var phase
    @Environment(\.appLock) private var appLock
    @State private var collection = ""
    @State private var address = ""
    @State private var fingerprint = ""
    @State private var certificate: Data?
    @State private var authentication = Configuration.Authentication.Kind.anonymous
    @State private var username = ""
    @State private var credential = ""
    @State private var accountLabel = ""
    @State private var route: Route?
    @State private var importing = false
    @State private var work: Task<Void, Never>?
    @State private var failed = false

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField(text: $collection) { Text(label("HTTPS collection URL")) }
                    if inheritedTransport == nil {
                        Picker(label("Connection"), selection: $route) {
                            Text(label("Choose connection")).tag(nil as Route?)
                            Text(label("Direct HTTPS")).tag(Route.direct as Route?)
                            Text("SOCKS5").tag(Route.socks5 as Route?)
                            Text("HTTP CONNECT").tag(Route.httpConnect as Route?)
                        }
                    }
                    if selectedTransport?.mode == .direct || (inheritedTransport == nil && route != nil) {
                        TextField(text: $address) {
                            Text(label(route == .socks5 || route == .httpConnect ? "Proxy IP and port" : "Server IP and port"))
                        }
                    }
                    Button { importing = true } label: { Text(label("Choose trusted DER certificate")) }
                    if certificate != nil { Text(label("Certificate selected")).foregroundStyle(.secondary) }
                    TextField(text: $fingerprint) { Text(label("Trusted certificate SHA-256")) }
                } footer: {
                    Text(label("Verify the certificate fingerprint separately before connecting."))
                }
                Section {
                    Picker(label("Authentication"), selection: $authentication) {
                        Text(label("Anonymous")).tag(Configuration.Authentication.Kind.anonymous)
                        Text("Basic").tag(Configuration.Authentication.Kind.basic)
                        Text("Bearer").tag(Configuration.Authentication.Kind.bearer)
                    }
                    if authentication != .anonymous {
                        TextField(text: $accountLabel) { Text(label("WebDAV account label")) }
                    }
                    if authentication == .basic {
                        TextField(text: $username) { Text(label("WebDAV username")) }
                        SecureField(text: $credential) { Text(label("WebDAV password")) }
                    } else if authentication == .bearer {
                        SecureField(text: $credential) { Text(label("WebDAV token")) }
                    }
                } footer: {
                    if authentication != .anonymous {
                        Text(label("Reuse this label for the same WebDAV account. Use a different label for a different account."))
                    }
                }
                if work != nil { ProgressView() }
                if failed { Text(label("Could not use this WebDAV mirror. Check the connection and trust settings.")).foregroundStyle(.secondary) }
            }
            .formStyle(.groupedRows)
            .disabled(work != nil)
            .navigationTitle(label("WebDAV mirror"))
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(role: .cancel) { dismiss() } label: { Text(Strings.Folders.cancel) }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button { submit() } label: { Text(label(actionTitle)) }
                        .disabled(work != nil || configuration == nil)
                }
            }
        }
        .privacySensitive()
        .fileImporter(isPresented: $importing, allowedContentTypes: [.data]) { result in
            guard let url = try? result.get() else { return }
            certificate = nil
            fingerprint = ""
            do {
                certificate = try IskraXAccountsWire.read(url, maxSize: IskraXGroupDeliveryInput.maxCertificateBytes)
            } catch { failed = true }
        }
        .onChange(of: authentication) { credential = "" }
        .onChange(of: route) { address = "" }
        .onChange(of: phase) { if phase == .background { dismiss() } }
        .onChange(of: appLock?.isLocked) { if appLock?.isLocked == true { dismiss() } }
        .onDisappear {
            credential = ""
            work?.cancel()
        }
    }

    static func label(_ key: String.LocalizationValue) -> LocalizedStringResource {
        LocalizedStringResource(key, table: "IskraXVaultCapture", bundle: .atURL(Bundle.main.bundleURL))
    }

    private func label(_ key: String.LocalizationValue) -> LocalizedStringResource { Self.label(key) }

    private var selectedTransport: Transport? {
        if let inheritedTransport { return inheritedTransport }
        switch route {
        case .direct: return .direct
        case .socks5, .httpConnect:
            guard let proxy = IskraXGroupDeliveryInput.canonicalAddress(address) else { return nil }
            return .init(mode: .proxied, proxy: .init(kind: route == .socks5 ? .socks5 : .httpConnect, address: proxy))
        case nil: return nil
        }
    }

    private var configuration: (Configuration, Transport)? {
        guard let transport = selectedTransport, let certificate, !certificate.isEmpty,
              IskraXGroupDeliveryInput.fingerprint(fingerprint) == Self.digest(certificate) else { return nil }
        let input = collection.trimmingCharacters(in: .whitespacesAndNewlines)
        guard input.utf8.count <= 1024, !input.contains(where: \.isWhitespace),
              var endpoint = URLComponents(string: input), endpoint.scheme == "https",
              let host = endpoint.host, !host.isEmpty, endpoint.percentEncodedPath.hasSuffix("/"),
              endpoint.user == nil, endpoint.password == nil, endpoint.query == nil, endpoint.fragment == nil else { return nil }
        endpoint.host = host.lowercased()
        let port = endpoint.port ?? 443
        if port == 443 { endpoint.port = nil }
        guard let origin = endpoint.string else { return nil }
        let server: String?
        if transport.mode == .direct {
            guard let hostPort = IskraXGroupDeliveryInput.canonicalAddress(address),
                  hostPort.split(separator: ":").last.map(String.init) == String(port) else { return nil }
            server = hostPort
        } else { server = nil }

        var auth = Configuration.Authentication(kind: authentication)
        let namespace = authentication == .anonymous ? "" : accountLabel.trimmingCharacters(in: .whitespacesAndNewlines)
        if authentication != .anonymous && (namespace.isEmpty || namespace.utf8.count > 128) { return nil }
        switch authentication {
        case .anonymous: break
        case .basic:
            guard !username.isEmpty, !username.contains(":"), username.utf8.count + credential.utf8.count < 2048 else { return nil }
            auth.username = username
            auth.password = credential
        case .bearer:
            guard !credential.isEmpty, credential.utf8.count <= 2048 else { return nil }
            auth.token = credential
        }
        let slot = Self.digest(Data("Iskra X WebDAV slot v1\0\(authentication.rawValue)\0\(namespace)".utf8))
        return (.init(collection: origin, address: server, certificate: certificate.base64EncodedString(), slot: slot, auth: auth), transport)
    }

    private func submit() {
        guard work == nil, let (configuration, transport) = configuration else { return }
        credential = ""
        failed = false
        work = Task {
            defer { work = nil }
            do {
                try await action(configuration, transport)
                try Task.checkCancellation()
                dismiss()
            } catch is CancellationError {
            } catch { failed = true }
        }
    }

    private static func digest(_ data: Data) -> String {
        SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }
}
#endif
