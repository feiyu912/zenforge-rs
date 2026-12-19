import Cocoa
import WebKit
import AVFoundation
import Speech

// MARK: - Native on-device voice input

final class NativeVoiceController: NSObject, SFSpeechRecognizerDelegate, WKScriptMessageHandler {
    private weak var webView: WKWebView?

    private let audioEngine = AVAudioEngine()
    private var recognitionRequest: SFSpeechAudioBufferRecognitionRequest?
    private var recognitionTask: SFSpeechRecognitionTask?
    private var recognizer: SFSpeechRecognizer?

    private var taskGeneration = 0
    private var isListening = false
    private var lastLevelEmit = Date.distantPast
    private var lastPartial: String = ""

    private let localeLock = NSLock()
    private var pendingLocale = "zh-CN"

    init(webView: WKWebView) {
        self.webView = webView
        super.init()
    }

    // MARK: Messaging to WebView

    private func emit(_ payload: [String: Any]) {
        guard JSONSerialization.isValidJSONObject(payload),
              let data = try? JSONSerialization.data(withJSONObject: payload, options: []),
              let json = String(data: data, encoding: .utf8) else { return }
        let escaped = json
            .replacingOccurrences(of: "\\", with: "\\\\")
            .replacingOccurrences(of: "\u{2028}", with: "\\u2028")
            .replacingOccurrences(of: "\u{2029}", with: "\\u2029")
        let js = "window.__zfVoiceEvent && window.__zfVoiceEvent(\(escaped))"
        DispatchQueue.main.async { [weak self] in
            self?.webView?.evaluateJavaScript(js, completionHandler: nil)
        }
    }

    private func emitStatus(_ state: String) {
        emit(["type": "status", "state": state])
    }

    private func emitError(_ message: String) {
        emit(["type": "error", "message": message])
    }

    // MARK: WKScriptMessageHandler ({ action: "start" | "stop", locale?: string })

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        guard let body = message.body as? [String: Any],
              let action = body["action"] as? String else { return }
        switch action {
        case "start":
            let locale = (body["locale"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? "zh-CN"
            start(locale: locale)
        case "stop":
            stop()
        case "hud":
            let visible = (body["visible"] as? Bool) ?? false
            let state = (body["state"] as? String) ?? "idle"
            let text = (body["text"] as? String) ?? ""
            DispatchQueue.main.async {
                FloatingVoiceHUD.shared.update(visible: visible, state: state, text: text)
            }
        default:
            break
        }
    }

    func emitHotkey(_ action: String) {
        emit(["type": "hotkey", "action": action])
    }

    // MARK: Start / stop

    func start(locale: String) {
        DispatchQueue.main.async { [weak self] in
            self?.beginStart(locale: locale)
        }
    }

    private func beginStart(locale: String) {
        if isListening { return }
        localeLock.lock()
        pendingLocale = locale
        localeLock.unlock()

        SFSpeechRecognizer.requestAuthorization { [weak self] auth in
            DispatchQueue.main.async {
                guard let self else { return }
                switch auth {
                case .authorized:
                    self.requestMicrophoneThenStart()
                case .denied, .restricted:
                    self.emitError("Speech recognition permission was denied. Enable it in System Settings > Privacy & Security > Speech Recognition.")
                    self.emitStatus("idle")
                case .notDetermined:
                    self.emitError("Speech recognition permission is not determined yet.")
                    self.emitStatus("idle")
                @unknown default:
                    self.emitError("Speech recognition is unavailable.")
                    self.emitStatus("idle")
                }
            }
        }
    }

    private func requestMicrophoneThenStart() {
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized:
            startRecognition()
        case .notDetermined:
            AVCaptureDevice.requestAccess(for: .audio) { [weak self] granted in
                DispatchQueue.main.async {
                    guard let self else { return }
                    if granted {
                        self.startRecognition()
                    } else {
                        self.emitError("Microphone access was denied. Enable it in System Settings > Privacy & Security > Microphone.")
                        self.emitStatus("idle")
                    }
                }
            }
        case .denied, .restricted:
            emitError("Microphone access was denied. Enable it in System Settings > Privacy & Security > Microphone.")
            emitStatus("idle")
        @unknown default:
            emitError("Microphone is unavailable.")
            emitStatus("idle")
        }
    }

