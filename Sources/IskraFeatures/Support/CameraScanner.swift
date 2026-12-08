#if os(iOS)
import AVFoundation
import SwiftUI
import UIKit

/// The camera, reading QR codes as it goes. `AVCaptureMetadataOutput` does the reading on the
/// device's own hardware, which is why there is no Vision in it and no frame ever reaches us.
struct CameraScanner: UIViewRepresentable {
    var onCode: (String) -> Void

    func makeUIView(context: Context) -> PreviewView {
        let view = PreviewView()
        view.previewLayer.session = context.coordinator.session
        view.previewLayer.videoGravity = .resizeAspectFill
        context.coordinator.start()
        return view
    }

    func updateUIView(_ uiView: PreviewView, context: Context) {
        context.coordinator.onCode = onCode
    }

    static func dismantleUIView(_ uiView: PreviewView, coordinator: Coordinator) {
        coordinator.stop()
    }

    func makeCoordinator() -> Coordinator { Coordinator(onCode: onCode) }

    final class PreviewView: UIView {
        override class var layerClass: AnyClass { AVCaptureVideoPreviewLayer.self }
        var previewLayer: AVCaptureVideoPreviewLayer {
            // `layerClass` above is what makes this cast true.
            layer as! AVCaptureVideoPreviewLayer
        }
    }

    /// Owns the session. `@unchecked Sendable` because the session is configured once, here, and
    /// then only started and stopped — on its own queue, which is what AVFoundation asks for:
    /// `startRunning` blocks, and on the main thread it holds the screen still while the camera
    /// warms up.
    final class Coordinator: NSObject, AVCaptureMetadataOutputObjectsDelegate, @unchecked Sendable {
        let session = AVCaptureSession()
        var onCode: (String) -> Void
        private let queue = DispatchQueue(label: "wtf.iskra.qr-camera")
        /// The last code reported, so a code held in front of the camera is reported once and not
        /// thirty times a second.
        private var lastCode: String?

        init(onCode: @escaping (String) -> Void) {
            self.onCode = onCode
            super.init()

            guard let device = AVCaptureDevice.default(for: .video),
                  let input = try? AVCaptureDeviceInput(device: device),
                  session.canAddInput(input) else { return }
            session.addInput(input)

            let output = AVCaptureMetadataOutput()
            guard session.canAddOutput(output) else { return }
            session.addOutput(output)
            output.setMetadataObjectsDelegate(self, queue: .main)
            output.metadataObjectTypes = [.qr]
        }

        func start() {
            let session = self.session
            queue.async { session.startRunning() }
        }

        func stop() {
            let session = self.session
            queue.async { session.stopRunning() }
        }

        func metadataOutput(_ output: AVCaptureMetadataOutput,
                            didOutput metadataObjects: [AVMetadataObject],
                            from connection: AVCaptureConnection) {
            guard let code = metadataObjects.lazy
                .compactMap({ ($0 as? AVMetadataMachineReadableCodeObject)?.stringValue })
                .first,
                  code != lastCode else { return }
            lastCode = code
            MainActor.assumeIsolated { onCode(code) }
        }
    }
}
#endif
