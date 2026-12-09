#if ISKRA_X_STANDALONE
import AVFoundation
import Foundation

enum IskraXLocalVideo {
    static func supports(_ url: URL) -> Bool {
        url.isFileURL && mimeType(url) != nil
    }

    static func open(_ url: URL) async throws -> AVURLAsset {
        guard url.isFileURL, let mime = mimeType(url) else { throw IskraXGroupWire.Failure.invalid }
        let options: [String: Any] = [
            AVURLAssetReferenceRestrictionsKey: NSNumber(value: AVAssetReferenceRestrictions.forbidAll.rawValue),
            AVURLAssetOverrideMIMETypeKey: mime
        ]
        #if os(macOS)
        let asset = AVURLAsset(url: url, options: options.merging([AVURLAssetShouldSupportAliasDataReferencesKey: false]) { _, new in new })
        #else
        let asset = AVURLAsset(url: url, options: options)
        #endif
        let playable = try await withTimeout(.seconds(8)) {
            let (playable, protected) = try await asset.load(.isPlayable, .hasProtectedContent)
            guard playable, !protected else { return false }
            return try await !asset.loadTracks(withMediaType: .video).isEmpty
        }
        guard playable else { throw IskraXGroupWire.Failure.invalid }
        return asset
    }

    private static func mimeType(_ url: URL) -> String? {
        switch url.pathExtension.lowercased() {
        case "mp4", "m4v": "video/mp4"
        case "mov": "video/quicktime"
        default: nil
        }
    }
}
#endif