    private func startRecognition() {
        guard !isListening else { return }

        localeLock.lock()
        let locale = pendingLocale
        localeLock.unlock()

        // Tear down any previous session first.
        cleanupAudio()

        let recognizer = SFSpeechRecognizer(locale: Locale(identifier: locale))
        guard let recognizer, recognizer.isAvailable else {
            emitError("Speech recognizer is not available for locale \(locale).")
            emitStatus("idle")
            return
        }
        self.recognizer = recognizer

        let request = SFSpeechAudioBufferRecognitionRequest()
        request.shouldReportPartialResults = true
        // Allow macOS to use on-device recognition automatically when the locale asset
        // is installed, and fall back gracefully to Apple Speech when it is not.
        request.requiresOnDeviceRecognition = false
        self.recognitionRequest = request

        let inputNode = audioEngine.inputNode
        let format = inputNode.inputFormat(forBus: 0)
        guard format.channelCount > 0, format.sampleRate > 0 else {
            emitError("No microphone input device is available.")
            emitStatus("idle")
            return
        }

        let levelThrottle: TimeInterval = 1.0 / 15.0
        inputNode.removeTap(onBus: 0)
        inputNode.installTap(onBus: 0, bufferSize: 1024, format: format) { [weak self] buffer, _ in
            guard let self else { return }
            request.append(buffer)

            guard let channelData = buffer.floatChannelData?[0] else { return }
            let count = Int(buffer.frameLength)
            guard count > 0 else { return }

            var sum: Float = 0
            for i in 0..<count {
                let sample = channelData[i]
                sum += sample * sample
            }
            let rms = sqrt(sum / Float(count))
            // Speech RMS sits around 0.01..0.35; scale up and apply a mild curve for 0..1.
            let scaled = min(1.0, rms * 6.0)
            let curved = pow(Float(scaled), 0.6)

            let now = Date()
            guard now.timeIntervalSince(self.lastLevelEmit) >= levelThrottle else { return }
            self.lastLevelEmit = now
            self.emit(["type": "level", "level": Double(curved)])
        }

        audioEngine.prepare()
        do {
            try audioEngine.start()
        } catch {
            cleanupAudio()
            emitError("Failed to start audio engine: \(error.localizedDescription)")
            emitStatus("idle")
            return
        }

        taskGeneration += 1
        let generation = taskGeneration
        isListening = true
        lastPartial = ""
        emitStatus("listening")

        recognitionTask = recognizer.recognitionTask(with: request) { [weak self] result, error in
            guard let self else { return }
            DispatchQueue.main.async {
                // Ignore callbacks from superseded sessions.
                guard generation == self.taskGeneration, self.isListening else { return }

                if let result {
                    let text = result.bestTranscription.formattedString
                    if result.isFinal {
                        self.emit(["type": "final", "text": text])
                        self.stop()
                    } else if text != self.lastPartial {
                        self.lastPartial = text
                        self.emit(["type": "partial", "text": text])
                    }
                }

                if let error {
                    let ns = error as NSError
                    // Cancellation is an expected outcome of stop(); ignore it.
                    let cancelled = ns.domain == "kAFAssistantErrorDomain" && ns.code == 216
                    if !cancelled {
                        self.emitError("Speech recognition failed: \(error.localizedDescription)")
                    }
                    self.stop()
                }
            }
        }
    }

    func stop() {
        DispatchQueue.main.async { [weak self] in
            self?.stopInternal()
        }
    }

    private func stopInternal() {
        guard isListening || recognitionTask != nil || recognitionRequest != nil else {
            return
        }
        isListening = false
        taskGeneration += 1
        cleanupAudio()
        emitStatus("idle")
    }

    private func cleanupAudio() {
        if audioEngine.isRunning {
            audioEngine.stop()
        }
        audioEngine.inputNode.removeTap(onBus: 0)
        recognitionRequest?.endAudio()
        recognitionRequest = nil
        recognitionTask?.cancel()
        recognitionTask = nil
    }
}

