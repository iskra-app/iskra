#if DEBUG
import Foundation
import Testing
@testable import IskraFeatures

struct IskraXClassicWireTests {
    @Test("The classic room list rejects a snapshot with another encryption profile")
    func exactProfile() throws {
        let classic = Data("""
        {"version":1,"result":"snapshot","rooms":[{"id":"aa","title":"Marmot chat","profile":"marmot_classic"}],"messages":[]}
        """.utf8)
        let accepted = try IskraXClassicWire.decode(classic, expecting: "snapshot")
        #expect(accepted.rooms?.first?.profile == .marmotClassic)

        let native = Data("""
        {"version":1,"result":"snapshot","rooms":[{"id":"aa","title":"Another chat","profile":"native"}],"messages":[]}
        """.utf8)
        #expect(throws: (any Error).self) { try IskraXClassicWire.decode(native, expecting: "snapshot") }
    }

    @Test("Classic relay input only accepts a WSS URL without credentials or fragment")
    func explicitRelay() {
        #expect(IskraXClassicWire.relay(" wss://relay.invalid/path ")?.absoluteString == "wss://relay.invalid/path")
        #expect(IskraXClassicWire.relay("ws://relay.invalid") == nil)
        #expect(IskraXClassicWire.relay("wss://user@relay.invalid") == nil)
        #expect(IskraXClassicWire.relay("wss://relay.invalid/#name") == nil)
        #expect(IskraXClassicWire.publicKey("nsec1test") == nil)
    }
}
#endif
