import Foundation
import ImageIO
import UniformTypeIdentifiers

enum PhotoMetadata {
    /// Whether every frame of this image carries nothing but what describes the picture itself.
    ///
    /// An allow-list, not a deny-list: the question is not "is the GPS gone" but "is anything left
    /// that we did not decide to keep", and a list of what to forbid is only ever as long as the
    /// list of things its author thought of. What is allowed here is exactly what ImageIO writes on
    /// its own into an image made from pixels alone.
    static func isClean(_ data: Data) -> Bool {
        guard let source = CGImageSourceCreateWithData(data as CFData, nil) else { return false }
        return isClean(source)
    }

    static func cleanEditedExtension(_ data: Data) -> String? {
        guard let source = CGImageSourceCreateWithData(data as CFData, nil),
              CGImageSourceGetCount(source) == 1,
              let identifier = CGImageSourceGetType(source) as String?,
              let type = UTType(identifier), type == .jpeg || type == .png,
              let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
              let width = properties[kCGImagePropertyPixelWidth] as? Int, (1...4096).contains(width),
              let height = properties[kCGImagePropertyPixelHeight] as? Int, (1...4096).contains(height),
              isClean(source) else { return nil }
        return type == .jpeg ? "jpg" : "png"
    }

    private static func isClean(_ source: CGImageSource) -> Bool {
        let count = CGImageSourceGetCount(source)
        guard count > 0 else { return false }

        // A picture inside the picture. An embedded thumbnail is made when the photo is taken and
        // not when it is edited, so it can show exactly what the crop was for. ImageIO does not
        // list it among an image's properties — only in the container's table of contents, which
        // is where it is looked for.
        if hasEmbeddedThumbnail(source) { return false }

        for index in 0..<count {
            guard let properties = CGImageSourceCopyPropertiesAtIndex(source, index, nil) as? [String: Any]
            else { return false }

            // And the images HEIC keeps beside the main one: depth, disparity, the portrait matte,
            // the segmentation masks — a map of the shape of whoever was photographed, with the
            // camera's calibration attached. The HDR gain map stays: it is how bright the picture
            // is, and nothing about the person in it.
            for type in Self.refusedAuxiliary
            where CGImageSourceCopyAuxiliaryDataInfoAtIndex(source, index, type) != nil {
                return false
            }
            for (key, value) in properties where key.hasPrefix("{") {
                guard let allowed = allowedProperties[key] else { return false }
                guard let allowed else { continue }
                guard let dictionary = value as? [String: Any] else { return false }
                if !Set(dictionary.keys).isSubset(of: allowed) { return false }
            }

            // XMP gets its own look, because a packet of it can carry what no property dictionary
            // mentions: ImageIO reports it here, and only here.
            if let metadata = CGImageSourceCopyMetadataAtIndex(source, index, nil),
               let tags = CGImageMetadataCopyTags(metadata) as? [CGImageMetadataTag] {
                for tag in tags {
                    guard let prefix = CGImageMetadataTagCopyPrefix(tag) as String?,
                          let name = CGImageMetadataTagCopyName(tag) as String?,
                          allowedXMP.contains("\(prefix):\(name)") else { return false }
                }
            }
        }
        return true
    }

