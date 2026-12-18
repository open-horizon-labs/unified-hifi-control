import AVFoundation
import Observation
@preconcurrency import Speech

/// The microphone only fills the editor. A second, explicit Send authorizes the request.
@MainActor @Observable
final class DJDictation {
    private(set) var recording = false
    private(set) var preparing = false
    private(set) var transcript = ""
    private(set) var issue: String?
    private var recognition: SFSpeechRecognitionTask?
    private var engine: AVAudioEngine?
    private var serial = 0

    func start() async {
        guard !preparing, !recording else { return }
        issue = nil
        transcript = ""
        preparing = true
        let ticket = serial
        defer { if serial == ticket { preparing = false } }
        guard let recognizer = SFSpeechRecognizer(), recognizer.supportsOnDeviceRecognition, recognizer.isAvailable else {
            issue = "On-device dictation isn’t available for this language. Type your request instead."
            return
        }
        let speech = await withCheckedContinuation { continuation in
            SFSpeechRecognizer.requestAuthorization { continuation.resume(returning: $0) }
        }
        guard serial == ticket else { return }
        guard speech == .authorized, await AVAudioApplication.requestRecordPermission() else {
            if serial == ticket { issue = "To dictate a request, allow speech recognition and microphone access in Settings." }
            return
        }
        guard serial == ticket, !Task.isCancelled else { return }
        let audio = AVAudioSession.sharedInstance()
        do {
            try audio.setCategory(.playAndRecord, mode: .measurement, options: [.mixWithOthers, .defaultToSpeaker])
            try audio.setActive(true)
            let input = AVAudioEngine()
            let node = input.inputNode
            let format = node.outputFormat(forBus: 0)
            guard format.channelCount > 0, format.sampleRate > 0 else {
                try? audio.setActive(false, options: .notifyOthersOnDeactivation)
                issue = "Microphone unavailable. Check your audio input."
                return
            }
            let request = SFSpeechAudioBufferRecognitionRequest()
            request.requiresOnDeviceRecognition = true
            request.shouldReportPartialResults = true
            node.installTap(onBus: 0, bufferSize: 1024, format: format) { @Sendable buffer, _ in
                request.append(buffer)
            }
            engine = input
            recognition = recognizer.recognitionTask(with: request) { @Sendable [weak self] result, error in
                let words = result?.bestTranscription.formattedString
                let done = result?.isFinal == true || error != nil
                Task { @MainActor in
                    guard let self, self.serial == ticket else { return }
                    if let words { self.transcript = words }
                    if done { self.stop() }
                }
            }
            input.prepare()
            try input.start()
            recording = true
        } catch {
            stop()
            issue = "Microphone unavailable. Type your request instead."
        }
    }

    func stop() {
        serial += 1
        preparing = false
        if recording && transcript.isEmpty { issue = "Didn’t catch that. Tap the mic to try again." }
        recording = false
        recognition?.cancel()
        recognition = nil
        if let engine {
            engine.stop()
            engine.inputNode.removeTap(onBus: 0)
            self.engine = nil
            try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
        }
    }
}
