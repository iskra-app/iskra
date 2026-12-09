#if DEBUG
import Foundation
import Testing
@testable import IskraFeatures

struct IskraXGroupDeliveryTests {
    @Test("Group routes require a literal address, matching WSS port and verified certificate digest")
    func pinnedRoute() {
        let certificate = Data("abc".utf8).base64EncodedString()
        let fingerprint = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        let relay = "wss://relay.invalid:444/chats"
        let route = IskraXGroupDeliveryInput.route(relay: relay, address: "[::1]:444", certificate: certificate,
                                                    expectedPin: fingerprint.uppercased())
        #expect(route == .init(relay: relay, address: "[::1]:444", caDer: certificate))
        #expect(IskraXGroupDeliveryInput.canonicalAddress("192.0.2.1:00443") == "192.0.2.1:443")
        #expect(IskraXGroupDeliveryInput.canonicalAddress("relay.invalid:444") == nil)
        #expect(IskraXGroupDeliveryInput.canonicalAddress("[::1]:0") == nil)
        #expect(IskraXGroupDeliveryInput.route(relay: relay, address: "[::1]:445", certificate: certificate,
                                               expectedPin: fingerprint) == nil)
        #expect(IskraXGroupDeliveryInput.route(relay: relay, address: "192.0.2.1:444", certificate: certificate,
                                               expectedPin: String(repeating: "0", count: 64)) == nil)
    }

    @Test("Proxy-only relay metadata omits the direct socket while preserving the original WSS origin")
    func proxyOnlyRoute() throws {
        let relay = "wss://relay.invalid/chats"
        let certificate = Data("abc".utf8).base64EncodedString()
        let fingerprint = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        let input = try #require(IskraXGroupDeliveryInput.route(relay: relay, address: "", certificate: certificate,
                                                               expectedPin: fingerprint, requiresDirectAddress: false))
        #expect(input.address == nil)
        #expect(IskraXGroupDeliveryInput.route(relay: relay, address: "", certificate: certificate,
                                               expectedPin: fingerprint) == nil)
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        let route = try #require(JSONSerialization.jsonObject(with: encoder.encode(input)) as? [String: String])
        #expect(route == ["relay": relay, "ca_der": certificate])

        let proxy = IskraXGroupWire.Transport(mode: .proxied, proxy: .init(kind: .httpConnect, address: "127.0.0.1:8080"))
        let config = try encoder.encode(IskraXGroupWire.Request(command: "set_transport", transport: proxy))
        let response = try IskraXGroupWire.decode(Data("""
        {"version":1,"data":{"transport":{"mode":"private","proxy":{"kind":"http_connect","address":"127.0.0.1:8080"}}}}
        """.utf8))
        #expect(response.transport == proxy)
        let request = try #require(JSONSerialization.jsonObject(with: config) as? [String: Any])
        let encodedTransport = try #require(request["transport"] as? [String: Any])
        #expect(encodedTransport["mode"] as? String == "private")
        #expect(encodedTransport["proxy"] as? [String: String] == ["kind": "http_connect", "address": "127.0.0.1:8080"])
    }

    @Test("Relay pool edits address one exact slot while older SDKs keep a single route")
    func relaySlots() throws {
        typealias Wire = IskraXGroupWire
        let primary = """
        {"slot":1,"relay":"wss://primary.invalid/","address":"192.0.2.1:443","tls_fingerprint":"primary"}
        """
        let alternate = """
        {"slot":4,"relay":"wss://alternate.invalid/","address":"192.0.2.2:443","tls_fingerprint":"alternate"}
        """
        func settings(route: String, routes: String) throws -> Wire.Snapshot {
            try Wire.decode(Data("""
            {"version":1,"data":{"route":\(route),"routes":\(routes)}}
            """.utf8))
        }
        let both = try settings(route: primary, routes: "[\(primary),\(alternate)]")
        let indexed = try IskraXGroupDeliveryInput.relayRoutes(both, supportsPool: true)
        #expect(indexed[1]?.tlsFingerprint == "primary")
        #expect(indexed[4]?.tlsFingerprint == "alternate")
        #expect(indexed[2] == nil)
        let afterRemoval = try settings(route: alternate, routes: "[\(alternate)]")
        let remaining = try IskraXGroupDeliveryInput.relayRoutes(afterRemoval, supportsPool: true)
        #expect(Set(remaining.keys) == [4])
        let legacy = try settings(route: primary.replacingOccurrences(of: "\"slot\":1,", with: ""), routes: "null")
        #expect(try IskraXGroupDeliveryInput.relayRoutes(legacy, supportsPool: false)[1]?.tlsFingerprint == "primary")
        #expect(throws: (any Error).self) { try IskraXGroupDeliveryInput.relayRoutes(legacy, supportsPool: true) }
        let duplicate = try settings(route: primary, routes: "[\(primary),\(primary)]")
        #expect(throws: (any Error).self) { try IskraXGroupDeliveryInput.relayRoutes(duplicate, supportsPool: true) }

        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        let remove = try encoder.encode(Wire.Request(command: "remove_route", slot: 4))
        let request = try #require(JSONSerialization.jsonObject(with: remove) as? [String: AnyHashable])
        #expect(request == ["command": "remove_route", "slot": 4])
        let legacyRemove = try encoder.encode(Wire.Request(command: "remove_route"))
        let oldRequest = try #require(JSONSerialization.jsonObject(with: legacyRemove) as? [String: String])
        #expect(oldRequest == ["command": "remove_route"])
    }

    @Test("Sync status distinguishes a missing contact proof from success")
    func waitingStatus() throws {
        let body = Data("""
        {"version":1,"data":{"sync":{"published":0,"received":0,"queued":3,"status":"waiting_for_contact"}}}
        """.utf8)
        let report = try #require(try IskraXGroupWire.decode(body).sync)
        #expect(report.status == .waitingForContact)
        #expect(report.published == 0)
        #expect(report.queued == 3)
    }

    @Test("Invitation acceptance keeps the prepared handle separate from the incoming event")
    func invitationIdentifiers() throws {
        let body = Data("""
        {"version":1,"data":{"invite":{"id":"prepared","descriptor":"exact descriptor","fingerprint":"fingerprint"},
        "invites":[{"id":"received-event","account":"unverified sender","room":"group","epoch":3}]}}
        """.utf8)
        let snapshot = try IskraXGroupWire.decode(body)
        let prepared = try #require(snapshot.invite)
        let hint = try #require(snapshot.invites?.first)
        #expect(prepared.descriptor == "exact descriptor")
        #expect(hint.account == "unverified sender")
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        let request = IskraXGroupWire.Request(command: "accept_invite", name: "My group", id: prepared.id, eventId: hint.id)
        let decoded = try #require(try JSONSerialization.jsonObject(with: encoder.encode(request)) as? [String: String])
        #expect(decoded["id"] == "prepared")
        #expect(decoded["event_id"] == "received-event")
        #expect(decoded["account"] == nil)
    }

    @Test("Room contact descriptors and per-device roster selections retain their exact wire identities")
    func groupContactDevices() throws {
        let body = Data("""
        {"version":1,"data":{"contact_card":{"descriptor":"exact room leaf","fingerprint":"fingerprint"},
        "contacts":[{"account":"root","device":"device-one","fingerprint":"pin"},
        {"account":"root","device":"device-two","fingerprint":"pin"}]}}
        """.utf8)
        let snapshot = try IskraXGroupWire.decode(body)
        #expect(snapshot.contactCard?.descriptor == "exact room leaf")
        let ids = try #require(snapshot.contacts?.map(\.id))
        #expect(ids == ["root:device-one", "root:device-two"])

        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        let request = IskraXGroupWire.Request(command: "accept_invite", name: "My group", id: "prepared", eventId: "offer",
                                                contacts: [.init(account: "root", device: "device-two")])
        let decoded = try #require(try JSONSerialization.jsonObject(with: encoder.encode(request)) as? [String: Any])
        #expect(decoded["contacts"] as? [[String: String]] == [["account": "root", "device": "device-two"]])
    }
}
#endif