// MARK: - Non-activating floating HUD ("live voice" trades display)

/// Small frosted capsule pinned to the top-center of the active screen. Shown
/// while hands-free voice mode is active so the user knows the mic is live
/// even when another app is frontmost. Never steals focus or mouse events.
final class FloatingVoiceHUD {
    static let shared = FloatingVoiceHUD()

    private let panel: NSPanel
    private let effectView: NSVisualEffectView
    private let dotView: NSView
    private let label: NSTextField
    private var isVisible = false

    private let capsuleHeight: CGFloat = 34
    private let maxWidth: CGFloat = 460

    private init() {
        panel = NSPanel(
            contentRect: NSRect(x: 0, y: 0, width: 200, height: capsuleHeight),
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        panel.level = .floating
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.ignoresMouseEvents = true
        panel.hidesOnDeactivate = false
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary]
        panel.becomesKeyOnlyIfNeeded = true
        panel.isReleasedWhenClosed = false

        effectView = NSVisualEffectView(frame: NSRect(x: 0, y: 0, width: 200, height: capsuleHeight))
        effectView.material = .hudWindow
        effectView.blendingMode = .behindWindow
        effectView.state = .active
        effectView.wantsLayer = true
        effectView.layer?.cornerRadius = 17
        effectView.layer?.masksToBounds = true
        effectView.autoresizingMask = [.width, .height]

        dotView = NSView(frame: NSRect(x: 12, y: 12, width: 10, height: 10))
        dotView.wantsLayer = true
        dotView.layer?.cornerRadius = 5
        dotView.layer?.backgroundColor = NSColor.systemGray.cgColor

        label = NSTextField(labelWithString: "")
        label.font = NSFont.systemFont(ofSize: 12.5, weight: .medium)
        label.textColor = .labelColor
        label.lineBreakMode = .byTruncatingMiddle
        label.maximumNumberOfLines = 1
        label.cell?.truncatesLastVisibleLine = true
        label.isEditable = false
        label.isSelectable = false
        label.drawsBackground = false
        label.isBezeled = false
        label.frame = NSRect(x: 30, y: 8, width: 160, height: 18)

        effectView.addSubview(dotView)
        effectView.addSubview(label)
        panel.contentView = effectView
    }

    func update(visible: Bool, state: String, text: String) {
        guard Thread.isMainThread else {
            DispatchQueue.main.async { [weak self] in
                self?.update(visible: visible, state: state, text: text)
            }
            return
        }

        if !visible {
            hide()
            return
        }

        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        label.stringValue = trimmed
        applyStatusColor(state)

        // Size the capsule to the label content, bounded to maxWidth.
        let measured = (trimmed as NSString).size(withAttributes: [.font: label.font as Any]).width
        let textWidth = min(maxWidth - 30 - 12, max(60, ceil(measured)))
        let width = min(maxWidth, textWidth + 30 + 12)
        let labelHeight = 18.0
        let labelY = (capsuleHeight - CGFloat(labelHeight)) / 2

        let frame = NSRect(x: 0, y: 0, width: width, height: capsuleHeight)
        panel.setFrame(frame, display: true)
        effectView.frame = NSRect(x: 0, y: 0, width: width, height: capsuleHeight)
        dotView.frame = NSRect(x: 12, y: (capsuleHeight - 10) / 2, width: 10, height: 10)
        label.frame = NSRect(x: 30, y: labelY, width: textWidth, height: CGFloat(labelHeight))

        positionAtTopCenter(width: width)

        if !isVisible {
            panel.alphaValue = 0
            panel.orderFrontRegardless()
            isVisible = true
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0.18
                panel.animator().alphaValue = 1
            }
        } else {
            panel.orderFrontRegardless()
        }
    }

    private func applyStatusColor(_ state: String) {
        let color: NSColor
        switch state {
        case "listening":
            color = .systemGreen
        case "working":
            color = .systemOrange
        default:
            color = .systemGray
        }
        dotView.layer?.backgroundColor = color.cgColor
    }

    private func positionAtTopCenter(width: CGFloat) {
        let screen = NSScreen.main ?? NSScreen.screens.first
        guard let visible = screen?.visibleFrame else { return }
        let x = visible.midX - width / 2
        let y = visible.maxY - capsuleHeight - 18
        panel.setFrameOrigin(NSPoint(x: x, y: y))
    }

    private func hide() {
        guard isVisible else { return }
        isVisible = false
        panel.orderOut(nil)
    }
}