    /// Per property dictionary, the keys that may stay — `nil` meaning all of them. Anything not
    /// named here at all is not allowed: `{GPS}`, `{IPTC}`, `{ExifAux}`, every `{Maker…}`, and
    /// whatever a later ImageIO learns to read.
    ///
    /// `{JFIF}` is the JPEG's own header — a version and a pixel density, and nothing that is
    /// anybody's. `{Exif}` keeps only the three facts ImageIO writes into every JPEG it makes;
    /// `{TIFF}` keeps the orientation and the tiling HEIC is stored in.
    private static let allowedProperties: [String: Set<String>?] = [
        kCGImagePropertyJFIFDictionary as String: nil,
        kCGImagePropertyExifDictionary as String: [
            kCGImagePropertyExifPixelXDimension, kCGImagePropertyExifPixelYDimension,
            kCGImagePropertyExifColorSpace,
        ].strings,
        kCGImagePropertyTIFFDictionary as String: [
            kCGImagePropertyTIFFOrientation, kCGImagePropertyTIFFTileWidth, kCGImagePropertyTIFFTileLength,
            kCGImagePropertyTIFFXResolution, kCGImagePropertyTIFFYResolution, kCGImagePropertyTIFFResolutionUnit,
        ].strings,
        kCGImagePropertyPNGDictionary as String: [
            kCGImagePropertyPNGInterlaceType, kCGImagePropertyPNGGamma, kCGImagePropertyPNGChromaticities,
            kCGImagePropertyPNGsRGBIntent, kCGImagePropertyPNGXPixelsPerMeter, kCGImagePropertyPNGYPixelsPerMeter,
            kCGImagePropertyAPNGLoopCount, kCGImagePropertyAPNGDelayTime, kCGImagePropertyAPNGUnclampedDelayTime,
            kCGImagePropertyAPNGFrameInfoArray, kCGImagePropertyAPNGCanvasPixelWidth,
            kCGImagePropertyAPNGCanvasPixelHeight,
        ].strings,
        kCGImagePropertyGIFDictionary as String: [
            kCGImagePropertyGIFLoopCount, kCGImagePropertyGIFDelayTime, kCGImagePropertyGIFUnclampedDelayTime,
            kCGImagePropertyGIFHasGlobalColorMap, kCGImagePropertyGIFImageColorMap,
            kCGImagePropertyGIFFrameInfoArray, kCGImagePropertyGIFCanvasPixelWidth,
            kCGImagePropertyGIFCanvasPixelHeight,
        ].strings,
        kCGImagePropertyHEICSDictionary as String: [
            kCGImagePropertyHEICSLoopCount, kCGImagePropertyHEICSDelayTime,
            kCGImagePropertyHEICSUnclampedDelayTime, kCGImagePropertyHEICSFrameInfoArray,
            kCGImagePropertyHEICSCanvasPixelWidth, kCGImagePropertyHEICSCanvasPixelHeight,
        ].strings,
    ]

    /// Whether any image in the file carries a thumbnail of its own — read from `{FileContents}`,
    /// the one place ImageIO reports it.
    private static func hasEmbeddedThumbnail(_ source: CGImageSource) -> Bool {
        guard let container = CGImageSourceCopyProperties(source, nil) as? [String: Any],
              let contents = container[kCGImagePropertyFileContentsDictionary as String] as? [String: Any],
              let images = contents[kCGImagePropertyImages as String] as? [[String: Any]]
        else { return false }
        return images.contains { image in
            !((image[kCGImagePropertyThumbnailImages as String] as? [Any]) ?? []).isEmpty
        }
    }

    /// Auxiliary images a photo is not sent with. See `isClean`.
    private static var refusedAuxiliary: [CFString] {[
        kCGImageAuxiliaryDataTypeDepth,
        kCGImageAuxiliaryDataTypeDisparity,
        kCGImageAuxiliaryDataTypePortraitEffectsMatte,
        kCGImageAuxiliaryDataTypeSemanticSegmentationSkinMatte,
        kCGImageAuxiliaryDataTypeSemanticSegmentationHairMatte,
        kCGImageAuxiliaryDataTypeSemanticSegmentationTeethMatte,
        kCGImageAuxiliaryDataTypeSemanticSegmentationGlassesMatte,
        kCGImageAuxiliaryDataTypeSemanticSegmentationSkyMatte,
    ]}

    /// The same facts, as ImageIO mirrors them into XMP.
    private static let allowedXMP: Set<String> = [
        "tiff:Orientation", "tiff:TileWidth", "tiff:TileLength",
        "tiff:XResolution", "tiff:YResolution", "tiff:ResolutionUnit",
        "exif:PixelXDimension", "exif:PixelYDimension", "exif:ColorSpace",
    ]
}

private extension Array where Element == CFString {
    var strings: Set<String> { Set(map { $0 as String }) }
}
