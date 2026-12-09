#if ISKRA_X_STANDALONE
import Darwin
import Foundation
import ImageIO
import UniformTypeIdentifiers

/// A single picker selection bound to the active account and its local device.
struct IskraXPhotoImport: Sendable {
    static let maximumBytes = 64 * 1024 * 1024
    private static let chunkBytes = 256 * 1024

    let account: UInt64
    let directory: URL
    let validate: @Sendable () throws -> Void

    /// NSItemProvider's borrowed URL is valid only until its callback returns.
    func copyStillPhoto(from source: URL) throws -> URL {
        try validate()
        let scoped = source.startAccessingSecurityScopedResource()
        defer { if scoped { source.stopAccessingSecurityScopedResource() } }
        let descriptor = source.withUnsafeFileSystemRepresentation { path in
            path.map { Darwin.open($0, O_RDONLY | O_NOFOLLOW | O_NONBLOCK) } ?? -1
        }
        guard descriptor >= 0 else { throw IskraXFixtureClient.Failure.storage }
        let input = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)
        defer { try? input.close() }
        var attributes = stat()
        guard fstat(descriptor, &attributes) == 0, attributes.st_mode & S_IFMT == S_IFREG,
              (1...Int64(Self.maximumBytes)).contains(attributes.st_size) else {
            throw IskraXFixtureClient.Failure.invalidResponse
        }

        let manager = FileManager.default
        let pending = directory.appending(component: UUID().uuidString)
        defer { try? manager.removeItem(at: pending) }
        var privacy: [FileAttributeKey: Any] = [.posixPermissions: 0o600]
        #if os(iOS)
        privacy[.protectionKey] = FileProtectionType.complete
        #endif
        guard manager.createFile(atPath: pending.path, contents: nil, attributes: privacy) else {
            throw IskraXFixtureClient.Failure.storage
        }
        let output = try FileHandle(forWritingTo: pending)
        defer { try? output.close() }
        let expected = Int(attributes.st_size)
        var written = 0
        while written < expected {
            guard manager.fileExists(atPath: directory.path) else { throw CancellationError() }
            guard let chunk = try input.read(upToCount: min(Self.chunkBytes, expected - written)), !chunk.isEmpty else {
                throw IskraXFixtureClient.Failure.invalidResponse
            }
            try output.write(contentsOf: chunk)
            written += chunk.count
        }
        if let trailing = try input.read(upToCount: 1), !trailing.isEmpty {
            throw IskraXFixtureClient.Failure.invalidResponse
        }
        try output.close()

        guard let image = CGImageSourceCreateWithURL(pending as CFURL, nil),
              CGImageSourceGetCount(image) == 1, CGImageSourceGetStatus(image) == .statusComplete,
              let identifier = CGImageSourceGetType(image) as String?, let type = UTType(identifier),
              [.jpeg, .png, .heic, .heif].contains(type), let suffix = type.preferredFilenameExtension else {
            throw IskraXFixtureClient.Failure.invalidResponse
        }
        try validate()
        let file = directory.appending(component: "photo.\(suffix)")
        try manager.moveItem(at: pending, to: file)
        return file
    }

    func discard() {
        try? FileManager.default.removeItem(at: directory)
    }
}
#endif
