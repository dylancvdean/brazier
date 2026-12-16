import AVFoundation
import SwiftUI
import Vision

/// Frames stay on this Mac. Only the decoded invitation leaves the scanner.
struct PairingScanner: View {
    var onCancel: (() -> Void)? = nil
    let onCode: (String) -> Void
    @Environment(\.dismiss) private var dismiss
    @StateObject private var camera = PairingCamera()

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Scan Pairing QR Code").font(.title2.bold())
            Text("Point your webcam at the QR code on the host. You’ll review the invitation before pairing.")
            if let issue = camera.issue {
                Label(issue, systemImage: "camera.fill").foregroundStyle(.orange)
                Text("You can also cancel and paste the invitation.").foregroundStyle(.secondary)
            } else {
                CameraPreview(session: camera.capture.session)
                    .frame(height: 300).clipShape(RoundedRectangle(cornerRadius: 10))
                    .accessibilityLabel("Webcam preview for pairing QR code")
            }
            HStack {
                Spacer()
                Button("Cancel Scan") {
                    if let onCancel { onCancel() } else { dismiss() }
                }.keyboardShortcut(.cancelAction)
            }
        }
        .padding(20).frame(width: 520)
        .task { await camera.start(onCode: onCode) }
        .onDisappear { camera.stop() }
    }
}

@MainActor
private final class PairingCamera: ObservableObject {
    @Published var issue: String?
    let capture = QRCodeCapture()
    private var active = false

    func start(onCode: @escaping (String) -> Void) async {
        active = true
        let allowed: Bool
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .authorized: allowed = true
        case .notDetermined: allowed = await AVCaptureDevice.requestAccess(for: .video)
        default: allowed = false
        }
        guard active, !Task.isCancelled else { return }
        guard allowed else {
            issue = "Camera access is off. Enable Brazier in System Settings → Privacy & Security → Camera."
            return
        }
        capture.start { [weak self] result in
            Task { @MainActor in
                guard let self, self.active else { return }
                switch result {
                case .success(let code): self.stop(); onCode(code)
                case .failure(let error): self.issue = error.localizedDescription
                }
            }
        }
    }

    func stop() { active = false; capture.stop() }
}

/// Session configuration and QR decoding share one serial queue.
final class QRCodeCapture: NSObject, AVCaptureVideoDataOutputSampleBufferDelegate, @unchecked Sendable {
    let session = AVCaptureSession()
    private let queue = DispatchQueue(label: "brazier.pairing-camera")
    private var receive: ((Result<String, Error>) -> Void)?
    private var lastFrame = 0.0

    func start(receive: @escaping (Result<String, Error>) -> Void) {
        queue.async { [self] in
            self.receive = receive
            guard let device = AVCaptureDevice.default(for: .video) else {
                fail("No webcam was found. Connect a camera and try again.")
                return
            }
            do {
                let input = try AVCaptureDeviceInput(device: device)
                let output = AVCaptureVideoDataOutput()
                output.alwaysDiscardsLateVideoFrames = true
                output.setSampleBufferDelegate(self, queue: queue)
                session.beginConfiguration()
                session.sessionPreset = .medium
                guard session.canAddInput(input), session.canAddOutput(output) else {
                    session.commitConfiguration()
                    fail("This webcam could not be opened. Close other apps using it and try again.")
                    return
                }
                session.addInput(input)
                session.addOutput(output)
                session.commitConfiguration()
                session.startRunning()
            } catch { fail(error.localizedDescription) }
        }
    }

    func stop() {
        queue.async { [self] in
            receive = nil
            session.stopRunning()
            session.beginConfiguration()
            for input in session.inputs { session.removeInput(input) }
            for output in session.outputs { session.removeOutput(output) }
            session.commitConfiguration()
        }
    }

    func captureOutput(_ output: AVCaptureOutput, didOutput sampleBuffer: CMSampleBuffer,
                       from connection: AVCaptureConnection) {
        guard receive != nil, let frame = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
        let now = ProcessInfo.processInfo.systemUptime
        guard now - lastFrame >= 0.2 else { return }
        lastFrame = now
        do {
            guard let code = try Self.readQRCode(from: VNImageRequestHandler(cvPixelBuffer: frame)) else { return }
            let callback = receive
            receive = nil
            // Stop after this output callback returns; stopping synchronously
            // from a capture callback can wait on that same callback.
            queue.async { [self] in session.stopRunning() }
            callback?(.success(code))
        } catch { fail("Could not read the camera image: \(error.localizedDescription)") }
    }

    static func readQRCode(from image: VNImageRequestHandler) throws -> String? {
        let request = VNDetectBarcodesRequest()
        request.symbologies = [.qr]
        try image.perform([request])
        return request.results?.compactMap(\.payloadStringValue).first
    }

    private func fail(_ message: String) {
        let callback = receive
        receive = nil
        queue.async { [self] in session.stopRunning() }
        callback?(.failure(NSError(domain: "BrazierPairingCamera", code: 1,
                                  userInfo: [NSLocalizedDescriptionKey: message])))
    }
}

private struct CameraPreview: NSViewRepresentable {
    let session: AVCaptureSession
    func makeNSView(context: Context) -> PreviewView { PreviewView(session: session) }
    func updateNSView(_ view: PreviewView, context: Context) {}

    final class PreviewView: NSView {
        private let preview: AVCaptureVideoPreviewLayer
        init(session: AVCaptureSession) {
            preview = AVCaptureVideoPreviewLayer(session: session)
            super.init(frame: .zero)
            wantsLayer = true
            preview.videoGravity = .resizeAspectFill
            layer?.addSublayer(preview)
        }
        required init?(coder: NSCoder) { return nil }
        override func layout() { super.layout(); preview.frame = bounds }
    }
}
