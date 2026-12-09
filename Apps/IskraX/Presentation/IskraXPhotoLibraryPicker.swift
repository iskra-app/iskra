#if ISKRA_X_STANDALONE
import Foundation
import PhotosUI
import SwiftUI
import UniformTypeIdentifiers

#if os(macOS)
private typealias PhotoLibraryRepresentable = NSViewControllerRepresentable
#else
private typealias PhotoLibraryRepresentable = UIViewControllerRepresentable
#endif

struct IskraXPhotoLibraryPicker: PhotoLibraryRepresentable {
    let didPick: @MainActor (NSItemProvider?) -> Void

    func makeCoordinator() -> Coordinator { Coordinator(didPick: didPick) }

    #if os(macOS)
    func makeNSViewController(context: Context) -> PHPickerViewController { makePicker(context.coordinator) }
    func updateNSViewController(_ controller: PHPickerViewController, context: Context) {}
    #else
    func makeUIViewController(context: Context) -> PHPickerViewController { makePicker(context.coordinator) }
    func updateUIViewController(_ controller: PHPickerViewController, context: Context) {}
    #endif

    private func makePicker(_ delegate: Coordinator) -> PHPickerViewController {
        var configuration = PHPickerConfiguration()
        configuration.filter = .all(of: [.images, .not(.livePhotos)])
        configuration.selectionLimit = 1
        configuration.preferredAssetRepresentationMode = .current
        let picker = PHPickerViewController(configuration: configuration)
        picker.delegate = delegate
        return picker
    }

    final class Coordinator: NSObject, PHPickerViewControllerDelegate {
        private let didPick: @MainActor (NSItemProvider?) -> Void

        init(didPick: @escaping @MainActor (NSItemProvider?) -> Void) {
            self.didPick = didPick
        }

        func picker(_ picker: PHPickerViewController, didFinishPicking results: [PHPickerResult]) {
            didPick(results.first?.itemProvider)
        }
    }

    static func copySelection(
        _ provider: NSItemProvider, into handoff: IskraXPhotoImport,
        completion: @escaping @MainActor (Result<URL, any Error>) -> Void
    ) -> Progress? {
        let supported: [UTType] = [.jpeg, .png, .heic, .heif]
        let preferred = provider.registeredTypeIdentifiers.first { identifier in
            guard let type = UTType(identifier) else { return false }
            return supported.contains(type)
        }
        guard let identifier = preferred ?? (provider.hasItemConformingToTypeIdentifier(UTType.image.identifier)
                                             ? UTType.image.identifier : nil) else { return nil }
        return provider.loadFileRepresentation(forTypeIdentifier: identifier) { file, error in
            let result = Result {
                if let error { throw error }
                guard let file else { throw IskraXFixtureClient.Failure.invalidResponse }
                return try handoff.copyStillPhoto(from: file)
            }
            Task { @MainActor in completion(result) }
        }
    }
}
#endif