// MARK: - Server lifecycle

final class ZfServerProcess {
    private(set) var process: Process?
    private(set) var port: Int = 8787
    private(set) var logURL: URL?

    var baseURL: URL? {
        URL(string: "http://127.0.0.1:\(port)")
    }

    static func logFileURL() -> URL {
        let logs = FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/Logs/ZenForge", isDirectory: true)
        try? FileManager.default.createDirectory(at: logs, withIntermediateDirectories: true)
        return logs.appendingPathComponent("zf-server.log")
    }

    /// Picks the port to bind: prefers `preferred` (8787) when free, otherwise
    /// asks the kernel for an ephemeral loopback port by binding port 65535.
    static func pickPort(preferred: Int = 8787) -> Int {
        func bindLoopback(_ port: Int) -> Int32 {
            let fd = socket(AF_INET, SOCK_STREAM, 0)
            guard fd >= 0 else { return -1 }
            var yes: Int32 = 1
            setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &yes, socklen_t(MemoryLayout<Int32>.size))
            var addr = sockaddr_in()
            addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
            addr.sin_family = sa_family_t(AF_INET)
            addr.sin_addr.s_addr = inet_addr("127.0.0.1")
            addr.sin_port = in_port_t(port).bigEndian
            let rc = withUnsafePointer(to: &addr) { ptr in
                ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                    bind(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
                }
            }
            if rc != 0 {
                close(fd)
                return -1
            }
            return fd
        }

