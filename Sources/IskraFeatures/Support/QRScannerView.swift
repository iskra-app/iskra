#if os(iOS)
import AVFoundation
import PhotosUI
import SwiftUI
import IskraCore
import IskraDesign

/// Reading somebody's QR code: the camera, or a picture of the code from the library.
///
/// Only Matrix links are taken — a person or a room, in any of the spellings `MatrixLink` reads.
/// Anything else the camera sees (a menu, a Wi-Fi password) is said to be not one, and the camera
/// keeps looking: pointing a phone at the wrong code is not a mistake worth a dialog.
///
/// iPhone and iPad only — the Mac has no scanner at all (see `NewChatView`).
struct QRScannerView: View {
    var onFound: (MatrixLink) -> Void

    @State private var note: LocalizedStringResource?
    @State private var noteClear: Task<Void, Never>?
    @State private var cameraAllowed: Bool?
    @State private var picked: PhotosPickerItem?

    var body: some View {
        VStack(spacing: Theme.Spacing.roomy) {
            camera

            Text(note ?? Strings.QR.scanHint)
                .font(.callout)
                .foregroundStyle(note == nil ? .secondary : .primary)
                .multilineTextAlignment(.center)
                .padding(.horizontal, Theme.Spacing.generous)
                .animation(.smooth(duration: Theme.Timing.chrome), value: note == nil)

            choosePicture
                .padding(.bottom, Theme.Spacing.generous)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .navigationTitle(Text(Strings.QR.scan))
        .toolbarTitleDisplayMode(.inline)
    }

    // MARK: - The camera

    @ViewBuilder
    private var camera: some View {
        Group {
            switch cameraAllowed {
            case .some(true):
                CameraScanner { read([$0]) }
            case .some(false):
                Text(Strings.QR.noCamera)
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .padding(Theme.Spacing.generous)
            case nil:
                ProgressView()
            }
        }
        .frame(maxWidth: .infinity)
        .aspectRatio(1, contentMode: .fit)
        .background(.black)
        .clipShape(RoundedRectangle(cornerRadius: Theme.Radius.card, style: .continuous))
        .padding(.horizontal, Theme.Spacing.roomy)
        .padding(.top, Theme.Spacing.roomy)
        .task {
            switch AVCaptureDevice.authorizationStatus(for: .video) {
            case .authorized: cameraAllowed = true
            case .notDetermined: cameraAllowed = await AVCaptureDevice.requestAccess(for: .video)
            default: cameraAllowed = false
            }
        }
    }

    // MARK: - A picture of the code

    @ViewBuilder
    private var choosePicture: some View {
        // The system's picker runs outside the app and hands back only what was chosen, so it needs
        // no access to the library — the same reason the composer uses it.
        PhotosPicker(selection: $picked, matching: .images) {
            Label(String(app: Strings.QR.choosePicture), systemImage: "photo")
        }
        .onChange(of: picked) { _, item in
            guard let item else { return }
            picked = nil
            Task {
                guard let data = try? await item.loadTransferable(type: Data.self) else { return }
                readPicture(data)
            }
        }
    }

    // MARK: - What was read

    private func readPicture(_ data: Data) {
        let codes = QRCode.read(imageData: data)
        guard !codes.isEmpty else {
            say(Strings.QR.nothingFound)
            return
        }
        read(codes)
    }

    private func read(_ codes: [String]) {
        if let link = codes.lazy.compactMap(MatrixLink.init(parsing:)).first {
            onFound(link)
        } else {
            say(Strings.QR.notMatrix)
        }
    }

    /// A sentence in place of the hint, for a few seconds — and then the hint again, because the
    /// camera is still looking.
    private func say(_ words: LocalizedStringResource) {
        note = words
        noteClear?.cancel()
        noteClear = Task {
            try? await Task.sleep(for: .seconds(3))
            guard !Task.isCancelled else { return }
            note = nil
        }
    }
}
#endif
