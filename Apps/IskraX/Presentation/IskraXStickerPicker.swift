#if ISKRA_X_STANDALONE
import ImageIO
import IskraDesign
import SwiftUI
import UniformTypeIdentifiers

enum IskraXSticker {
    static func prepare(_ url: URL) throws -> Data {
        let attributes = try url.resourceValues(forKeys: [.fileSizeKey])
        guard let size = attributes.fileSize, (1...16 * 1024 * 1024).contains(size),
              let source = CGImageSourceCreateWithURL(url as CFURL, nil)
        else { throw IskraXGroupWire.Failure.invalid }
        return try prepare(source)
    }

    static func prepare(_ data: Data) throws -> Data {
        guard data.count <= 80 * 1024 * 1024, let source = CGImageSourceCreateWithData(data as CFData, nil)
        else { throw IskraXGroupWire.Failure.invalid }
        return try prepare(source)
    }

    private static func prepare(_ source: CGImageSource) throws -> Data {
        guard
              CGImageSourceGetCount(source) == 1,
              let kind = CGImageSourceGetType(source) as String?, UTType(kind)?.conforms(to: .image) == true,
              let picture = CGImageSourceCreateThumbnailAtIndex(source, 0, [
                kCGImageSourceCreateThumbnailFromImageAlways: true,
                kCGImageSourceCreateThumbnailWithTransform: true,
                kCGImageSourceThumbnailMaxPixelSize: 320
              ] as CFDictionary) else { throw IskraXGroupWire.Failure.invalid }
        let output = NSMutableData()
        guard let destination = CGImageDestinationCreateWithData(output, UTType.png.identifier as CFString, 1, nil)
        else { throw IskraXGroupWire.Failure.invalid }
        CGImageDestinationAddImage(destination, picture, nil)
        guard CGImageDestinationFinalize(destination), output.length <= 512 * 1024,
              PhotoMetadata.cleanEditedExtension(output as Data) == "png" else {
            throw IskraXGroupWire.Failure.invalid
        }
        return output as Data
    }
}

struct IskraXStickerPicker: View {
    let account: IskraXAccountClient
    let onPick: (Data) -> Void
    @State private var stickers: [String]?
    @State private var failed = false
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Group {
                if failed {
                    ContentUnavailableView("iskraX.sticker.loadFailed", systemImage: "exclamationmark.circle")
                } else if let stickers, stickers.isEmpty {
                    ContentUnavailableView("iskraX.sticker.empty", systemImage: "face.smiling",
                                           description: Text("iskraX.sticker.emptyHelp"))
                } else if let stickers {
                    ScrollView {
                        LazyVGrid(columns: [GridItem(.adaptive(minimum: Theme.Size.stickerCell), spacing: Theme.Spacing.close)]) {
                            ForEach(stickers, id: \.self) { id in
                                IskraXStickerCell(account: account, id: id, onPick: onPick)
                            }
                        }
                        .padding(Theme.Spacing.roomy)
                    }
                } else {
                    ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }
            .navigationTitle(Text("iskraX.sticker.picker"))
            .toolbarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(String(app: Strings.Recovery.close)) { dismiss() }
                }
            }
        }
        #if os(iOS)
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.visible)
        #else
        .frame(minWidth: Theme.Size.listSheetWidth, minHeight: Theme.Size.listSheetHeight)
        #endif
        .task {
            do { stickers = try await account.savedStickerIDs() }
            catch { failed = true }
        }
    }
}

private struct IskraXStickerCell: View {
    let account: IskraXAccountClient
    let id: String
    let onPick: (Data) -> Void
    @State private var preview: Data?

    var body: some View {
        Group {
            if let preview, let image = Image(mediaData: preview) {
                Button { onPick(preview) } label: { image.resizable().scaledToFit() }
                    .buttonStyle(.plain)
                    .accessibilityLabel(Text("iskraX.sticker.title"))
            } else {
                Image(systemName: "photo").foregroundStyle(.secondary)
            }
        }
        .frame(height: Theme.Size.stickerCell)
        .task(id: id) { preview = try? await account.savedSticker(id) }
        .onDisappear { preview = nil }
    }
}
#endif
