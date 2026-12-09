#if DEBUG || ISKRA_X_STANDALONE
#if !ISKRA_X_STANDALONE
import IskraCore
#endif
import CryptoKit
import Darwin
import IskraDesign
import SwiftUI
import UniformTypeIdentifiers

enum IskraXGroupDeliveryInput {
    static let maxDescriptorBytes = 96 * 1024
    static let maxCertificateBytes = 16 * 1024
    static let relaySlots = 1...4

    static func relayRoutes(_ snapshot: IskraXGroupWire.Snapshot, supportsPool: Bool, manual: Bool = false) throws -> [Int: IskraXGroupWire.Route] {
        guard supportsPool else { return snapshot.route.map { [1: $0] } ?? [:] }
        guard let routes = snapshot.routes, routes.first == snapshot.route else { throw IskraXGroupWire.Failure.invalid }
        var indexed: [Int: IskraXGroupWire.Route] = [:]
        for route in manual ? snapshot.manualRoutes ?? routes : routes {
            guard let slot = route.slot, relaySlots.contains(slot), indexed[slot] == nil else {
                throw IskraXGroupWire.Failure.invalid
            }
            indexed[slot] = route
        }
        return indexed
    }

    static func fingerprint(_ input: String) -> String? {
        let value = input.lowercased().filter { !$0.isWhitespace && $0 != ":" && $0 != "-" }
        guard value.utf8.count == 64,
              value.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }) else { return nil }
        return value
    }

    static func route(relay: String, address: String, certificate: String, expectedPin: String,
                      requiresDirectAddress: Bool = true) -> IskraXGroupWire.RouteInput? {
        guard let url = IskraXClassicWire.relay(relay), url.query == nil, let pin = fingerprint(expectedPin),
              certificate.utf8.count <= maxCertificateBytes * 2,
              let der = Data(base64Encoded: certificate.filter { !$0.isWhitespace }),
              !der.isEmpty, der.count <= maxCertificateBytes else { return nil }
        let literal = canonicalAddress(address)
        if requiresDirectAddress || !address.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            guard let literal, literal.split(separator: ":").last.map(String.init) == String(url.port ?? 443) else { return nil }
        }
        let digest = SHA256.hash(data: der).map { String(format: "%02x", $0) }.joined()
        guard digest == pin else { return nil }
        return .init(relay: url.absoluteString, address: literal, caDer: der.base64EncodedString())
    }

    static func canonicalAddress(_ input: String) -> String? {
        let value = input.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let colon = value.lastIndex(of: ":"), let port = UInt16(value[value.index(after: colon)...]), port > 0 else {
            return nil
        }
        let host = value[..<colon]
        if host.first == "[", host.last == "]" {
            let ip = String(host.dropFirst().dropLast())
            var binary = in6_addr()
            guard ip.withCString({ inet_pton(AF_INET6, $0, &binary) }) == 1 else { return nil }
            return "[\(ip)]:\(port)"
        }
        var binary = in_addr()
        guard String(host).withCString({ inet_pton(AF_INET, $0, &binary) }) == 1 else { return nil }
        return "\(host):\(port)"
    }
}

struct IskraXGroupDeliverySettingsView: View {
    typealias Wire = IskraXGroupWire

    private enum FileInput {
        case certificate(slot: Int), contact
    }

    let account: IskraXAccountClient
    let capabilities: Set<String>
    var drafts: IskraXGroupDrafts? = nil
    var embedded = false

