#if DEBUG
import Foundation
import Testing
@testable import IskraFeatures

struct IskraXAccountsWireTests {
    @Test("Vault preview preserves verified text and gaps while clearing the wire buffer")
    func vaultPreview() throws {
        var wire = Data("""
        {"version":1,"data":{"total":2,"missing":1,
        "messages":[{"id":"test","text":"<synthetic>","truncated":true}]}}
        """.utf8)

        let preview = try IskraXAccountsWire.decodeVaultPreview(&wire)

        #expect(preview.total == 2)
        #expect(preview.missing == 1)
        #expect(preview.messages.first?.text == "<synthetic>")
        #expect(preview.messages.first?.truncated == true)
        #expect(wire.allSatisfy { $0 == 0 })
    }

    @Test("Vault preview forwards a refused checkpoint without using any plaintext response")
    func vaultCheckpointRefusal() throws {
        var wire = Data(#"{"version":1,"error":"checkpoint"}"#.utf8)

        #expect(throws: IskraXAccountsWire.Failure.refused("checkpoint")) {
            try IskraXAccountsWire.decodeVaultPreview(&wire)
        }
        #expect(wire.allSatisfy { $0 == 0 })
    }

    @Test("Vault export reports the new file or a no-overwrite refusal")
    func vaultExport() throws {
        let success = Data(#"{"version":1,"data":{"filename":"iskra-vault-2-example.html"}}"#.utf8)
        let refused = Data(#"{"version":1,"error":"file_exists"}"#.utf8)
        #expect(try IskraXAccountsWire.decodeVaultExport(success) == "iskra-vault-2-example.html")
        #expect(throws: IskraXAccountsWire.Failure.refused("file_exists")) {
            try IskraXAccountsWire.decodeVaultExport(refused)
        }
    }
}
#endif
