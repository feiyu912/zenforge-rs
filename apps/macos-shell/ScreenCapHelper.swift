import Foundation
import ScreenCaptureKit
import CoreMedia
import CoreImage
import CoreGraphics
import CoreVideo

/// Standalone in-memory ScreenCaptureKit helper for ZenForge.
///
/// Keeps one persistent SCStream on the main display (excluding the ZenForge
/// Control Bar app so it never occludes the terminal), encodes frames to JPEG
/// via a reused CIContext, and serves the latest frame over a tiny binary
/// stdin/stdout protocol:
///   stdin  "F\n"  -> request the latest JPEG frame
///   stdin  "Q\n"  -> quit (also exits on EOF)
///   stdout        -> 4-byte big-endian UInt32 length + raw JPEG bytes
final class ScreenCapHelper: NSObject, SCStreamOutput, SCStreamDelegate {
    private let appBundleID = "com.zenforge.app"

    private let stateLock = NSLock()
    private var latestJpeg: Data?
    private let firstFrameSignal = DispatchSemaphore(value: 0)
    private var signaledFirstFrame = false

    private let ciContext = CIContext(options: [.cacheIntermediates: false])
    private let jpegQueue = DispatchQueue(label: "com.zenforge.screencap.jpeg", qos: .userInitiated)

    private var stream: SCStream?
    private var configured = false
    private var stopping = false

    // MARK: Startup

    func start() {
        // ScreenCaptureKit requires a running pump for the first content query.
        let ready = DispatchSemaphore(value: 0)
        Task {
            do {
                let content = try await SCShareableContent.excludingDesktopWindows(
                    false,
                    onScreenWindowsOnly: true
                )
                guard let display = content.displays.first else {
                    fputs("[zf-screencap] no display available\n", stderr)
                    exit(2)
                }
                let excluded = content.applications.filter {
                    $0.bundleIdentifier == self.appBundleID
                }
                let filter = SCContentFilter(display: display, excludingApplications: excluded, exceptingWindows: [])
                let config = self.makeConfiguration(for: filter)
                let stream = SCStream(filter: filter, configuration: config, delegate: self)
                try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: self.jpegQueue)
                try await stream.startCapture()
                self.stream = stream
                self.configured = true
                ready.signal()
            } catch {
                fputs("[zf-screencap] startup failed: \(error)\n", stderr)
                ready.signal()
                exit(1)
            }
        }
        ready.wait()
    }

    private func makeConfiguration(for filter: SCContentFilter) -> SCStreamConfiguration {
        let sourceSize = filter.contentRect.size
        let maxEdge: CGFloat = 1280
        let scale = min(1, maxEdge / max(sourceSize.width, sourceSize.height, 1))
        let width = max(2, Int((sourceSize.width * scale).rounded(.down)))
        let height = max(2, Int((sourceSize.height * scale).rounded(.down)))

        let config = SCStreamConfiguration()
        config.width = width
        config.height = height
        config.minimumFrameInterval = CMTime(value: 1, timescale: 20)
        config.showsCursor = true
        config.queueDepth = 3
        config.pixelFormat = kCVPixelFormatType_32BGRA
        return config
    }

    // MARK: SCStreamOutput / SCStreamDelegate

    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen, CMSampleBufferIsValid(sampleBuffer),
              let imageBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }

        let ciImage = CIImage(cvImageBuffer: imageBuffer)
        let colorSpace = CGColorSpaceCreateDeviceRGB()
        let options: [CIImageRepresentationOption: Any] = [
            kCGImageDestinationLossyCompressionQuality as CIImageRepresentationOption: 0.72
        ]
        guard let jpeg = ciContext.jpegRepresentation(of: ciImage, colorSpace: colorSpace, options: options) else {
            return
        }

        stateLock.lock()
        latestJpeg = jpeg
        let shouldSignal = !signaledFirstFrame
        if shouldSignal { signaledFirstFrame = true }
        stateLock.unlock()

        if shouldSignal {
            firstFrameSignal.signal()
        }
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        fputs("[zf-screencap] stream stopped: \(error)\n", stderr)
        exit(1)
    }

    // MARK: stdin/stdout protocol

    func serve() {
        let input = FileHandle.standardInput
        let output = FileHandle.standardOutput
        var pending = Data()

        while true {
            let chunk = input.availableData
            if chunk.isEmpty { break } // EOF
            pending.append(chunk)

            while let newline = pending.firstIndex(of: 0x0A) {
                let lineData = pending.subdata(in: pending.startIndex..<newline)
                pending.removeSubrange(pending.startIndex...newline)
                let line = String(decoding: lineData, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
                switch line {
                case "F":
                    sendFrame(to: output)
                case "Q":
                    shutdown()
                    return
                default:
                    continue
                }
            }
        }
        shutdown()
    }

    private func sendFrame(to output: FileHandle) {
        var jpeg: Data? = nil
        stateLock.lock()
        jpeg = latestJpeg
        stateLock.unlock()

        if jpeg == nil {
            // Wait up to 800ms for the first frame.
            let result = firstFrameSignal.wait(timeout: .now() + 0.8)
            if result == .success {
                stateLock.lock()
                signaledFirstFrame = true
                stateLock.unlock()
            }
            stateLock.lock()
            jpeg = latestJpeg
            stateLock.unlock()
        }

        let payload = jpeg ?? Data()
        var length = UInt32(payload.count).bigEndian
        let lengthData = Data(bytes: &length, count: 4)
        output.write(lengthData)
        if !payload.isEmpty {
            output.write(payload)
        }
    }

    private func shutdown() {
        guard !stopping else { return }
        stopping = true
        let sem = DispatchSemaphore(value: 0)
        Task {
            if let stream = self.stream {
                try? await stream.stopCapture()
            }
            sem.signal()
        }
        _ = sem.wait(timeout: .now() + 2.0)
        exit(0)
    }
}

let helper = ScreenCapHelper()
helper.start()
helper.serve()
