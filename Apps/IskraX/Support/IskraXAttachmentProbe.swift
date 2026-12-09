#if DEBUG
import AVFoundation
import CoreGraphics
import CryptoKit
import Foundation
import ImageIO
import Synchronization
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
            let first = try await IskraXClassicProbe.activate(client, kit: folder.appending(component: "recovery.iskra"),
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
            if await client.supportsBoundAttachmentWorkspace() {
                try await checkGroupTransport(client: client, cachedRequest: restore, expected: fixture)
            }
            let editedCopy = try await checkEditedPhoto(client: client, room: room, stored: stored, fixtureFolder: folder)
            let library = try await checkPhotoLibrary(client: client, room: room, stored: stored, fixtureFolder: folder)
            let voice = try await checkVoiceAttachment(client: client, room: room, stored: stored)
            defer { voice.lease.discard() }
            let video = try await checkVideoAttachment(client: client, room: room, folder: folder)
            let stale = try await client.reserveLibraryImport()
            defer { stale.discard() }
            let signalled = Mutex(false)
            let observer = NotificationCenter.default.addObserver(forName: IskraXAccountClient.mediaScopeChange,
                                                                  object: nil, queue: nil) { _ in
                signalled.withLock { $0 = true }
            }
            defer { NotificationCenter.default.removeObserver(observer) }
            let second = try await IskraXClassicProbe.activate(client, kit: folder.appending(component: "second-recovery.iskra"),
                                                              name: "Other attachment probe account")
            guard first != second else { throw CheckFailure(check: "photo account scope fixture") }
            do {
                _ = try stale.copyStillPhoto(from: folder.appending(component: "provider.jpg"))
                throw CheckFailure(check: "stale library handoff after account switch")
            } catch IskraXFixtureClient.Failure.storage {}
            for _ in 0..<20 where !signalled.withLock({ $0 }) { try await Task.sleep(for: .milliseconds(50)) }
            let attemptedAudio = voice.lease.directory.appending(component: "stale-voice.m4a")
            let recorder = VoiceRecorder()
            await recorder.start(output: attemptedAudio) { (try? voice.lease.validate()) != nil }
            guard signalled.withLock({ $0 }), recorder.state == .idle,
                  !manager.fileExists(atPath: attemptedAudio.path) else {
                throw CheckFailure(check: "stale voice recorder opened after account switch")
            }
            do {
                try await client.validateMediaLease(library.handoff, file: library.file)
                throw CheckFailure(check: "copied photo from another account")
            } catch IskraXFixtureClient.Failure.storage {}
            do {
                try await client.validateMediaLease(voice.lease, file: voice.unfinished)
                throw CheckFailure(check: "recording from another account")
            } catch IskraXFixtureClient.Failure.storage {}
            print("Iskra X attachments: stale photo transfer and re-use rejected after account switch")
            try await client.emergencyLock()
            let erased = try await client.erasureProbeState(probeID)
            guard !erased.hasKey, !manager.fileExists(atPath: root.path), !manager.fileExists(atPath: editedCopy.path),
                  !manager.fileExists(atPath: library.file.path), !manager.fileExists(atPath: voice.unfinished.path),
                  !manager.fileExists(atPath: voice.restored.path), !manager.fileExists(atPath: video.path),
                  try Data(contentsOf: source) == fixture else {
                throw CheckFailure(check: "emergency erasure boundary")
            }
            do {
                _ = try library.handoff.copyStillPhoto(from: source)
                throw CheckFailure(check: "stale library handoff after erasure")
            } catch IskraXFixtureClient.Failure.storage {}
            do {
                _ = try await request("status", to: client, fields: fields)
                throw CheckFailure(check: "pre-erasure attachment handle")
            } catch IskraXFixtureClient.Failure.storage {}
            await client.close()
            try await client.open(probeID: probeID)
            guard !(await client.isEmergencyLocked()) else { throw CheckFailure(check: "fresh reopen after erasure") }
            do {
                try await client.openAttachmentWorkspace()
                throw CheckFailure(check: "attachment access without an account")
            } catch IskraXFixtureClient.Failure.storage {}
            await client.close()
            try await client.removeProbeData(probeID)
        } catch {
            await client.close()
            try? await client.removeProbeData(probeID)
            throw error
        }
    }

    private static func checkGroupTransport(client: IskraXAccountClient, cachedRequest: [String: Any],
                                            expected: Data) async throws {
        let relay = try await IskraXGroupWire.send(.init(command: "list"), via: client)
        guard relay.capabilities?.contains("group_private_media_transport") == true else {
            throw CheckFailure(check: "group media transport capability")
        }
        await client.closeAttachmentWorkspace()
        let proxy = IskraXGroupWire.Transport(mode: .proxied, proxy: .init(kind: .socks5, address: "127.0.0.1:51312"))
        let changed = try await IskraXGroupWire.send(.init(command: "set_transport", transport: proxy), via: client)
        guard changed.transport == proxy else { throw CheckFailure(check: "pinned group transport selection") }
        try await client.openAttachmentWorkspace()
        var repeatRestore = cachedRequest
        repeatRestore["filename"] = "private-cache-probe.bin"
        let restored = try await request("restore", to: client, fields: repeatRestore)
        guard let path = restored["path"] as? String, try Data(contentsOf: URL(filePath: path)) == expected else {
            throw CheckFailure(check: "bound group uses verified offline attachment cache")
        }
        await client.closeAttachmentWorkspace()
        let direct = try await IskraXGroupWire.send(.init(command: "set_transport", transport: .direct), via: client)
        guard direct.transport == .direct else { throw CheckFailure(check: "group transport reset") }
        try await client.openAttachmentWorkspace()
        print("Iskra X attachments: selected group transport, scoped attachment workspace and verified offline cache confirmed")
    }

    private static func checkVoiceAttachment(client: IskraXAccountClient, room: String, stored: URL) async throws
        -> (lease: IskraXMediaLease, unfinished: URL, restored: URL) {
        let lease = try await client.reserveVoiceCapture()
        let source = lease.directory.appending(component: "voice.m4a")
        guard lease.directory.deletingLastPathComponent() == stored,
              try permissions(lease.directory) == 0o700,
              try lease.directory.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup == true else {
            throw CheckFailure(check: "voice private media lease")
        }
        try writeTestAudio(to: source)
        try await client.validateMediaLease(lease, file: source)
        let bytes = try Data(contentsOf: source)
        let operation = try IskraXNativeConversationClient.nonce()
        var fields: [String: Any] = ["operation": operation, "room": room, "source": source.path]
        let staged = try await request("prepare", to: client, fields: fields)
        guard staged["bytes"] as? Int == bytes.count else { throw CheckFailure(check: "voice encryption") }
        try FileManager.default.removeItem(at: source)
        fields.removeValue(forKey: "source")
        fields["routes"] = [String]()
        fields["filename"] = source.lastPathComponent
        let reply = try await request("restore", to: client, fields: fields)
        guard let path = reply["path"] as? String else { throw CheckFailure(check: "offline voice restore") }
        let restored = URL(filePath: path)
        let player = try AVAudioPlayer(contentsOf: restored)
        guard try Data(contentsOf: restored) == bytes, (0.9...1.2).contains(player.duration) else {
            throw CheckFailure(check: "verified AAC playback input")
        }
        try writeTestAudio(to: source)
        print("Iskra X attachments: protected voice staging, offline encrypted restore and AAC decode verified")
        return (lease, source, restored)
    }

    private static func writeTestAudio(to url: URL) throws {
        guard let format = AVAudioFormat(standardFormatWithSampleRate: 24_000, channels: 1),
              let signal = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 24_000),
              let frames = signal.floatChannelData?[0] else { throw CheckFailure(check: "synthetic audio buffer") }
        signal.frameLength = 24_000
        for index in 0..<24_000 { frames[index] = Float(sin(Double(index) * 2 * .pi / 120)) * 0.1 }
        let output = try AVAudioFile(forWriting: url, settings: [
            AVFormatIDKey: kAudioFormatMPEG4AAC, AVSampleRateKey: 24_000,
            AVNumberOfChannelsKey: 1, AVEncoderBitRateKey: 48_000
        ])
        try output.write(from: signal)
    }

    private static func checkVideoAttachment(client: IskraXAccountClient, room: String, folder: URL) async throws -> URL {
        let movie = folder.appending(component: "fixture.mov")
        try writeTestVideo(to: movie)
        let bytes = try Data(contentsOf: movie)
        let selection = try await client.reserveLibraryImport()
        defer { selection.discard() }
        let imported = try await selectFixture(movie, as: .quickTimeMovie, into: selection)
        try await client.validateMediaLease(selection, file: imported)
        guard imported.pathExtension == "mov", try Data(contentsOf: imported) == bytes,
              try permissions(imported) == 0o600 else { throw CheckFailure(check: "private original movie import") }
        let operation = try IskraXNativeConversationClient.nonce()
        let staged = try await request("prepare", to: client, fields: [
            "operation": operation, "room": room, "source": imported.path
        ])
        guard staged["bytes"] as? Int == bytes.count else { throw CheckFailure(check: "video encryption") }
        let reply = try await request("restore", to: client, fields: [
            "operation": operation, "room": room, "routes": [String](), "filename": movie.lastPathComponent
        ])
        guard let path = reply["path"] as? String else { throw CheckFailure(check: "offline video restore") }
        let restored = URL(filePath: path)
        let asset = try await IskraXLocalVideo.open(restored)
        guard asset.referenceRestrictions == .forbidAll, try Data(contentsOf: restored) == bytes else {
            throw CheckFailure(check: "verified local video references")
        }
        let external = folder.appending(component: "stream.mp4")
        let playlist = "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\nhttp://127.0.0.1:1/fixture.ts\n#EXT-X-ENDLIST\n"
        try Data(playlist.utf8).write(to: external)
        let invalid = try await client.reserveLibraryImport()
        defer { invalid.discard() }
        do {
            _ = try await selectFixture(external, as: .mpeg4Movie, into: invalid)
            throw CheckFailure(check: "movie picker accepted a playlist")
        } catch IskraXFixtureClient.Failure.invalidResponse {}
        do {
            _ = try await IskraXLocalVideo.open(external)
        } catch {
            print("Iskra X attachments: verified movie restored locally and remote stream refused")
            return restored
        }
        throw CheckFailure(check: "video treated as a network playlist")
    }

    private static func writeTestVideo(to url: URL) throws {
        // Four synthetic gray frames encoded as baseline H.264. The simulator
        // does not always have an encoder, and this probe checks decoding.
        let encoded = """
        AAAAFGZ0eXBxdCAgAAACAHF0ICAAAALpbW9vdgAAAGxtdmhkAAAAAAAAAAAAAAAAAAAD6AAAA+gAAQAAAQAAAAAA
        AAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA
        AAAAAgAAAnV0cmFrAAAAXHRraGQAAAADAAAAAAAAAAAAAAABAAAAAAAAA+gAAAAAAAAAAAAAAAAAAAAAAAEAAAAA
        AAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAABAAAAAACAAAAAgAAAAAAAkZWR0cwAAABxlbHN0AAAAAAAAAAEAAAPo
        AAAAAAABAAAAAAHtbWRpYQAAACBtZGhkAAAAAAAAAAAAAAAAAABAAAAAQAB//wAAAAAALWhkbHIAAAAAbWhscnZp
        ZGUAAAAAAAAAAAAAAAAMVmlkZW9IYW5kbGVyAAABmG1pbmYAAAAUdm1oZAAAAAEAAAAAAAAAAAAAACxoZGxyAAAA
        AGRobHJ1cmwgAAAAAAAAAAAAAAAAC0RhdGFIYW5kbGVyAAAAJGRpbmYAAAAcZHJlZgAAAAAAAAABAAAADHVybCAA
        AAABAAABLHN0YmwAAACkc3RzZAAAAAAAAAABAAAAlGF2YzEAAAAAAAAAAQAAAABGRk1QAAACAAAAAgAAIAAgAEgA
        AABIAAAAAAAAAAEMTGF2YyBsaWJ4MjY0AAAAAAAAAAAAAAAAAAAAAAAAAAAY//8AAAAuYXZjQwFCwAr/4QAWZ0LA
        CtkJbARAAAADAEAAAAMCA8SJkgEABWjLg8sgAAAAEHBhc3AAAAABAAAAAQAAABhzdHRzAAAAAAAAAAEAAAAEAAAQ
        AAAAABRzdHNzAAAAAAAAAAEAAAABAAAAHHN0c2MAAAAAAAAAAQAAAAEAAAAEAAAAAQAAACRzdHN6AAAAAAAAAAAA
        AAAEAAAChQAAAAoAAAAKAAAACgAAABRzdGNvAAAAAAAAAAEAAAMNAAAACHdpZGUAAAKrbWRhdAAAAnAGBf//bNxF
        6b3m2Ui3lizYINkj7u94MjY0IC0gY29yZSAxNjUgcjMyMjIgYjM1NjA1YSAtIEguMjY0L01QRUctNCBBVkMgY29k
        ZWMgLSBDb3B5bGVmdCAyMDAzLTIwMjUgLSBodHRwOi8vd3d3LnZpZGVvbGFuLm9yZy94MjY0Lmh0bWwgLSBvcHRp
        b25zOiBjYWJhYz0wIHJlZj0zIGRlYmxvY2s9MTowOjAgYW5hbHlzZT0weDE6MHgxMTEgbWU9aGV4IHN1Ym1lPTcg
        cHN5PTEgcHN5X3JkPTEuMDA6MC4wMCBtaXhlZF9yZWY9MSBtZV9yYW5nZT0xNiBjaHJvbWFfbWU9MSB0cmVsbGlz
        PTEgOHg4ZGN0PTAgY3FtPTAgZGVhZHpvbmU9MjEsMTEgZmFzdF9wc2tpcD0xIGNocm9tYV9xcF9vZmZzZXQ9LTIg
        dGhyZWFkcz0xIGxvb2thaGVhZF90aHJlYWRzPTEgc2xpY2VkX3RocmVhZHM9MCBucj0wIGRlY2ltYXRlPTEgaW50
        ZXJsYWNlZD0wIGJsdXJheV9jb21wYXQ9MCBjb25zdHJhaW5lZF9pbnRyYT0wIGJmcmFtZXM9MCB3ZWlnaHRwPTAg
        a2V5aW50PTI1MCBrZXlpbnRfbWluPTQgc2NlbmVjdXQ9NDAgaW50cmFfcmVmcmVzaD0wIHJjX2xvb2thaGVhZD00
        MCByYz1jcmYgbWJ0cmVlPTEgY3JmPTIzLjAgcWNvbXA9MC42MCBxcG1pbj0wIHFwbWF4PTY5IHFwc3RlcD00IGlw
        X3JhdGlvPTEuNDAgYXE9MToxLjAwAIAAAAANZYiEBLyYoAAgLyddeAAAAAZBmjgJeWAAAAAGQZpUAj5YAAAABkGa
        YBDywA==
        """
        guard let content = Data(base64Encoded: encoded, options: .ignoreUnknownCharacters) else {
            throw CheckFailure(check: "synthetic video fixture")
        }
        try content.write(to: url)
    }

    private static func checkPhotoLibrary(client: IskraXAccountClient, room: String, stored: URL, fixtureFolder: URL) async throws
        -> (file: URL, handoff: IskraXMediaLease) {
        let manager = FileManager.default
        let fixture = try taggedPhoto()
        let original = fixtureFolder.appending(component: "provider.jpg")
        try fixture.write(to: original)
        let selected = try await client.reserveLibraryImport()
        let file = try await selectFixture(original, as: .jpeg, into: selected)
        try await client.validateMediaLease(selected, file: file)
        guard file.deletingLastPathComponent().deletingLastPathComponent() == stored,
              try permissions(file) == 0o600, try permissions(selected.directory) == 0o700,
              try Data(contentsOf: file) == fixture else { throw CheckFailure(check: "private exact photo copy") }

        let originalOperation = try IskraXNativeConversationClient.nonce()
        let result = try await request("prepare", to: client, fields: [
            "room": room, "operation": originalOperation, "source": file.path
        ])
        guard result["bytes"] as? Int == fixture.count else { throw CheckFailure(check: "library file encrypted in SDK") }

        let canceled = try await client.reserveLibraryImport()
        canceled.discard()
        do {
            _ = try canceled.copyStillPhoto(from: original)
            throw CheckFailure(check: "canceled library handoff")
        } catch IskraXFixtureClient.Failure.storage {}

        let oversized = fixtureFolder.appending(component: "oversized.jpg")
        guard manager.createFile(atPath: oversized.path, contents: nil) else { throw CheckFailure(check: "size fixture") }
        let writer = try FileHandle(forWritingTo: oversized)
        try writer.truncate(atOffset: UInt64(IskraXMediaLease.maximumBytes) + 1)
        try writer.close()
        let rejected = try await client.reserveLibraryImport()
        defer { rejected.discard() }
        do {
            _ = try rejected.copyStillPhoto(from: oversized)
            throw CheckFailure(check: "photo size bound")
        } catch IskraXFixtureClient.Failure.invalidResponse {}
        let wrongType = fixtureFolder.appending(component: "not-an-image.jpg")
        try Data("Synthetic nonimage".utf8).write(to: wrongType)
        do {
            _ = try rejected.copyStillPhoto(from: wrongType)
            throw CheckFailure(check: "image format bound")
        } catch IskraXFixtureClient.Failure.invalidResponse {}
        guard try manager.contentsOfDirectory(atPath: rejected.directory.path).isEmpty,
              try Data(contentsOf: original) == fixture else { throw CheckFailure(check: "temporary library cleanup") }
        print("Iskra X attachments: system file representation, private bounded still copy, type refusal and cancel verified")
        return (file, selected)
    }

    private static func selectFixture(_ file: URL, as type: UTType, into lease: IskraXMediaLease) async throws -> URL {
        let provider = NSItemProvider()
        provider.registerFileRepresentation(forTypeIdentifier: type.identifier, fileOptions: [], visibility: .all) { completion in
            completion(file, false, nil)
            return nil
        }
        return try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<URL, any Error>) in
            if IskraXPhotoLibraryPicker.copySelection(provider, into: lease, completion: {
                continuation.resume(with: $0)
            }) == nil {
                continuation.resume(throwing: CheckFailure(check: "media file provider"))
            }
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
