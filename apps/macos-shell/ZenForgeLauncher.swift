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

    /// Loopback port of the bundled zf-server; set alongside
    /// `FloatingVoiceHUD.shared.serverPort`. `0` disables the local-first
    /// `/voice/transcribe` path and uses SFSpeechRecognizer only.
    var serverPort: Int = 0

    // Local-first ASR (`/voice/transcribe`) session state.
    private var asrMode = false
    private var asrPcm = Data()
    private var asrPreRoll = Data()
    private var asrConverter: AVAudioConverter?
    private var asrTargetFormat: AVAudioFormat?
    private var asrSpeechDetected = false
    private var asrSpeechAccum: TimeInterval = 0
    private var asrSilenceAccum: TimeInterval = 0
    private var asrActiveDuration: TimeInterval = 0
    private var asrNoiseFloor: Float = 0.008
    private var asrSubmitting = false

    // Cached `GET /voice/status` verdict so repeated mic taps are instant.
    private var asrStatusCache: Bool?
    private var asrStatusCheckedAt = Date.distantPast

    // Adaptive VAD thresholds tuned for MacBook mics at normal desk distance:
    // conversational speech RMS is ~0.025-0.06, room/fan noise is ~0.005-0.015.
    private let asrMinSpeechThreshold: Float = 0.032
    private let asrMinSilenceThreshold: Float = 0.018
    private let asrSpeechHold: TimeInterval = 0.16
    private let asrSilenceLimit: TimeInterval = 0.90
    private let asrMinSpeechDuration: TimeInterval = 0.25
    private let asrMaxUtteranceDuration: TimeInterval = 18.0
    // Keep ~0.5s of pre-roll audio (16kHz * 2 bytes * 0.5s = 16,000 bytes)
    // so the start of the first word is never clipped while ignoring long idle noise.
    private let asrPreRollMaxBytes: Int = 16_000

    var onEnterControlMode: ((Bool) -> Void)?
    var onExitControlMode: (() -> Void)?

    init(webView: WKWebView) {
        self.webView = webView
        super.init()
        FloatingVoiceHUD.shared.onSubmit = { [weak self] text in
            self?.emit(["type": "control_submit", "text": text])
        }
        FloatingVoiceHUD.shared.onStop = { [weak self] in
            self?.emit(["type": "control_stop"])
        }
        FloatingVoiceHUD.shared.onMicToggle = { [weak self] in
            self?.emit(["type": "control_mic_toggle"])
        }
        FloatingVoiceHUD.shared.onExit = { [weak self] in
            self?.emit(["type": "control_exit"])
        }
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
            let statusText = (body["statusText"] as? String) ?? ""
            let listening = (body["listening"] as? Bool) ?? (state == "listening")
            let clearInput = (body["clearInput"] as? Bool) ?? false
            DispatchQueue.main.async {
                FloatingVoiceHUD.shared.update(
                    visible: visible,
                    state: state,
                    text: text,
                    statusText: statusText,
                    listening: listening,
                    clearInput: clearInput
                )
            }
        case "enter_control_mode":
            let hideMain = (body["hideMainWindow"] as? Bool) ?? true
            DispatchQueue.main.async { [weak self] in
                self?.onEnterControlMode?(hideMain)
            }
        case "exit_control_mode":
            DispatchQueue.main.async { [weak self] in
                self?.onExitControlMode?()
            }
        default:
            break
        }
    }

    func emitHotkey(_ action: String) {
        emit(["type": "hotkey", "action": action])
    }

    func emitControlExit() {
        emit(["type": "control_exit"])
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

        let port = serverPort
        guard port > 0 else {
            beginSpeechStart()
            return
        }
        probeAsrAvailable(port: port) { [weak self] available in
            guard let self else { return }
            if available {
                self.requestMicrophoneThenAsr(port: port)
            } else {
                self.beginSpeechStart()
            }
        }
    }

    private func beginSpeechStart() {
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

    /// Probes `GET /voice/status` with a fast timeout and caches the verdict
    /// for 5 seconds. Any transport error (server still booting, etc.) reports
    /// `false` so the caller falls back to native SFSpeechRecognizer.
    private func probeAsrAvailable(port: Int, completion: @escaping (Bool) -> Void) {
        let cacheAge = Date().timeIntervalSince(asrStatusCheckedAt)
        if let cached = asrStatusCache, cacheAge < 5.0 {
            completion(cached)
            return
        }
        guard let url = URL(string: "http://127.0.0.1:\(port)/voice/status") else {
            completion(false)
            return
        }
        var request = URLRequest(url: url)
        request.timeoutInterval = 0.3
        request.cachePolicy = .reloadIgnoringLocalCacheData
        URLSession.shared.dataTask(with: request) { [weak self] data, response, _ in
            let http = response as? HTTPURLResponse
            let available: Bool
            if http?.statusCode == 200,
               let data,
               let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let flag = json["available"] as? Bool {
                available = flag
            } else {
                available = false
            }
            DispatchQueue.main.async {
                guard let self else {
                    completion(available)
                    return
                }
                self.asrStatusCache = available
                self.asrStatusCheckedAt = Date()
                completion(available)
            }
        }.resume()
    }

    private func invalidateAsrStatusCache() {
        asrStatusCache = false
        asrStatusCheckedAt = Date()
    }

    private func requestMicrophoneThenAsr(port: Int) {
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized:
            startAsrCapture(port: port)
        case .notDetermined:
            AVCaptureDevice.requestAccess(for: .audio) { [weak self] granted in
                DispatchQueue.main.async {
                    guard let self else { return }
                    if granted {
                        self.startAsrCapture(port: port)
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

    // MARK: - Local-first ASR path (PCM 16kHz mono WAV + energy VAD)

    private func startAsrCapture(port: Int) {
        guard !isListening else { return }
        cleanupAudio()

        let inputNode = audioEngine.inputNode
        let format = inputNode.inputFormat(forBus: 0)
        guard format.channelCount > 0, format.sampleRate > 0 else {
            emitError("No microphone input device is available.")
            emitStatus("idle")
            return
        }

        guard let target = AVAudioFormat(
            commonFormat: .pcmFormatInt16,
            sampleRate: 16000,
            channels: 1,
            interleaved: true
        ), let converter = AVAudioConverter(from: format, to: target) else {
            emitError("Unable to configure audio conversion for voice input.")
            emitStatus("idle")
            return
        }

        asrMode = true
        asrConverter = converter
        asrTargetFormat = target
        asrPcm.removeAll(keepingCapacity: true)
        asrPreRoll.removeAll(keepingCapacity: true)
        asrSpeechDetected = false
        asrSpeechAccum = 0
        asrSilenceAccum = 0
        asrActiveDuration = 0
        asrNoiseFloor = 0.008
        asrSubmitting = false
        lastLevelEmit = Date.distantPast
        lastPartial = ""
        FloatingVoiceHUD.shared.setStatusPillIfVisible("Listening…")

        let levelThrottle: TimeInterval = 1.0 / 15.0
        inputNode.removeTap(onBus: 0)
        inputNode.installTap(onBus: 0, bufferSize: 2048, format: format) { [weak self] buffer, _ in
            guard let self, self.asrMode, !self.asrSubmitting else { return }
            let duration = Double(buffer.frameLength) / format.sampleRate

            self.asrConverter?.reset()
            let ratio = target.sampleRate / format.sampleRate
            let capacity = AVAudioFrameCount(Double(buffer.frameLength) * ratio) + 128
            guard let outBuffer = AVAudioPCMBuffer(pcmFormat: target, frameCapacity: capacity) else { return }

            var consumed = false
            let inputBlock: AVAudioConverterInputBlock = { _, outStatus in
                if consumed {
                    outStatus.pointee = .noDataNow
                    return nil
                }
                consumed = true
                outStatus.pointee = .haveData
                return buffer
            }
            var error: NSError?
            let status = self.asrConverter?.convert(to: outBuffer, error: &error, withInputFrom: inputBlock) ?? .error
            if let error {
                print("[zf-voice] PCM convert failed: \(error.localizedDescription)")
            }
            guard status != .error, outBuffer.frameLength > 0, let int16Data = outBuffer.int16ChannelData?[0] else {
                return
            }

            var sumSq: Float = 0
            for i in 0..<Int(outBuffer.frameLength) {
                let sample = Float(int16Data[i]) / 32768.0
                sumSq += sample * sample
            }
            let rms = sqrt(sumSq / Float(outBuffer.frameLength))

            // Dynamic noise-floor tracking: adapt thresholds to room ambience
            // while keeping conversational desk speech (~0.03 RMS) responsive.
            let speechThreshold = max(self.asrMinSpeechThreshold, self.asrNoiseFloor * 2.2)
            let silenceThreshold = max(self.asrMinSilenceThreshold, self.asrNoiseFloor * 1.45)
            if !self.asrSpeechDetected && rms < speechThreshold {
                self.asrNoiseFloor = min(0.030, self.asrNoiseFloor * 0.92 + rms * 0.08)
            }

            let scaled = min(1.0, max(0.0, (rms - self.asrNoiseFloor) * 5.0))
            let curved = pow(Float(scaled), 0.65)
            let now = Date()
            if now.timeIntervalSince(self.lastLevelEmit) >= levelThrottle {
                self.lastLevelEmit = now
                self.emit(["type": "level", "level": Double(curved)])
            }

            let chunk = Data(bytes: int16Data, count: Int(outBuffer.frameLength) * MemoryLayout<Int16>.size)

            if !self.asrSpeechDetected {
                // Keep only a short rolling pre-roll before real speech starts.
                self.asrPreRoll.append(chunk)
                if self.asrPreRoll.count > self.asrPreRollMaxBytes {
                    let excess = self.asrPreRoll.count - self.asrPreRollMaxBytes
                    self.asrPreRoll.removeSubrange(0..<excess)
                }
                if rms >= speechThreshold {
                    self.asrSpeechAccum += duration
                    if self.asrSpeechAccum >= self.asrSpeechHold {
                        self.asrSpeechDetected = true
                        self.asrSilenceAccum = 0
                        self.asrActiveDuration = self.asrSpeechAccum
                        self.asrPcm.append(self.asrPreRoll)
                        self.asrPreRoll.removeAll(keepingCapacity: true)
                        FloatingVoiceHUD.shared.setStatusPillIfVisible("Hearing voice…")
                    }
                } else {
                    self.asrSpeechAccum = 0
                }
            } else {
                self.asrPcm.append(chunk)
                self.asrActiveDuration += duration
                if rms >= speechThreshold {
                    self.asrSpeechAccum += duration
                }
                if rms < silenceThreshold {
                    self.asrSilenceAccum += duration
                } else {
                    self.asrSilenceAccum = 0
                }
                if self.asrSilenceAccum >= self.asrSilenceLimit
                    || self.asrActiveDuration >= self.asrMaxUtteranceDuration
                {
                    DispatchQueue.main.async { [weak self] in
                        self?.finishAsrCapture(port: port, manual: false)
                    }
                }
            }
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
        isListening = true
        emitStatus("listening")
    }

    /// Stops the tap and either uploads the captured PCM (wrapped as WAV) to
    /// `/voice/transcribe`, or lets the session go idle when there was no
    /// speech (auto-finished) or nothing was captured (manual stop).
    private func finishAsrCapture(port: Int, manual: Bool) {
        guard asrMode, !asrSubmitting else { return }
        asrSubmitting = true

        if audioEngine.isRunning {
            audioEngine.stop()
        }
        audioEngine.inputNode.removeTap(onBus: 0)

        if !manual && !asrSpeechDetected {
            asrSubmitting = false
            stopInternal()
            return
        }
        // Too little speech to be an utterance (fan noise, clicks, breathing):
        // discard silently on auto-finish, but always honor explicit manual stop
        // if we captured audio.
        if !manual && asrSpeechAccum < asrMinSpeechDuration {
            asrSubmitting = false
            stopInternal()
            return
        }
        if asrPcm.isEmpty && manual && !asrPreRoll.isEmpty {
            asrPcm = asrPreRoll
            asrPreRoll = Data()
        }
        if asrPcm.isEmpty {
            asrSubmitting = false
            stopInternal()
            return
        }

        let pcm = asrPcm
        asrPcm = Data()

        let wav = Self.wrapPcmAsWav(pcm, sampleRate: 16000)
        asrMode = false
        isListening = false
        FloatingVoiceHUD.shared.setStatusPillIfVisible("Transcribing…")
        emit(["type": "partial", "text": "Transcribing…"])

        postTranscription(port: port, wav: wav)
    }

    private func postTranscription(port: Int, wav: Data) {
        guard let url = URL(string: "http://127.0.0.1:\(port)/voice/transcribe") else {
            handleTranscriptionFailure("Invalid voice endpoint.")
            return
        }
        let payload: [String: Any] = [
            "audio_base64": wav.base64EncodedString(),
            "language": "auto",
        ]
        guard let body = try? JSONSerialization.data(withJSONObject: payload) else {
            handleTranscriptionFailure("Unable to encode voice payload.")
            return
        }
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = body
        request.timeoutInterval = 90.0
        request.cachePolicy = .reloadIgnoringLocalCacheData

        URLSession.shared.dataTask(with: request) { [weak self] data, response, error in
            DispatchQueue.main.async {
                guard let self else { return }
                let http = response as? HTTPURLResponse
                let ok = http?.statusCode == 200
                if ok,
                   let data,
                   let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                   let text = json["text"] as? String {
                    self.asrSubmitting = false
                    let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
                    if !trimmed.isEmpty {
                        self.emit(["type": "final", "text": trimmed])
                    } else {
                        // Clear the "Transcribing…" placeholder before going idle.
                        self.emit(["type": "partial", "text": ""])
                        self.emitStatus("idle")
                    }
                    return
                }
                if let error {
                    self.handleTranscriptionFailure(error.localizedDescription)
                } else if let http, http.statusCode == 503 {
                    self.handleTranscriptionFailure("Local voice backend unavailable (503).")
                } else {
                    self.handleTranscriptionFailure("Voice transcription failed (HTTP \(http?.statusCode ?? 0)).")
                }
            }
        }.resume()
    }

    private func handleTranscriptionFailure(_ message: String) {
        asrSubmitting = false
        invalidateAsrStatusCache()
        emitError(message)
        emitStatus("idle")
    }

    /// Wraps little-endian 16-bit mono PCM bytes with a 44-byte RIFF/WAVE header.
    private static func wrapPcmAsWav(_ pcm: Data, sampleRate: UInt32) -> Data {
        let channels: UInt16 = 1
        let bitsPerSample: UInt16 = 16
        let byteRate = sampleRate * UInt32(channels) * UInt32(bitsPerSample) / 8
        let blockAlign = channels * bitsPerSample / 8
        let dataSize = UInt32(pcm.count)
        let riffSize = 36 + dataSize

        var wav = Data(capacity: 44 + pcm.count)
        func appendU32(_ value: UInt32) {
            var le = value.littleEndian
            withUnsafeBytes(of: &le) { wav.append(contentsOf: $0) }
        }
        func appendU16(_ value: UInt16) {
            var le = value.littleEndian
            withUnsafeBytes(of: &le) { wav.append(contentsOf: $0) }
        }
        wav.append(contentsOf: Array("RIFF".utf8))
        appendU32(riffSize)
        wav.append(contentsOf: Array("WAVE".utf8))
        wav.append(contentsOf: Array("fmt ".utf8))
        appendU32(16)                 // PCM fmt chunk size
        appendU16(1)                  // PCM format tag
        appendU16(channels)
        appendU32(sampleRate)
        appendU32(byteRate)
        appendU16(blockAlign)
        appendU16(bitsPerSample)
        wav.append(contentsOf: Array("data".utf8))
        appendU32(dataSize)
        wav.append(pcm)
        return wav
    }

    func stop() {
        DispatchQueue.main.async { [weak self] in
            self?.stopInternal()
        }
    }

    private func stopInternal() {
        if asrMode {
            // Manual stop: submit captured audio (even if spoken softly), else go idle.
            if (asrSpeechDetected || asrPreRoll.count >= 6_400) && !asrSubmitting {
                finishAsrCapture(port: serverPort, manual: true)
                return
            }
            taskGeneration += 1
            cleanupAudio()
            isListening = false
            asrSubmitting = false
            emitStatus("idle")
            return
        }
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
        asrMode = false
        asrConverter = nil
        asrTargetFormat = nil
        asrPcm = Data()
        asrSpeechDetected = false
        asrSpeechAccum = 0
        asrSilenceAccum = 0
    }
}

// MARK: - Interactive floating Control Bar (Skydive-style desktop capsule)

/// Borderless floating panel that can accept keyboard focus in its text field
/// without activating or bringing forward the main ZenForge window.
final class KeyablePanel: NSPanel {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }
}

/// Frosted Skydive-style floating capsule pinned at the top-center of the
/// active screen (draggable anywhere). Supports typing commands, live voice
/// transcription, one-click Stop, and returning to the main ZenForge window.
final class FloatingVoiceHUD: NSObject, NSTextFieldDelegate {
    static let shared = FloatingVoiceHUD()

    var onSubmit: ((String) -> Void)?
    var onStop: (() -> Void)?
    var onMicToggle: (() -> Void)?
    var onExit: (() -> Void)?
    var serverPort: Int = 0
    private(set) var isSessionActive: Bool = false

    private let panel: KeyablePanel
    private let rootView: NSView
    private let capsuleView: NSVisualEffectView
    private let dotView: NSView
    private let textField: NSTextField
    private let micButton: NSButton
    private let actionButton: NSButton
    private let exitButton: NSButton

    private let statusPillView: NSVisualEffectView
    private let statusLabel: NSTextField

    private var isVisible = false
    private var currentState: String = "idle"
    private var currentListening = false
    private var hasUserDragged = false
    private var sessionPollTimer: Timer?

    private let capsuleWidth: CGFloat = 452
    private let capsuleHeight: CGFloat = 44
    private let statusGap: CGFloat = 6
    private let statusHeight: CGFloat = 26
    private let totalHeight: CGFloat = 76

    private override init() {
        panel = KeyablePanel(
            contentRect: NSRect(x: 0, y: 0, width: capsuleWidth, height: totalHeight),
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        panel.level = .statusBar
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.ignoresMouseEvents = false
        panel.isMovableByWindowBackground = true
        panel.hidesOnDeactivate = false
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
        panel.becomesKeyOnlyIfNeeded = true
        panel.isReleasedWhenClosed = false

        rootView = NSView(frame: NSRect(x: 0, y: 0, width: capsuleWidth, height: totalHeight))
        rootView.wantsLayer = true
        rootView.layer?.backgroundColor = NSColor.clear.cgColor

        // Main capsule positioned at the top of rootView so showing/hiding the
        // lower status pill never shifts the capsule vertically.
        capsuleView = NSVisualEffectView(frame: NSRect(x: 0, y: statusHeight + statusGap, width: capsuleWidth, height: capsuleHeight))
        capsuleView.material = .hudWindow
        capsuleView.blendingMode = .behindWindow
        capsuleView.state = .active
        capsuleView.wantsLayer = true
        capsuleView.layer?.cornerRadius = capsuleHeight / 2
        capsuleView.layer?.masksToBounds = true
        capsuleView.layer?.borderWidth = 1.5
        capsuleView.layer?.borderColor = NSColor.systemBlue.withAlphaComponent(0.55).cgColor

        dotView = NSView(frame: NSRect(x: 16, y: (capsuleHeight - 9) / 2, width: 9, height: 9))
        dotView.wantsLayer = true
        dotView.layer?.cornerRadius = 4.5
        dotView.layer?.backgroundColor = NSColor.systemGray.cgColor

        textField = NSTextField(frame: NSRect(x: 34, y: 11, width: 300, height: 22))
        textField.placeholderString = "Ask ZenPilot..."
        textField.font = NSFont.systemFont(ofSize: 14, weight: .regular)
        textField.textColor = .labelColor
        textField.isBordered = false
        textField.drawsBackground = false
        textField.focusRingType = .none
        textField.usesSingleLineMode = true
        textField.cell?.isScrollable = true
        textField.cell?.wraps = false

        micButton = NSButton(frame: NSRect(x: 342, y: 7, width: 30, height: 30))
        micButton.isBordered = false
        micButton.bezelStyle = .regularSquare
        micButton.wantsLayer = true
        micButton.layer?.cornerRadius = 15
        micButton.toolTip = "Toggle continuous voice (hands-free)"
        if let img = NSImage(systemSymbolName: "mic", accessibilityDescription: "Voice") {
            micButton.image = img
        } else {
            micButton.title = "🎙"
        }

        actionButton = NSButton(frame: NSRect(x: 376, y: 7, width: 30, height: 30))
        actionButton.isBordered = false
        actionButton.bezelStyle = .regularSquare
        actionButton.wantsLayer = true
        actionButton.layer?.cornerRadius = 15
        actionButton.toolTip = "Send command"
        if let img = NSImage(systemSymbolName: "arrow.up.circle.fill", accessibilityDescription: "Send") {
            actionButton.image = img
        } else {
            actionButton.title = "↑"
        }

        exitButton = NSButton(frame: NSRect(x: 410, y: 7, width: 30, height: 30))
        exitButton.isBordered = false
        exitButton.bezelStyle = .regularSquare
        exitButton.wantsLayer = true
        exitButton.layer?.cornerRadius = 15
        exitButton.toolTip = "Return to ZenForge window"
        if let img = NSImage(systemSymbolName: "macwindow", accessibilityDescription: "Main Window") {
            exitButton.image = img
        } else {
            exitButton.title = "↗"
        }

        capsuleView.addSubview(dotView)
        capsuleView.addSubview(textField)
        capsuleView.addSubview(micButton)
        capsuleView.addSubview(actionButton)
        capsuleView.addSubview(exitButton)

        // Secondary status pill directly beneath the capsule.
        statusPillView = NSVisualEffectView(frame: NSRect(x: (capsuleWidth - 220) / 2, y: 0, width: 220, height: statusHeight))
        statusPillView.material = .hudWindow
        statusPillView.blendingMode = .behindWindow
        statusPillView.state = .active
        statusPillView.wantsLayer = true
        statusPillView.layer?.cornerRadius = statusHeight / 2
        statusPillView.layer?.masksToBounds = true
        statusPillView.layer?.borderWidth = 0.75
        statusPillView.layer?.borderColor = NSColor.separatorColor.cgColor
        statusPillView.isHidden = true

        statusLabel = NSTextField(labelWithString: "")
        statusLabel.font = NSFont.systemFont(ofSize: 11.5, weight: .medium)
        statusLabel.textColor = .secondaryLabelColor
        statusLabel.alignment = .center
        statusLabel.lineBreakMode = .byTruncatingTail
        statusLabel.maximumNumberOfLines = 1
        statusLabel.frame = NSRect(x: 12, y: 5, width: 196, height: 16)
        statusPillView.addSubview(statusLabel)

        rootView.addSubview(capsuleView)
        rootView.addSubview(statusPillView)
        panel.contentView = rootView

        super.init()

        textField.delegate = self
        micButton.target = self
        micButton.action = #selector(handleMicClick)
        actionButton.target = self
        actionButton.action = #selector(handleActionClick)
        exitButton.target = self
        exitButton.action = #selector(handleExitClick)
    }

    func showControlBar(focusInput: Bool = true) {
        let present = {
            self.hasUserDragged = false
            self.positionAtTopCenter()
            self.panel.alphaValue = 1
            self.panel.orderFrontRegardless()
            self.isVisible = true
            self.startSessionPolling()
            if focusInput {
                self.panel.makeKey()
                self.panel.makeFirstResponder(self.textField)
            }
        }
        if Thread.isMainThread {
            present()
        } else {
            DispatchQueue.main.async(execute: present)
        }
    }

    func update(
        visible: Bool,
        state: String,
        text: String,
        statusText: String = "",
        listening: Bool = false,
        clearInput: Bool = false
    ) {
        guard Thread.isMainThread else {
            DispatchQueue.main.async { [weak self] in
                self?.update(
                    visible: visible,
                    state: state,
                    text: text,
                    statusText: statusText,
                    listening: listening,
                    clearInput: clearInput
                )
            }
            return
        }

        if !visible {
            hide()
            return
        }

        currentState = state
        currentListening = listening

        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let isEditingText = (panel.firstResponder as? NSTextView)?.delegate as? NSTextField === textField
        if clearInput {
            textField.stringValue = ""
        } else if listening || !isEditingText {
            if !trimmed.isEmpty {
                textField.stringValue = trimmed
            }
        }

        applyVisualState(state: state, listening: listening)
        updateStatusPill(statusText)

        if !isVisible {
            if !hasUserDragged {
                positionAtTopCenter()
            }
            panel.alphaValue = 0
            panel.orderFrontRegardless()
            isVisible = true
            startSessionPolling()
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0.16
                panel.animator().alphaValue = 1
            }
        } else {
            panel.orderFrontRegardless()
        }
    }

    private func applyVisualState(state: String, listening: Bool) {
        let dotColor: NSColor
        let borderColor: NSColor
        switch state {
        case "working":
            dotColor = .systemBlue
            borderColor = NSColor.systemBlue.withAlphaComponent(0.8)
        case "listening":
            dotColor = .systemGreen
            borderColor = NSColor.systemBlue.withAlphaComponent(0.85)
        default:
            dotColor = listening ? .systemGreen : .systemGray
            borderColor = listening
                ? NSColor.systemBlue.withAlphaComponent(0.85)
                : NSColor.separatorColor
        }
        dotView.layer?.backgroundColor = dotColor.cgColor
        capsuleView.layer?.borderColor = borderColor.cgColor

        if listening {
            micButton.layer?.backgroundColor = NSColor.systemBlue.withAlphaComponent(0.18).cgColor
            micButton.contentTintColor = .systemBlue
            if let img = NSImage(systemSymbolName: "mic.fill", accessibilityDescription: "Voice Active") {
                micButton.image = img
            }
        } else {
            micButton.layer?.backgroundColor = NSColor.clear.cgColor
            micButton.contentTintColor = .secondaryLabelColor
            if let img = NSImage(systemSymbolName: "mic", accessibilityDescription: "Voice") {
                micButton.image = img
            }
        }

        if state == "working" || isSessionActive {
            actionButton.toolTip = "Stop current action"
            actionButton.layer?.backgroundColor = NSColor.labelColor.withAlphaComponent(0.9).cgColor
            actionButton.contentTintColor = .windowBackgroundColor
            if let img = NSImage(systemSymbolName: "stop.fill", accessibilityDescription: "Stop") {
                actionButton.image = img
            }
        } else {
            actionButton.toolTip = "Send command (Enter)"
            actionButton.layer?.backgroundColor = NSColor.clear.cgColor
            actionButton.contentTintColor = textField.stringValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                ? .tertiaryLabelColor
                : .systemBlue
            if let img = NSImage(systemSymbolName: "arrow.up.circle.fill", accessibilityDescription: "Send") {
                actionButton.image = img
            }
        }
        exitButton.contentTintColor = .secondaryLabelColor
    }

    private func updateStatusPill(_ raw: String) {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty {
            statusPillView.isHidden = true
            return
        }
        statusLabel.stringValue = trimmed
        let measured = (trimmed as NSString).size(withAttributes: [.font: statusLabel.font as Any]).width
        let pillWidth = min(capsuleWidth - 24, max(120, ceil(measured) + 28))
        statusPillView.frame = NSRect(x: (capsuleWidth - pillWidth) / 2, y: 0, width: pillWidth, height: statusHeight)
        statusLabel.frame = NSRect(x: 12, y: 5, width: pillWidth - 24, height: 16)
        statusPillView.isHidden = false
    }

    /// Updates only the status pill text when the Control Bar is currently
    /// visible; a no-op otherwise so hidden-bar key hints never surface it.
    func setStatusPillIfVisible(_ text: String) {
        let apply = {
            guard self.isVisible else { return }
            self.updateStatusPill(text)
        }
        if Thread.isMainThread {
            apply()
        } else {
            DispatchQueue.main.async(execute: apply)
        }
    }

    private func positionAtTopCenter() {
        let screen = NSScreen.main ?? NSScreen.screens.first
        guard let visible = screen?.visibleFrame else { return }
        let x = visible.midX - capsuleWidth / 2
        let y = visible.maxY - totalHeight - 14
        panel.setFrameOrigin(NSPoint(x: x, y: y))
    }

    private func hide() {
        guard isVisible else { return }
        isVisible = false
        statusPillView.isHidden = true
        stopSessionPolling()
        panel.orderOut(nil)
    }

    // MARK: - Native session status polling

    /// Polls `GET /computer/session` directly from Swift so the status pill
    /// keeps updating even when the hidden main window's WKWebView throttles
    /// the JS timer that normally drives it.
    private func startSessionPolling() {
        guard serverPort > 0, sessionPollTimer == nil else { return }
        let timer = Timer(timeInterval: 0.7, repeats: true) { [weak self] _ in
            self?.pollSessionStatus()
        }
        RunLoop.main.add(timer, forMode: .common)
        sessionPollTimer = timer
        pollSessionStatus()
    }

    private func stopSessionPolling() {
        sessionPollTimer?.invalidate()
        sessionPollTimer = nil
    }

    private func pollSessionStatus() {
        let port = serverPort
        guard port > 0, let url = URL(string: "http://127.0.0.1:\(port)/computer/session") else { return }
        var request = URLRequest(url: url)
        request.timeoutInterval = 1.0
        request.cachePolicy = .reloadIgnoringLocalCacheData
        URLSession.shared.dataTask(with: request) { [weak self] data, _, _ in
            guard let data,
                  let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                  let active = json["active"] as? Bool else { return }
            let session = json["session"] as? [String: Any]
            let state = session?["state"] as? String ?? ""
            let detail = session?["detail"] as? String ?? ""
            let metrics = session?["metrics"] as? [String: Any]
            let actions = (metrics?["actions_executed"] as? NSNumber)?.intValue ?? 0
            let avgMs = (metrics?["avg_policy_ms"] as? NSNumber)?.doubleValue ?? 0
            DispatchQueue.main.async { [weak self] in
                self?.applySessionStatus(active: active, state: state, detail: detail, actions: actions, avgMs: avgMs)
            }
        }.resume()
    }

    private func applySessionStatus(active: Bool, state: String, detail: String, actions: Int, avgMs: Double) {
        let wasActive = isSessionActive
        if active {
            isSessionActive = true
            var text = "Running · \(actions) actions"
            if avgMs > 0 {
                text += " · \(Int(avgMs))ms"
            }
            updateStatusPill(text)
            applyVisualState(state: "working", listening: currentListening)
        } else if wasActive {
            isSessionActive = false
            let fallback = detail.isEmpty ? state : detail
            updateStatusPill(fallback)
            applyVisualState(state: "idle", listening: currentListening)
        }
    }

    @objc private func handleMicClick() {
        onMicToggle?()
    }

    @objc private func handleActionClick() {
        if currentState == "working" || isSessionActive {
            onStop?()
            return
        }
        submitFieldText()
    }

    @objc private func handleExitClick() {
        onExit?()
    }

    private func submitFieldText() {
        let text = textField.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return }
        textField.stringValue = ""
        applyVisualState(state: currentState, listening: currentListening)
        onSubmit?(text)
    }

    func controlTextDidChange(_ obj: Notification) {
        applyVisualState(state: currentState, listening: currentListening)
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy commandSelector: Selector) -> Bool {
        if commandSelector == #selector(NSResponder.insertNewline(_:)) {
            submitFieldText()
            return true
        }
        if commandSelector == #selector(NSResponder.cancelOperation(_:)) {
            if !textField.stringValue.isEmpty {
                textField.stringValue = ""
                applyVisualState(state: currentState, listening: currentListening)
            } else {
                onExit?()
            }
            return true
        }
        return false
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
        FloatingVoiceHUD.shared.serverPort = port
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

    /// Requests the active computer-use session stop through
    /// `POST /computer/session/stop`. Best-effort, async, loopback only.
    static func stopComputerSession(port: Int) {
        guard let url = URL(string: "http://127.0.0.1:\(port)/computer/session/stop") else { return }
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.httpBody = Data("{}".utf8)
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.timeoutInterval = 1.5
        URLSession.shared.dataTask(with: request).resume()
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
    private var inControlMode = false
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
            _ = self?.handleKeyDown(event, isGlobal: true)
        }
        localKeyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            if self?.handleKeyDown(event, isGlobal: false) == true {
                return nil
            }
            return event
        }
    }

    @discardableResult
    private func handleKeyDown(_ event: NSEvent, isGlobal: Bool) -> Bool {
        // Option + Space (virtual key code 49) toggles Desktop Control Mode
        // from any app. Return true to swallow the keypress locally so it never
        // inserts a non-breaking space into the focused text field.
        if event.keyCode == 49, event.modifierFlags.intersection(.deviceIndependentFlagsMask) == .option {
            let now = Date()
            if let last = lastHotkeyAt, now.timeIntervalSince(last) < hotkeyDebounce { return true }
            lastHotkeyAt = now
            if let lastToggle = lastHotkeyToggleAt, now.timeIntervalSince(lastToggle) < hotkeyDebounce { return true }
            lastHotkeyToggleAt = now
            voice?.emitHotkey("toggle_control_mode")
            return true
        }

        // Physical keyboard auto-pause while a computer-use session is running:
        // a real keypress in another app yields sourcePid == 0, whereas
        // synthetic osascript / CGEvent keys carry a non-zero process ID.
        if isGlobal, event.keyCode != 53, FloatingVoiceHUD.shared.isSessionActive {
            let sourcePid = event.cgEvent?.getIntegerValueField(.eventSourceUnixProcessID) ?? -1
            if sourcePid == 0 {
                ZfServerProcess.stopComputerSession(port: server.port)
                FloatingVoiceHUD.shared.setStatusPillIfVisible("Paused (keyboard)")
                return false
            }
        }

        // Virtual key code 53 is Escape on every macOS keyboard layout.
        guard event.keyCode == 53 else { return false }
        let now = Date()
        if let last = lastEscAt, now.timeIntervalSince(last) <= doubleEscWindow {
            lastEscAt = nil
            ZfServerProcess.stopComputerSession(port: server.port)
            FloatingVoiceHUD.shared.setStatusPillIfVisible("Stopped (Esc×2)")
        } else {
            lastEscAt = now
        }
        return false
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
        voice?.serverPort = server.port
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
        !inControlMode
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if !flag || inControlMode {
            inControlMode = false
            FloatingVoiceHUD.shared.update(visible: false, state: "idle", text: "")
            voice?.emitControlExit()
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
        window.isReleasedWhenClosed = false
        window.collectionBehavior = [.fullScreenPrimary]

        webView = WKWebView(frame: window.contentView!.bounds, configuration: config)
        webView.navigationDelegate = self
        webView.uiDelegate = self
        webView.allowsMagnification = false
        webView.autoresizingMask = [.width, .height]

        let controller = NativeVoiceController(webView: webView)
        controller.onEnterControlMode = { [weak self] hideMain in
            guard let self else { return }
            self.inControlMode = true
            // Show the floating Control Bar synchronously BEFORE hiding the
            // main window so macOS always sees an active window in our app.
            FloatingVoiceHUD.shared.showControlBar(focusInput: true)
            if hideMain {
                self.window.orderOut(nil)
            }
        }
        controller.onExitControlMode = { [weak self] in
            guard let self else { return }
            self.inControlMode = false
            FloatingVoiceHUD.shared.update(visible: false, state: "idle", text: "")
            self.window.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
        }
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