    @State private var routes: [Int: Wire.Route] = [:]
    @State private var activeRoutes: [Wire.Route] = []
    @State private var usesDefaultRelays = false
    @State private var selectedSlot = 1
    @State private var contacts: [Wire.Contact] = []
    @State private var relay = ""
    @State private var address = ""
    @State private var certificate = ""
    @State private var routeFingerprint = ""
    @State private var transport = Wire.Transport.direct
    @State private var transportMode = Wire.Transport.Mode.direct
    @State private var proxyKind = Wire.Transport.Proxy.Kind.socks5
    @State private var proxyAddress = ""
    @State private var settingsRoom: String?
    @State private var settingsReport: Wire.SettingsSyncReport?
    @State private var descriptor = ""
    @State private var contactFingerprint = ""
    @State private var preview: Wire.Contact?
    @State private var busy = false
    @State private var loaded = false
    @State private var failed = false
    @State private var importing = false
    @State private var fileInput: FileInput = .contact
    #if os(iOS)
    @State private var scanning = false
    #endif
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        Group {
            if embedded { form }
            else { NavigationStack { form } }
        }
        .task { await load() }
        .onChange(of: selectedSlot) { _, slot in showRouteEditor(for: slot) }
        .fileImporter(isPresented: $importing, allowedContentTypes: [.data]) { result in
            if case let .success(url) = result { importFile(url) }
        }
        #if os(iOS)
        .pageSheet(isPresented: $scanning) {
            IskraXCodeScanner { code in
                let trimmed = code.trimmingCharacters(in: .whitespacesAndNewlines)
                return trimmed.first == "{" && trimmed.last == "}" && setDescriptor(trimmed)
            }
        }
        #endif
        .alert(String(app: Strings.Problem.title), isPresented: $failed) {
            Button(String(app: Strings.Problem.ok), role: .cancel) {}
            if !loaded { Button(String(app: Strings.Room.tryAgain)) { Task { await load() } } }
        }
    }

    private var form: some View {
        Form {
            if supportsDefaultRelays { relayOverview }
            if supportsPrivateMedia || capabilities.contains("group_delivery") {
                Section {
                    NavigationLink {
                        Form {
                            if supportsPrivateMedia { transportSection }
                            if capabilities.contains("group_delivery") { routeSection }
                        }
                        .formStyle(.groupedRows)
                        .navigationTitle(IskraXGroupStrings.text("Advanced connection settings"))
                    } label: {
                        Label(IskraXGroupStrings.text("Advanced connection settings"), systemImage: "slider.horizontal.3")
                    }
                }
            }
            if capabilities.contains("group_contacts") || capabilities.contains("group_shared_drafts") {
                Section {
                    if capabilities.contains("group_contacts") {
                        NavigationLink {
                            Form { trustedContacts; addContact }
                                .formStyle(.groupedRows)
                                .navigationTitle(IskraXGroupStrings.text("Trusted contacts"))
                        } label: {
                            Label(IskraXGroupStrings.text("Trusted contacts"), systemImage: "person.badge.shield.checkmark")
                        }
                    }
                    if capabilities.contains("group_shared_drafts") {
                        NavigationLink {
                            Form { draftSettingsSection }
                                .formStyle(.groupedRows)
                                .navigationTitle(IskraXGroupStrings.text("Draft sync"))
                        } label: {
                            Label(IskraXGroupStrings.text("Draft sync"), systemImage: "arrow.triangle.2.circlepath")
                        }
                    }
                }
            }
            if capabilities.contains("group_invites") {
                Section {
                    NavigationLink {
                        IskraXGroupInvitationsView(account: account, drafts: drafts)
                    } label: {
                        Label(IskraXGroupStrings.text("Group invitations"), systemImage: "envelope")
                    }
                }
            }
        }
        .formStyle(.groupedRows)
        .disabled(busy || !loaded)
        .overlay { if busy && !loaded { ProgressView() } }
        .navigationTitle(Text(Strings.Settings.connection))
        .toolbar {
            if !embedded {
                ToolbarItem(placement: .cancellationAction) {
                    Button(String(app: Strings.Folders.done)) { dismiss() }
                }
            }
        }
    }

    private var supportsDefaultRelays: Bool { capabilities.contains("group_default_relays") }

    private var relayOverview: some View {
        Section {
            Toggle(IskraXGroupStrings.text("Use default relays"), isOn: Binding(
                get: { usesDefaultRelays },
                set: { enabled in Task { await setDefaultRelays(enabled) } }
            ))
            .accentControl()
            if activeRoutes.isEmpty {
                Text(IskraXGroupStrings.text("No relays configured")).foregroundStyle(.secondary)
            } else {
                ForEach(activeRoutes, id: \.relay) { route in
                    Label(route.relay, systemImage: "point.3.connected.trianglepath.dotted")
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
            }
        } header: {
            Text(IskraXGroupStrings.text("Relays"))
        } footer: {
            Text(IskraXGroupStrings.text(usesDefaultRelays ? "The app uses its built-in list. Your custom relays are saved."
                                          : "The app uses the relays you set in advanced connection settings."))
        }
    }

    private func setDefaultRelays(_ enabled: Bool) async {
        await run {
            let state = try await Wire.send(.init(command: "configure_default_relays", enabled: enabled), via: account)
            try showRoutes(state)
        }
    }

    private func showRoutes(_ state: Wire.Snapshot) throws {
        routes = try IskraXGroupDeliveryInput.relayRoutes(state, supportsPool: supportsRelayPool, manual: supportsDefaultRelays)
        activeRoutes = state.routes ?? state.route.map { [$0] } ?? []
        usesDefaultRelays = state.relayDefaults == true
    }

    private var routeInput: Wire.RouteInput? {
        IskraXGroupDeliveryInput.route(relay: relay, address: address, certificate: certificate,
                                      expectedPin: routeFingerprint, requiresDirectAddress: transport.mode == .direct)
    }

    private var supportsRelayPool: Bool { capabilities.contains("group_relay_pool") }
    private var supportsPrivateMedia: Bool {
        #if ISKRA_X_STANDALONE
        capabilities.contains("group_private_media_transport")
        #else
        false
        #endif
    }

    private var transportChoice: Wire.Transport? {
        if transportMode == .direct { return .direct }
        guard let address = IskraXGroupDeliveryInput.canonicalAddress(proxyAddress) else { return nil }
        return .init(mode: .proxied, proxy: .init(kind: proxyKind, address: address))
    }

    private var needsDirectAddress: Bool {
        transportMode == .direct && routes.values.contains { $0.address == nil }
    }

    private var transportSection: some View {
        Section {
            Picker(IskraXGroupStrings.text("Native chat transport"), selection: $transportMode) {
                Text(IskraXGroupStrings.text("Direct WSS")).tag(Wire.Transport.Mode.direct)
                Text(IskraXGroupStrings.text("Through proxy")).tag(Wire.Transport.Mode.proxied)
            }
            if transportMode == .proxied {
                Picker(IskraXGroupStrings.text("Proxy type"), selection: $proxyKind) {
                    Text("SOCKS5").tag(Wire.Transport.Proxy.Kind.socks5)
                    Text("HTTP CONNECT").tag(Wire.Transport.Proxy.Kind.httpConnect)
                }
                TextField(IskraXGroupStrings.text("Proxy IP and port"), text: $proxyAddress)
                    .autocorrectionDisabled()
            }
            Button(IskraXGroupStrings.text("Save transport")) { Task { await saveTransport() } }
                .disabled(transportChoice == nil || transportChoice == transport || needsDirectAddress)
        } footer: {
            Text(IskraXGroupStrings.text(needsDirectAddress ? "Set a direct IP and port for each relay before switching."
                                          : "Applies to native relay, witness and attachment requests."))
        }
    }

    private var routeSection: some View {
        Section {
            if supportsRelayPool {
                Picker(IskraXGroupStrings.text("Relay slot"), selection: $selectedSlot) {
                    ForEach(IskraXGroupDeliveryInput.relaySlots, id: \.self) { slot in
                        Text(IskraXGroupStrings.text("Relay \(slot)")).tag(slot)
                    }
                }
            }
            if let route = routes[selectedSlot] {
                LabeledContent(IskraXGroupStrings.text("Current relay"), value: route.relay)
                if let address = route.address { LabeledContent(IskraXGroupStrings.text("Relay IP and port"), value: address) }
                if let fingerprint = route.tlsFingerprint {
                    Text(fingerprint).monospaced().textSelection(.enabled)
                        .accessibilityLabel(IskraXGroupStrings.text("Certificate fingerprint") + ", " + fingerprint)
                }
            }
            TextField(IskraXGroupStrings.text("Relay WSS address"), text: $relay)
            TextField(IskraXGroupStrings.text(transport.mode == .direct ? "Relay IP and port" : "Optional direct relay IP and port"),
                      text: $address)
            Button(IskraXGroupStrings.text("Choose DER certificate")) { choose(.certificate(slot: selectedSlot)) }
            if !certificate.isEmpty {
                Label(IskraXGroupStrings.text("Certificate selected"), systemImage: "checkmark.circle")
            }
            TextField(IskraXGroupStrings.text("Certificate fingerprint"), text: $routeFingerprint)
                .monospaced()
            Button(IskraXGroupStrings.text("Save relay")) { Task { await saveRoute() } }
                .disabled(routeInput == nil)
            if routes[selectedSlot] != nil {
                Button(IskraXGroupStrings.text("Remove relay"), role: .destructive) {
                    Task { await removeRoute() }
                }
            }
        } header: {
            Text(IskraXGroupStrings.text(supportsDefaultRelays ? "Custom relays" : "Group relay"))
        } footer: {
            Text(IskraXGroupStrings.text("Use the relay address, certificate and fingerprint you verified independently."))
        }
    }

    private var trustedContacts: some View {
        Section(IskraXGroupStrings.text("Trusted contacts")) {
            ForEach(contacts) { contact in
                IskraXGroupContactLabel(contact: contact)
            }
        }
    }

    private var draftSettingsSection: some View {
        Section(IskraXGroupStrings.text("Draft sync")) {
            if settingsRoom != nil {
                Button(IskraXGroupStrings.text("Synchronize drafts")) { Task { await synchronizeDrafts() } }
                if let settingsReport { Text(settingsReport.heading).foregroundStyle(.secondary) }
            } else {
                Text(IskraXGroupStrings.text("Drafts stay on this device. To share them across your devices, open an empty group’s details."))
                    .foregroundStyle(.secondary)
            }
        }
    }

    private var addContact: some View {
        Section {
            Button(IskraXGroupStrings.text("Choose contact descriptor")) { choose(.contact) }
            #if os(iOS)
            Button { scanning = true } label: { Label { Text(Strings.QR.scan) } icon: { Image(systemName: "camera.viewfinder") } }
            #endif
            TextField(IskraXGroupStrings.text("Contact descriptor"), text: Binding(get: { descriptor }, set: { _ = setDescriptor($0) }),
                      axis: .vertical)
                .lineLimit(1...4)
                .font(.caption.monospaced())
            Button(IskraXGroupStrings.text("Check descriptor")) { Task { await previewContact() } }
                .disabled(descriptor.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            if let preview {
                if let name = preview.name { Text(name).font(.headline) }
                LabeledContent(IskraXGroupStrings.text("Contact fingerprint")) {
                    Text(preview.fingerprint).monospaced().textSelection(.enabled)
                }
                TextField(IskraXGroupStrings.text("Independently verified fingerprint"), text: $contactFingerprint)
                    .monospaced()
                Button(IskraXGroupStrings.text("Trust verified contact")) { Task { await trustContact() } }
                    .disabled(verifiedContactFingerprint == nil)
            }
        } header: {
            Text(IskraXGroupStrings.text("Verify a group contact"))
        } footer: {
            Text(IskraXGroupStrings.text("Check the fingerprint with the contact through a separate trusted channel before saving."))
        }
    }

    private var verifiedContactFingerprint: String? {
        guard let preview, let expected = IskraXGroupDeliveryInput.fingerprint(contactFingerprint),
              expected == IskraXGroupDeliveryInput.fingerprint(preview.fingerprint) else { return nil }
        return expected
    }

    @discardableResult
    private func setDescriptor(_ input: String) -> Bool {
        guard input.utf8.count <= IskraXGroupDeliveryInput.maxDescriptorBytes else { failed = true; return false }
        if input != descriptor {
            descriptor = input
            contactFingerprint = ""
            preview = nil
        }
        return true
    }

    private func choose(_ input: FileInput) {
        fileInput = input
        importing = true
    }

    private func importFile(_ url: URL) {
        do {
            switch fileInput {
            case let .certificate(slot):
                guard slot == selectedSlot else { return }
                let data = try IskraXAccountsWire.read(url, maxSize: IskraXGroupDeliveryInput.maxCertificateBytes)
                certificate = data.base64EncodedString()
                routeFingerprint = ""
            case .contact:
                let data = try IskraXAccountsWire.read(url, maxSize: IskraXGroupDeliveryInput.maxDescriptorBytes)
                guard let text = String(data: data, encoding: .utf8), setDescriptor(text) else { throw Wire.Failure.invalid }
            }
        } catch { failed = true }
    }

    private func load() async {
        await run {
            let state = try await Wire.send(.init(command: "delivery_settings"), via: account)
            try showRoutes(state)
            if supportsPrivateMedia { try showTransport(state.transport) }
            contacts = state.contacts ?? []
            if !loaded, let first = routes.keys.min() { selectedSlot = first }
            showRouteEditor(for: selectedSlot)
            if capabilities.contains("group_shared_drafts") {
                let settings = try await Wire.send(.init(command: "settings_sync_status"), via: account)
                settingsRoom = settings.settingsRoom
            }
            loaded = true
        }
    }

    private func showTransport(_ value: Wire.Transport?) throws {
        guard let value, (value.mode == .proxied) == (value.proxy != nil) else { throw Wire.Failure.invalid }
        transport = value
        transportMode = value.mode
        proxyKind = value.proxy?.kind ?? .socks5
        proxyAddress = value.proxy?.address ?? ""
    }

    private func saveTransport() async {
        guard let choice = transportChoice, !needsDirectAddress else { return }
        await run {
            let state = try await Wire.send(.init(command: "set_transport", transport: choice), via: account)
            guard state.transport == choice else { throw Wire.Failure.invalid }
            try showRoutes(state)
            try showTransport(state.transport)
            showRouteEditor(for: selectedSlot)
        }
    }

    private func synchronizeDrafts() async {
        guard settingsRoom != nil else { return }
        await run {
            if let drafts, !(await drafts.flushAll()) { throw Wire.Failure.rejected }
            let state = try await Wire.send(.init(command: "sync_settings"), via: account)
            guard let report = state.settingsSync, report.published >= 0, report.received >= 0 else { throw Wire.Failure.invalid }
            settingsReport = report
        }
    }

    private func saveRoute() async {
        guard let routeInput, let expected = IskraXGroupDeliveryInput.fingerprint(routeFingerprint) else { return }
        let slot = selectedSlot
        await run {
            let state = try await Wire.send(.init(command: "set_route", route: routeInput, slot: supportsRelayPool ? slot : nil), via: account)
            let updated = try IskraXGroupDeliveryInput.relayRoutes(state, supportsPool: supportsRelayPool, manual: supportsDefaultRelays)
            guard updated[slot]?.tlsFingerprint == expected else { throw Wire.Failure.invalid }
            try showRoutes(state)
            showRouteEditor(for: selectedSlot)
        }
    }

    private func removeRoute() async {
        let slot = selectedSlot
        await run {
            let state = try await Wire.send(.init(command: "remove_route", slot: supportsRelayPool ? slot : nil), via: account)
            let updated = try IskraXGroupDeliveryInput.relayRoutes(state, supportsPool: supportsRelayPool, manual: supportsDefaultRelays)
            guard updated[slot] == nil else { throw Wire.Failure.invalid }
            try showRoutes(state)
            showRouteEditor(for: selectedSlot)
        }
    }

    private func showRouteEditor(for slot: Int) {
        relay = routes[slot]?.relay ?? ""
        address = routes[slot]?.address ?? ""
        certificate = ""
        routeFingerprint = ""
    }

    private func previewContact() async {
        let exactText = descriptor
        await run {
            let state = try await Wire.send(.init(command: "preview_contact", descriptor: exactText), via: account)
            guard descriptor == exactText, let contact = state.contact else { throw Wire.Failure.invalid }
            preview = contact
        }
    }

    private func trustContact() async {
        guard let preview, let expected = verifiedContactFingerprint else { return }
        let exactText = descriptor
        await run {
            let state = try await Wire.send(.init(command: "trust_contact", descriptor: exactText, expectedFingerprint: expected), via: account)
            guard let confirmed = state.contact, confirmed.id == preview.id,
                  IskraXGroupDeliveryInput.fingerprint(confirmed.fingerprint) == expected,
                  let saved = state.contacts, saved.contains(where: { $0.id == confirmed.id }) else {
                throw Wire.Failure.invalid
            }
            contacts = saved
            setDescriptor("")
        }
    }

    private func run(_ operation: () async throws -> Void) async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do { try await operation() }
        catch is CancellationError {}
        catch { failed = true }
    }
}
#endif
