// Speech to a draft, on the phone only: Apple's recognizer with on-device recognition
// required, so no audio and no text leaves the phone here. What is heard goes to the
// caller as text for the draft; this file sends nothing anywhere and never submits.
import AVFoundation
import Speech

final class Dictation {
    /// Why dictation cannot start or why it ended early, in words for the person.
    struct Refusal: Error {
        let why: String
    }

    private let engine = AVAudioEngine()
    private var request: SFSpeechAudioBufferRecognitionRequest?
    private var task: SFSpeechRecognitionTask?
    private(set) var isListening = false

    /// The recognizer for the phone's language if it works on the device, else English.
    /// Nil when neither can recognize without a server.
    private static func recognizer() -> SFSpeechRecognizer? {
        for locale in [Locale.current, Locale(identifier: "en-US")] {
            if let found = SFSpeechRecognizer(locale: locale), found.supportsOnDeviceRecognition {
                return found
            }
        }
        return nil
    }

    /// Asks for speech and microphone permission if needed, then listens. `heard` gets
    /// everything heard so far each time it changes; `ended` comes once, with a reason
    /// when listening stopped for any cause but `stop()`. Both arrive on the main thread.
    func start(heard: @escaping (String) -> Void, ended: @escaping (Refusal?) -> Void) {
        guard !isListening else { return }
        isListening = true
        let fail = { (why: String) in
            DispatchQueue.main.async {
                self.isListening = false
                ended(Refusal(why: why))
            }
        }
        SFSpeechRecognizer.requestAuthorization { speech in
            guard speech == .authorized else {
                return fail("Speech recognition is off for Kajo. Turn it on in Settings.")
            }
            AVAudioApplication.requestRecordPermission { granted in
                guard granted else {
                    return fail("The microphone is off for Kajo. Turn it on in Settings.")
                }
                DispatchQueue.main.async {
                    // Stopped while a permission question was showing.
                    guard self.isListening else { return }
                    do {
                        try self.listen(heard: heard, ended: ended)
                    } catch {
                        self.finish()
                        ended(Refusal(why: (error as? Refusal)?.why ?? "The microphone could not start."))
                    }
                }
            }
        }
    }

    private func listen(heard: @escaping (String) -> Void, ended: @escaping (Refusal?) -> Void) throws {
        guard let recognizer = Dictation.recognizer(), recognizer.isAvailable else {
            throw Refusal(why: "This phone cannot recognize speech without a server, so Kajo does not listen.")
        }
        let request = SFSpeechAudioBufferRecognitionRequest()
        request.requiresOnDeviceRecognition = true
        request.shouldReportPartialResults = true
        // Commands are not prose: no added punctuation.
        request.addsPunctuation = false
        self.request = request

        let session = AVAudioSession.sharedInstance()
        try session.setCategory(.record, mode: .measurement, options: .duckOthers)
        try session.setActive(true, options: .notifyOthersOnDeactivation)
        let input = engine.inputNode
        input.installTap(onBus: 0, bufferSize: 1024, format: input.outputFormat(forBus: 0)) { buffer, _ in
            request.append(buffer)
        }
        engine.prepare()
        try engine.start()

        task = recognizer.recognitionTask(with: request) { [weak self] result, error in
            let text = result?.bestTranscription.formattedString
            let last = result?.isFinal == true
            DispatchQueue.main.async {
                guard let self, self.isListening else { return }
                if let text { heard(text) }
                if error != nil || last {
                    self.finish()
                    // Silence ends a session with an error too; what was heard stays.
                    ended(text == nil && error != nil ? Refusal(why: "Nothing was heard.") : nil)
                }
            }
        }
    }

    /// Stops listening. What was heard stays where the caller put it.
    func stop() {
        guard isListening else { return }
        finish()
    }

    private func finish() {
        isListening = false
        if engine.isRunning {
            engine.stop()
            engine.inputNode.removeTap(onBus: 0)
        }
        request?.endAudio()
        task?.cancel()
        request = nil
        task = nil
        try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    }
}
