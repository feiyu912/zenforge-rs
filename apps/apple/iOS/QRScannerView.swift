import AVFoundation
import SwiftUI
import UIKit

/// Full-screen camera QR scanner backed by `AVCaptureSession` +
/// `AVCaptureMetadataOutput` (`.qr`). Calls `onScan` once with the decoded
/// string; the caller is responsible for dismissing the sheet.
struct QRScannerView: UIViewControllerRepresentable {
    let onScan: (String) -> Void
    var onCancel: (() -> Void)?

    func makeUIViewController(context: Context) -> ScannerViewController {
        let controller = ScannerViewController()
        controller.onScan = onScan
        controller.onCancel = onCancel
        return controller
    }

    func updateUIViewController(_ uiViewController: ScannerViewController, context: Context) {}
}

/// Wraps `AVCaptureSession` so it can be handed to the session queue and the
/// delegate callbacks despite `AVCaptureSession` not being `Sendable`. All
/// configuration happens on the main actor; only the blocking
/// `startRunning()`/`stopRunning()` calls run off-main.
private final class CaptureSessionBox: @unchecked Sendable {
    let session = AVCaptureSession()
}

@MainActor
final class ScannerViewController: UIViewController {
    var onScan: ((String) -> Void)?
    var onCancel: (() -> Void)?

    private let sessionBox = CaptureSessionBox()
    private let sessionQueue = DispatchQueue(label: "com.zenforge.qrscanner.session")
    private var previewLayer: AVCaptureVideoPreviewLayer?
    private var hasDelivered = false
    private var isConfigured = false

    private let hintLabel = UILabel()
    private let closeButton = UIButton(type: .system)
    private let scrimView = UIView()

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black
        configureOverlay()
        requestCameraAndConfigure()
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        previewLayer?.frame = view.bounds
    }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        guard isConfigured else { return }
        startSession()
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        stopSession()
    }

    // MARK: - UI

    private func configureOverlay() {
        scrimView.translatesAutoresizingMaskIntoConstraints = false
        scrimView.backgroundColor = .clear
        view.addSubview(scrimView)

        hintLabel.translatesAutoresizingMaskIntoConstraints = false
        hintLabel.text = "Point your camera at the pairing QR code on your Mac."
        hintLabel.textColor = .white
        hintLabel.font = .preferredFont(forTextStyle: .footnote)
        hintLabel.textAlignment = .center
        hintLabel.numberOfLines = 0
        hintLabel.layer.cornerRadius = 10
        hintLabel.layer.masksToBounds = true
        view.addSubview(hintLabel)

        closeButton.translatesAutoresizingMaskIntoConstraints = false
        closeButton.setTitle("Cancel", for: .normal)
        closeButton.addTarget(self, action: #selector(cancelTapped), for: .touchUpInside)
        view.addSubview(closeButton)

        NSLayoutConstraint.activate([
            scrimView.topAnchor.constraint(equalTo: view.topAnchor),
            scrimView.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            scrimView.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            scrimView.bottomAnchor.constraint(equalTo: view.bottomAnchor),

            hintLabel.leadingAnchor.constraint(equalTo: view.leadingAnchor, constant: 24),
            hintLabel.trailingAnchor.constraint(equalTo: view.trailingAnchor, constant: -24),
            hintLabel.bottomAnchor.constraint(equalTo: view.safeAreaLayoutGuide.bottomAnchor, constant: -72),

            closeButton.centerXAnchor.constraint(equalTo: view.centerXAnchor),
            closeButton.bottomAnchor.constraint(equalTo: view.safeAreaLayoutGuide.bottomAnchor, constant: -20),
        ])
    }

    @objc private func cancelTapped() {
        onCancel?()
    }

    // MARK: - Session

    private func requestCameraAndConfigure() {
        #if targetEnvironment(simulator)
        showUnavailable("The camera is not available on the iOS Simulator. Enter the server URL and 6-digit code below instead.")
        #else
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .authorized:
            configureSessionIfNeeded()
        case .notDetermined:
            AVCaptureDevice.requestAccess(for: .video) { [weak self] granted in
                Task { @MainActor in
                    if granted {
                        self?.configureSessionIfNeeded()
                    } else {
                        self?.showUnavailable("Camera access is required to scan the pairing QR code. Enable it in Settings, or enter the code manually.")
                    }
                }
            }
        case .denied, .restricted:
            showUnavailable("Camera access is denied. Enable it in Settings, or enter the code manually.")
        @unknown default:
            showUnavailable("Camera is unavailable. Enter the code manually.")
        }
        #endif
    }

    private func configureSessionIfNeeded() {
        guard !isConfigured else { return }
        guard let device = AVCaptureDevice.default(.builtInWideAngleCamera, for: .video, position: .back) else {
            showUnavailable("No back camera is available on this device. Enter the code manually.")
            return
        }

        let session = sessionBox.session
        do {
            let input = try AVCaptureDeviceInput(device: device)
            let output = AVCaptureMetadataOutput()

            session.beginConfiguration()
            if session.canAddInput(input) { session.addInput(input) }
            if session.canAddOutput(output) { session.addOutput(output) }
            output.setMetadataObjectsDelegate(self, queue: .main)
            if output.availableMetadataObjectTypes.contains(.qr) {
                output.metadataObjectTypes = [.qr]
            }
            session.commitConfiguration()

            let preview = AVCaptureVideoPreviewLayer(session: session)
            preview.videoGravity = .resizeAspectFill
            preview.frame = view.bounds
            view.layer.insertSublayer(preview, at: 0)
            previewLayer = preview

            isConfigured = true
            startSession()
        } catch {
            showUnavailable("Could not start the camera: \(error.localizedDescription)")
        }
    }

    private func startSession() {
        let box = sessionBox
        sessionQueue.async {
            guard !box.session.isRunning else { return }
            box.session.startRunning()
        }
    }

    private func stopSession() {
        let box = sessionBox
        sessionQueue.async {
            guard box.session.isRunning else { return }
            box.session.stopRunning()
        }
    }

    private func showUnavailable(_ message: String) {
        hintLabel.text = message
        hintLabel.backgroundColor = UIColor.black.withAlphaComponent(0.7)
    }

    fileprivate func handleScannedCode(_ value: String) {
        guard !hasDelivered else { return }
        hasDelivered = true
        stopSession()
        onScan?(value)
    }
}

// MARK: - AVCaptureMetadataOutputObjectsDelegate

extension ScannerViewController: AVCaptureMetadataOutputObjectsDelegate {
    nonisolated func metadataOutput(
        _ output: AVCaptureMetadataOutput,
        didOutput metadataObjects: [AVMetadataObject],
        from connection: AVCaptureConnection
    ) {
        guard let object = metadataObjects.first as? AVMetadataMachineReadableCodeObject,
              object.type == .qr,
              let value = object.stringValue,
              !value.isEmpty else { return }
        Task { @MainActor [weak self] in
            self?.handleScannedCode(value)
        }
    }
}
