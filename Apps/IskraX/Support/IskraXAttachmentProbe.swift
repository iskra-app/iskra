#if DEBUG
import CoreGraphics
import CryptoKit
import Foundation
import ImageIO
import UniformTypeIdentifiers

@MainActor
enum IskraXAttachmentProbe {
    nonisolated static func runAndExit() -> Never {
        Task { @MainActor in
            do {
                try await run()
                print("Iskra X attachments: sealed cache, cross-room isolation, verified restore and emergency erasure verified")
                exit(0)
            } catch let failure as CheckFailure {
                print("Iskra X attachments: verification failed at \(failure.check)")
                exit(1)
            } catch {
                print("Iskra X attachments: verification failed")
                exit(1)
            }
        }
        Task.detached {
            try? await Task.sleep(for: .seconds(90))
            print("Iskra X attachments: verification timed out")
            exit(2)
        }
        // The shared editor uses SwiftUI's ImageRenderer, which draws on the
        // main thread. Pump that thread's run loop during this headless probe.
        while true { RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.1)) }
    }

    private struct CheckFailure: Error {
        let check: String
    }

    private static func run() async throws {
        let manager = FileManager.default
        let probeID = UUID()
        let folder = manager.temporaryDirectory.appending(component: "Iskra-X-Attachment-Probe-\(probeID)",
                                                          directoryHint: .isDirectory)
        try manager.createDirectory(at: folder, withIntermediateDirectories: false,
                                    attributes: [.posixPermissions: 0o700])
        defer { try? manager.removeItem(at: folder) }
        let client = try IskraXAccountClient()
        try await client.open(probeID: probeID)
        do {
            _ = try await IskraXClassicProbe.activate(client, kit: folder.appending(component: "recovery.iskra"),
                                                     name: "Attachment probe")
            try await client.openGroupWorkspace()
            let created = try await IskraXGroupWire.send(.init(command: "create", name: "Test attachment room"), via: client)
            let other = try await IskraXGroupWire.send(.init(command: "create", name: "Different attachment room"), via: client)
            guard let room = created.room?.id, let otherRoom = other.room?.id, room != otherRoom else {
                throw CheckFailure(check: "group setup")
            }
            try await client.openAttachmentWorkspace()
            let filename = "sample.bin"
            let source = folder.appending(component: filename)
            let fixture = Data(repeating: 0xa2, count: 250_003)
            try fixture.write(to: source, options: .atomic)
            let operation = try IskraXNativeConversationClient.nonce()
            let fields: [String: Any] = ["operation": operation, "room": room]
            var prepare = fields
            prepare["source"] = source.path
            let staged = try await request("prepare", to: client, fields: prepare)
            guard staged["chunks"] as? Int == 1, staged["bytes"] as? Int == fixture.count,
                  staged["uploaded"] as? Bool == false else { throw CheckFailure(check: "staging") }

            let erasure = try await client.erasureProbeState(probeID)
            guard let stored = erasure.locations.first, erasure.hasKey else { throw CheckFailure(check: "scoped key") }
            let root = stored.appending(component: "attachments").resolvingSymlinksInPath()
            try checkSealedCache(root, fixture: fixture)

            await client.closeAttachmentWorkspace()
            try await client.openAttachmentWorkspace()
            let reopened = try await request("status", to: client, fields: fields)
            guard reopened["bytes"] as? Int == fixture.count else { throw CheckFailure(check: "reopened manifest") }
            let crossRoom = try await reply("restore", to: client, fields: [
                "operation": operation, "room": otherRoom, "routes": [String](), "filename": filename
            ])
            guard crossRoom["error"] is String, crossRoom["data"] == nil else {
                throw CheckFailure(check: "cross-room restore")
            }
            var restore = fields
            restore["routes"] = [String]()
            restore["filename"] = filename
            let restored = try await request("restore", to: client, fields: restore)
            guard let path = restored["path"] as? String else { throw CheckFailure(check: "restore path") }
            let copy = URL(filePath: path).resolvingSymlinksInPath()
            guard copy.pathComponents.starts(with: root.pathComponents),
                  try Data(contentsOf: copy) == fixture,
                  try permissions(copy) == 0o600 else {
                throw CheckFailure(check: "private verified export")
            }
            let editedCopy = try await checkEditedPhoto(client: client, room: room, stored: stored, fixtureFolder: folder)
            try await client.emergencyLock()
            let erased = try await client.erasureProbeState(probeID)
            guard !erased.hasKey, !manager.fileExists(atPath: root.path), !manager.fileExists(atPath: editedCopy.path),
                  try Data(contentsOf: source) == fixture else {
                throw CheckFailure(check: "emergency erasure boundary")
            }
            do {
                _ = try await request("status", to: client, fields: fields)
                throw CheckFailure(check: "pre-erasure attachment handle")
            } catch IskraXFixtureClient.Failure.storage {}
            await client.close()
            try await client.open(probeID: probeID)
            guard await client.isEmergencyLocked() else { throw CheckFailure(check: "recovery-only reopen") }
            do {
                try await client.openAttachmentWorkspace()
                throw CheckFailure(check: "attachment access in recovery mode")
            } catch IskraXFixtureClient.Failure.storage {}
            await client.close()
            try await client.removeProbeData(probeID)
        } catch {
            await client.close()
            try? await client.removeProbeData(probeID)
            throw error
        }
    }

    private static func checkEditedPhoto(client: IskraXAccountClient, room: String, stored: URL,
                                         fixtureFolder: URL) async throws -> URL {
        let tagged = try taggedPhoto()
        let original = fixtureFolder.appending(component: "tagged-original.jpg")
        try tagged.write(to: original)
        guard let source = CGImageSourceCreateWithData(tagged as CFData, nil),
              let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
              properties[kCGImagePropertyGPSDictionary] != nil,
              !PhotoMetadata.isClean(tagged), let photo = EditablePhoto(attachmentData: tagged) else {
            throw CheckFailure(check: "tagged photo fixture")
        }
        let operation = try IskraXNativeConversationClient.nonce()
        do {
            _ = try await client.prepareEditedPhoto(tagged, room: room, operation: operation)
            throw CheckFailure(check: "GPS-bearing edited photo refusal")
        } catch IskraXFixtureClient.Failure.invalidResponse {}
        var edits = PhotoEdits(base: photo.size)
        edits.turn()
        edits.crop = CGRect(x: 0, y: 0, width: 48, height: 56)
        guard let rendered = photo.render(edits), PhotoMetadata.cleanEditedExtension(rendered) == "jpg",
              let encoded = CGImageSourceCreateWithData(rendered as CFData, nil),
              let pixels = CGImageSourceCreateImageAtIndex(encoded, 0, nil), pixels.width == 48, pixels.height == 56 else {
            throw CheckFailure(check: "cropped export without source metadata")
        }
        let prepared = try await client.prepareEditedPhoto(rendered, room: room, operation: operation)
        guard prepared.fileExtension == "jpg",
              let envelope = try JSONSerialization.jsonObject(with: prepared.reply) as? [String: Any],
              let details = envelope["data"] as? [String: Any], details["bytes"] as? Int == rendered.count else {
            throw CheckFailure(check: "encrypted photo preparation")
        }
        let remaining = try FileManager.default.contentsOfDirectory(at: stored, includingPropertiesForKeys: nil)
        guard !remaining.contains(where: { $0.lastPathComponent.hasPrefix("Photo-Edit-") }),
              try Data(contentsOf: original) == tagged else { throw CheckFailure(check: "editor scratch cleanup") }
        let restored = try await request("restore", to: client, fields: [
            "room": room, "operation": operation, "routes": [String](), "filename": "edited.jpg"
        ])
        guard let path = restored["path"] as? String else { throw CheckFailure(check: "edited photo restore") }
        let file = URL(filePath: path)
        guard try Data(contentsOf: file) == rendered, try permissions(file) == 0o600 else {
            throw CheckFailure(check: "verified edited photo bytes")
        }
        print("Iskra X attachments: shared crop and rotation, EXIF/GPS refusal, encrypted edit and original preservation verified")
        return file
    }

    private static func taggedPhoto() throws -> Data {
        guard let image = CGContext(data: nil, width: 80, height: 60, bitsPerComponent: 8, bytesPerRow: 0,
                                    space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)
        else { throw CheckFailure(check: "synthetic photo context") }
        image.setFillColor(red: 0, green: 0.4, blue: 1, alpha: 1)
        image.fill(CGRect(x: 0, y: 0, width: 80, height: 60))
        let bytes = NSMutableData()
        guard let pixels = image.makeImage(),
              let destination = CGImageDestinationCreateWithData(bytes, UTType.jpeg.identifier as CFString, 1, nil)
        else { throw CheckFailure(check: "synthetic photo encoder") }
        let properties: [CFString: Any] = [
            kCGImagePropertyGPSDictionary: [kCGImagePropertyGPSLatitude: 32.5, kCGImagePropertyGPSLatitudeRef: "N",
                                           kCGImagePropertyGPSLongitude: 48.5, kCGImagePropertyGPSLongitudeRef: "E"],
            kCGImagePropertyExifDictionary: [kCGImagePropertyExifDateTimeOriginal: "2026:04:05 06:07:08"],
            kCGImagePropertyTIFFDictionary: [kCGImagePropertyTIFFModel: "Synthetic camera"]
        ]
        CGImageDestinationAddImage(destination, pixels, properties as CFDictionary)
        guard CGImageDestinationFinalize(destination) else { throw CheckFailure(check: "synthetic photo output") }
        return bytes as Data
    }

    private static func checkSealedCache(_ root: URL, fixture: Data) throws {
        let manager = FileManager.default
        let children = try manager.contentsOfDirectory(at: root, includingPropertiesForKeys: nil)
        guard children.count == 1, let workspace = children.first else { throw CheckFailure(check: "attachment scope") }
        let cache = workspace.appending(component: "ciphertext", directoryHint: .isDirectory)
        let exports = workspace.appending(component: "verified-exports", directoryHint: .isDirectory)
        let entries = try manager.contentsOfDirectory(at: cache, includingPropertiesForKeys: nil)
        let preparedExports = try manager.contentsOfDirectory(at: exports, includingPropertiesForKeys: nil)
        guard preparedExports.isEmpty, entries.count == 1, let chunk = entries.first else {
            throw CheckFailure(check: "ciphertext-only staging")
        }
        let ciphertext = try Data(contentsOf: chunk)
        let address = SHA256.hash(data: ciphertext).map { String(format: "%02x", $0) }.joined()
        guard ciphertext.count == fixture.count + 16, ciphertext.range(of: Data(fixture.prefix(64))) == nil,
              address == chunk.lastPathComponent, try permissions(chunk) == 0o600 else {
            throw CheckFailure(check: "private content-addressed ciphertext")
        }
    }

    private static func permissions(_ file: URL) throws -> Int? {
        (try FileManager.default.attributesOfItem(atPath: file.path)[.posixPermissions] as? NSNumber)?.intValue
    }

    private static func request(_ command: String, to client: IskraXAccountClient,
                                fields: [String: Any]) async throws -> [String: Any] {
        let response = try await reply(command, to: client, fields: fields)
        guard let contents = response["data"] as? [String: Any] else { throw CheckFailure(check: command) }
        return contents
    }

    private static func reply(_ command: String, to client: IskraXAccountClient,
                              fields: [String: Any]) async throws -> [String: Any] {
        var object = fields
        object["command"] = command
        let body = try JSONSerialization.data(withJSONObject: object)
        let result = try await client.requestAttachmentWorkspace(body)
        guard let reply = try JSONSerialization.jsonObject(with: result) as? [String: Any],
              reply["version"] as? Int == 1 else {
            throw CheckFailure(check: command)
        }
        return reply
    }
}
#endif