        func holds(fd: Int32) -> Bool {
            var addr = sockaddr_in()
            var len = socklen_t(MemoryLayout<sockaddr_in>.size)
            let rc = withUnsafeMutablePointer(to: &addr) { ptr in
                ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                    getsockname(fd, $0, &len)
                }
            }
            return rc == 0
        }

        // Preferred port: probe with a short-lived listener.
        let probeFD = bindLoopback(preferred)
        if probeFD >= 0 {
            close(probeFD)
            return preferred
        }

        // Otherwise let the kernel choose, then release it.
        let ephemeralFD = bindLoopback(0)
        var chosen = 18787
        if ephemeralFD >= 0 {
            if holds(fd: ephemeralFD) {
                var addr = sockaddr_in()
                var len = socklen_t(MemoryLayout<sockaddr_in>.size)
                let rc = withUnsafeMutablePointer(to: &addr) { ptr in
                    ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                        getsockname(ephemeralFD, $0, &len)
                    }
                }
                if rc == 0 {
                    let port = Int(UInt16(bigEndian: addr.sin_port))
                    if port > 0 { chosen = port }
                }
            }
            close(ephemeralFD)
        }
        return chosen
    }

    func start(resources: URL) {
        let binURL = resources.appendingPathComponent("bin/zf-server")
        let uiURL = resources.appendingPathComponent("ui")
        let fm = FileManager.default

        guard fm.isExecutableFile(atPath: binURL.path) else {
            // Delegate shows the alert on the main thread.
            NotificationCenter.default.post(name: .zfServerFailedToStart, object: "Missing bundled zf-server at \(binURL.path)")
            return
        }

        port = Self.pickPort()
        let logURL = Self.logFileURL()
        self.logURL = logURL
        fm.createFile(atPath: logURL.path, contents: nil)
        let logHandle = try? FileHandle(forWritingTo: logURL)
        logHandle?.seekToEndOfFile()

        let proc = Process()
        proc.executableURL = binURL
        proc.currentDirectoryURL = FileManager.default.homeDirectoryForCurrentUser
        // Bind all interfaces so phones on the same Wi-Fi can reach the LAN
        // pairing/PWA routes; the local Mac app still loads via 127.0.0.1
        // (loopback stays auth-exempt, while non-loopback API calls need a
        // paired device Bearer token).
        proc.arguments = [
            "--addr", "0.0.0.0:\(port)",
            "--ui-dir", uiURL.path,
            "--subagents",
            "--computer-use",
        ]
        var env = ProcessInfo.processInfo.environment
        for key in ["HTTPS_PROXY", "HTTP_PROXY", "http_proxy", "https_proxy", "ALL_PROXY"] {
            env.removeValue(forKey: key)
        }
        env["HOME"] = FileManager.default.homeDirectoryForCurrentUser.path
        proc.environment = env
        if let logHandle {
            proc.standardOutput = logHandle
            proc.standardError = logHandle
        }

        do {
            try proc.run()
        } catch {
            NotificationCenter.default.post(name: .zfServerFailedToStart, object: "Failed to launch zf-server: \(error.localizedDescription)")
            return
        }
        self.process = proc
    }

    /// Polls `GET /health` with a proxy-bypassing socket probe until healthy or timeout.
    func waitUntilHealthy(timeout: TimeInterval = 6.1, completion: @escaping (Bool) -> Void) {
        let deadline = Date().addingTimeInterval(timeout)
        let port = self.port
        DispatchQueue.global(qos: .userInitiated).async {
            while Date() < deadline {
                if Self.probeHealth(port: port) {
                    DispatchQueue.main.async { completion(true) }
                    return
                }
                usleep(50_000)
            }
            DispatchQueue.main.async { completion(false) }
        }
    }

    /// Raw-socket HTTP GET on loopback — no Foundation proxy resolution involved.
    private static func probeHealth(port: Int) -> Bool {
        let fd = socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { return false }
        defer { close(fd) }
        var tv = timeval(tv_sec: 0, tv_usec: 400_000)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))

        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_addr.s_addr = inet_addr("127.0.0.1")
        addr.sin_port = in_port_t(port).bigEndian

        let connectRC = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                connect(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        guard connectRC == 0 else { return false }

        let request = "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
        let bytes = Array(request.utf8)
        let sent = bytes.withUnsafeBytes { raw in
            send(fd, raw.baseAddress, bytes.count, 0)
        }
        guard sent > 0 else { return false }

        var buffer = [UInt8](repeating: 0, count: 512)
        let n = recv(fd, &buffer, buffer.count, 0)
        guard n > 0 else { return false }
        let response = String(decoding: buffer[0..<n], as: UTF8.self)
        return response.hasPrefix("HTTP/1.1 200") || response.hasPrefix("HTTP/1.0 200")
    }

    /// Raw-socket HTTP POST on loopback — used by the double-Esc kill switch
    /// so the emergency stop never depends on proxy settings or Foundation.
    static func postRaw(port: Int, path: String) {
        let fd = socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { return }
        defer { close(fd) }
        var tv = timeval(tv_sec: 1, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))

        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_addr.s_addr = inet_addr("127.0.0.1")
        addr.sin_port = in_port_t(port).bigEndian

        let connectRC = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                connect(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        guard connectRC == 0 else { return }

        let body = "{}"
        let request = "POST \(path) HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: \(body.utf8.count)\r\nConnection: close\r\n\r\n\(body)"
        let bytes = Array(request.utf8)
        _ = bytes.withUnsafeBytes { raw in
            send(fd, raw.baseAddress, bytes.count, 0)
        }
        var buffer = [UInt8](repeating: 0, count: 256)
        _ = recv(fd, &buffer, buffer.count, 0)
    }

    /// Engages the kill switch through `POST /computer/kill` on the bound port.
    static func engageKillSwitch(port: Int) {
        DispatchQueue.global(qos: .userInitiated).async {
            postRaw(port: port, path: "/computer/kill")
        }
    }

    func stop() {
        guard let process else { return }
        self.process = nil
        if process.isRunning {
            let pid = process.processIdentifier
            process.terminate()
            let deadline = Date().addingTimeInterval(1.5)
            while process.isRunning && Date() < deadline {
                usleep(20_000)
            }
            if process.isRunning {
                kill(pid, SIGKILL)
            }
            process.waitUntilExit()
        }
    }
}

extension Notification.Name {
    static let zfServerFailedToStart = Notification.Name("zfServerFailedToStart")
}

// MARK: - Application delegate

final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate, WKNavigationDelegate, WKUIDelegate {
    private var window: NSWindow!
    private var webView: WKWebView!
    private var server = ZfServerProcess()
    private var booted = false
    private var voice: NativeVoiceController?

    // MARK: Double-Esc global kill switch

    private var globalKeyMonitor: Any?
    private var localKeyMonitor: Any?
    private var lastEscAt: Date?
    private var lastHotkeyAt: Date?
    private var lastHotkeyToggleAt: Date?
    private let doubleEscWindow: TimeInterval = 0.45
    private let hotkeyDebounce: TimeInterval = 0.25

    private func installDoubleEscMonitor() {
        globalKeyMonitor = NSEvent.addGlobalMonitorForEvents(matching: .keyDown) { [weak self] event in
            self?.handleKeyDown(event)
        }
        localKeyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            self?.handleKeyDown(event)
            return event
        }
    }

    private func handleKeyDown(_ event: NSEvent) {
        // Option + Space (virtual key code 49) toggles hands-free voice mode
        // from any app. Debounced so a held key never flickers the mode.
        if event.keyCode == 49, event.modifierFlags.intersection(.deviceIndependentFlagsMask) == .option {
            let now = Date()
            if let last = lastHotkeyAt, now.timeIntervalSince(last) < hotkeyDebounce { return }
            lastHotkeyAt = now
            if let lastToggle = lastHotkeyToggleAt, now.timeIntervalSince(lastToggle) < hotkeyDebounce { return }
            lastHotkeyToggleAt = now
            voice?.emitHotkey("toggle_handsfree")
            return
        }

        // Virtual key code 53 is Escape on every macOS keyboard layout.
        guard event.keyCode == 53 else { return }
        let now = Date()
        if let last = lastEscAt, now.timeIntervalSince(last) <= doubleEscWindow {
            lastEscAt = nil
            ZfServerProcess.engageKillSwitch(port: server.port)
        } else {
            lastEscAt = now
        }
    }

    private func removeDoubleEscMonitor() {
        if let monitor = globalKeyMonitor {
            NSEvent.removeMonitor(monitor)
            globalKeyMonitor = nil
        }
        if let monitor = localKeyMonitor {
            NSEvent.removeMonitor(monitor)
            localKeyMonitor = nil
        }
    }

    // MARK: Lifecycle

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.regular)
        buildMenu()
        buildWindow()

        NotificationCenter.default.addObserver(
            self,
            selector: #selector(onServerFailed(_:)),
            name: .zfServerFailedToStart,
            object: nil
        )

        NSApp.activate(ignoringOtherApps: true)
        window.makeKeyAndOrderFront(nil)
        installDoubleEscMonitor()

        guard let resources = Bundle.main.resourceURL else {
            showStartupFailure("Bundle resources directory is missing.")
            return
        }
        server.start(resources: resources)
        guard server.process != nil else { return }
        server.waitUntilHealthy { [weak self] healthy in
            guard let self else { return }
            if healthy, let base = self.server.baseURL {
                self.booted = true
                var request = URLRequest(url: base)
                request.cachePolicy = .reloadIgnoringLocalCacheData
                self.webView.load(request)
            } else {
                self.showStartupFailure(
                    "zf-server did not become healthy within 6 seconds.\nLog: \(self.server.logURL?.path ?? "unavailable")"
                )
            }
        }
    }

    @objc private func onServerFailed(_ note: Notification) {
        let message = (note.object as? String) ?? "zf-server could not be started."
        showStartupFailure(message)
    }

    func applicationWillTerminate(_ notification: Notification) {
        removeDoubleEscMonitor()
        FloatingVoiceHUD.shared.update(visible: false, state: "idle", text: "")
        voice?.stop()
        server.stop()
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        true
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if !flag {
            window.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
        }
        return true
    }

    // MARK: Window + WebView

    private func buildWindow() {
        let config = WKWebViewConfiguration()
        config.preferences.setValue(true, forKey: "developerExtrasEnabled")
        config.websiteDataStore = .default()

        let frame = NSRect(x: 0, y: 301, width: 1280, height: 860)
        window = NSWindow(
            contentRect: frame,
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        window.title = "ZenForge"
        window.minSize = NSSize(width: 860, height: 600)
        window.center()
        window.setFrameAutosaveName("ZenForgeMainWindow")
        window.delegate = self
        window.isReleasedWhenClosed = true
        window.collectionBehavior = [.fullScreenPrimary]

        webView = WKWebView(frame: window.contentView!.bounds, configuration: config)
        webView.navigationDelegate = self
        webView.uiDelegate = self
        webView.allowsMagnification = false
        webView.autoresizingMask = [.width, .height]

        let controller = NativeVoiceController(webView: webView)
        voice = controller
        config.userContentController.add(controller, name: "zfVoice")

        window.contentView?.addSubview(webView)
    }

    private func showStartupFailure(_ message: String) {
        // Show the alert without tearing down the call stack first.
        DispatchQueue.main.async { [weak self] in
            let alert = NSAlert()
            alert.alertStyle = .critical
            alert.messageText = "ZenForge couldn't start"
            alert.informativeText = message
            alert.addButton(withTitle: "OK")
            _ = self?.window
            alert.runModal()
            NSApp.terminate(nil)
        }
    }

    // MARK: Menu bar

    private func buildMenu() {
        let mainMenu = NSMenu()

        // App menu
        let appItem = NSMenuItem()
        mainMenu.addItem(appItem)
        let appMenu = NSMenu()
        appItem.submenu = appMenu
        appMenu.addItem(withTitle: "About ZenForge", action: #selector(NSApplication.orderFrontStandardAboutPanel(_:)), keyEquivalent: "")
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Hide ZenForge", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        let hideOthers = appMenu.addItem(withTitle: "Hide Others", action: #selector(NSApplication.hideOtherApplications(_:)), keyEquivalent: "h")
        hideOthers.keyEquivalentModifierMask = [.command, .option]
        appMenu.addItem(withTitle: "Show All", action: #selector(NSApplication.unhideAllApplications(_:)), keyEquivalent: "")
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Quit ZenForge", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        NSApp.mainMenu = mainMenu

        // Edit menu — required for native text editing & copy/paste in WKWebView.
        let editItem = NSMenuItem()
        mainMenu.addItem(editItem)
        let editMenu = NSMenu(title: "Edit")
        editItem.submenu = editMenu
        editMenu.addItem(withTitle: "Undo", action: Selector(("undo:")), keyEquivalent: "z")
        let redo = editMenu.addItem(withTitle: "Redo", action: Selector(("redo:")), keyEquivalent: "z")
        redo.keyEquivalentModifierMask = [.command, .shift]
        editMenu.addItem(.separator())
        editMenu.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        editMenu.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        editMenu.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        editMenu.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editMenu.addItem(.separator())
        let emoji = editMenu.addItem(withTitle: "Emoji & Symbols", action: #selector(NSApplication.orderFrontCharacterPalette(_:)), keyEquivalent: "")
        emoji.keyEquivalentModifierMask = [.command, .control]

        // View menu
        let viewItem = NSMenuItem()
        mainMenu.addItem(viewItem)
        let viewMenu = NSMenu(title: "View")
        viewItem.submenu = viewMenu
        let reload = viewMenu.addItem(withTitle: "Reload", action: #selector(reloadPage(_:)), keyEquivalent: "r")
        reload.target = self
        viewMenu.addItem(.separator())
        let actual = viewMenu.addItem(withTitle: "Actual Size", action: #selector(actualSize(_:)), keyEquivalent: "0")
        actual.target = self
        let zoomIn = viewMenu.addItem(withTitle: "Zoom In", action: #selector(zoomInPage(_:)), keyEquivalent: "+")
        zoomIn.target = self
        let zoomOut = viewMenu.addItem(withTitle: "Zoom Out", action: #selector(zoomOutPage(_:)), keyEquivalent: "-")
        zoomOut.target = self
        viewMenu.addItem(.separator())
        let fullScreen = viewMenu.addItem(withTitle: "Toggle Full Screen", action: #selector(NSWindow.toggleFullScreen(_:)), keyEquivalent: "f")
        fullScreen.target = self

        // Window menu
        let windowItem = NSMenuItem()
        mainMenu.addItem(windowItem)
        let windowMenu = NSMenu(title: "Window")
        windowItem.submenu = windowMenu
        windowMenu.addItem(withTitle: "Minimize", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        windowMenu.addItem(withTitle: "Zoom", action: #selector(NSWindow.performZoom(_:)), keyEquivalent: "")
        windowMenu.addItem(.separator())
        windowMenu.addItem(withTitle: "Close", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        NSApp.windowsMenu = windowMenu
    }

    @objc private func reloadPage(_ sender: Any?) {
        guard booted else { return }
        webView.reload()
    }

    @objc private func actualSize(_ sender: Any?) {
        webView.pageZoom = 1.0
    }

    @objc private func zoomInPage(_ sender: Any?) {
        webView.pageZoom = min(3.0, webView.pageZoom * 1.1)
    }

    @objc private func zoomOutPage(_ sender: Any?) {
        webView.pageZoom = max(0.5, webView.pageZoom / 1.1)
    }

    @objc private func toggleFullScreen(_ sender: Any?) {
        window.toggleFullScreen(sender)
    }

    // MARK: WKNavigationDelegate

    private func isLocal(_ url: URL) -> Bool {
        guard let host = url.host else { return false }
        return host == "127.0.0.1" || host == "localhost" || host == "::1"
    }

    func webView(_ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction, decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        guard let url = navigationAction.request.url else {
            decisionHandler(.allow)
            return
        }
        let scheme = url.scheme?.lowercased() ?? ""
        if navigationAction.targetFrame?.isMainFrame == true, !isLocal(url) {
            if scheme == "http" || scheme == "https" || scheme == "mailto" || scheme == "tel" {
                NSWorkspace.shared.open(url)
                decisionHandler(.cancel)
                return
            }
        }
        decisionHandler(.allow)
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        let nsError = error as NSError
        if nsError.domain == NSURLErrorDomain,
           nsError.code == NSURLErrorCannotConnectToHost,
           let base = server.baseURL, booted {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.4) { [weak self] in
                self?.webView.load(URLRequest(url: base))
            }
        }
    }

    // MARK: WKUIDelegate

    func webView(_ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration, for navigationAction: WKNavigationAction, windowFeatures: WKWindowFeatures) -> WKWebView? {
        if let url = navigationAction.request.url {
            let scheme = url.scheme?.lowercased() ?? ""
            if scheme == "http" || scheme == "https" || scheme == "mailto" || scheme == "tel" {
                NSWorkspace.shared.open(url)
            }
        }
        return nil
    }

    func webView(_ webView: WKWebView, runJavaScriptAlertPanelWithMessage message: String, initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping () -> Void) {
        let alert = NSAlert()
        alert.messageText = "ZenForge"
        alert.informativeText = message
        alert.addButton(withTitle: "OK")
        alert.beginSheetModal(for: window, completionHandler: { _ in completionHandler() })
    }

    func webView(_ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String, initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping (Bool) -> Void) {
        let alert = NSAlert()
        alert.messageText = "Confirm"
        alert.informativeText = message
        alert.addButton(withTitle: "OK")
        alert.addButton(withTitle: "Cancel")
        alert.beginSheetModal(for: window, completionHandler: { response in
            completionHandler(response == .alertFirstButtonReturn)
        })
    }

    func webView(_ webView: WKWebView, runOpenPanelWith parameters: WKOpenPanelParameters, initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping ([URL]?) -> Void) {
        let panel = NSOpenPanel()
        panel.allowsMultipleSelection = parameters.allowsMultipleSelection
        panel.canChooseDirectories = parameters.allowsDirectories
        panel.canChooseFiles = true
        panel.beginSheetModal(for: window) { response in
            completionHandler(response == .OK ? panel.urls : nil)
        }
    }
}

// MARK: - Entry point

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.run()
