import Foundation
import HiPhiDJ
@preconcurrency import LiteRTLM

/// Runs the downloaded Gemma on the CPU in this process, one reply at a time.
/// The engine loads on first use and is released on memory pressure, in the
/// background, when the listener picks another model and when the file is deleted.
actor GemmaGenerator: DJGenerator {
    /// The KV cache holds prompt and reply. Google AI Edge Gallery runs E2B-class models
    /// on iPhone with 4096 tokens; a longer prompt reports `DJContextOverflow`.
    static let contextTokens = 4096

    nonisolated let name: String
    private let modelPath: String
    private let cacheDirectory: URL
    private var engine: Engine?
    private var conversation: Conversation?
    private var replyID = 0
    /// Changes whenever the engine is released, so a reply started before that is discarded.
    private var epoch = 0
    private var running = false
    private var retired = false
    private var onIdle: CheckedContinuation<Void, Never>?
    /// Constrained JSON decoding (llguidance, built into LiteRT-LM's iOS framework) is used
    /// while it works. If the runtime refuses it, structured replies continue unconstrained:
    /// the schema stays in the instructions and HiPhiDJ validates every reply against it.
    private(set) var constrainedDecoding = true
    private var waiters: [(id: UUID, continuation: CheckedContinuation<Void, Error>)] = []

    init(model: URL, cache: URL, name: String) {
        modelPath = model.path
        cacheDirectory = cache
        self.name = name
    }

    func generate(instructions: String, prompt: String, schema: String?) async throws -> String {
        let started = epoch
        try await acquire()
        defer { release() }
        do {
            try current(started)
            let engine = try await loaded(started)
            guard let schema, constrainedDecoding else {
                return try await reply(engine, instructions, prompt, format: nil, structured: schema != nil, started)
            }
            let format = try ResponseFormat.json(schema: schema)
            do {
                return try await reply(engine, instructions, prompt, format: format, structured: true, started)
            } catch where retriesUnconstrained(error, started: started) {
                constrainedDecoding = false
                return try await reply(engine, instructions, prompt, format: nil, structured: true, started)
            }
        } catch {
            throw translate(error, started: started)
        }
    }

    private func reply(_ engine: Engine, _ instructions: String, _ prompt: String, format: ResponseFormat?,
                       structured: Bool, _ started: Int) async throws -> String {
        // Structured replies decode greedily, as in LiteRT-LM's own guided generation.
        var sampler: SamplerConfig?
        if structured { sampler = try SamplerConfig(topK: 1, topP: 1, temperature: 0) }
        let config = ConversationConfig(
            systemMessage: Message(instructions, role: .system),
            samplerConfig: sampler,
            enableResponseFormat: format != nil)
        let active = try await engine.createConversation(with: config)
        replyID += 1
        let id = replyID
        conversation = active
        defer {
            // Stream iteration can stop before the cancellation handler's actor hop.
            if Task.isCancelled { try? active.cancel() }
            conversation = nil
            active.close()
        }
        try current(started)
        var text = ""
        let stream = active.sendMessageStream(Message(prompt), responseFormat: format)
        try await withTaskCancellationHandler {
            for try await chunk in stream { text += chunk.toString }
        } onCancel: {
            Task { await self.cancelReply(id) }
        }
        try current(started)
        return text
    }

    private func cancelReply(_ id: Int) {
        guard id == replyID, let conversation else { return }
        try? conversation.cancel()
    }

    /// Only a runtime failure of the constrained turn itself is retried, never a cancellation,
    /// a release, a full context or a failed load.
    private func retriesUnconstrained(_ error: Error, started: Int) -> Bool {
        guard !(error is CancellationError), !(error is Released), !(error is DJError), !Task.isCancelled,
              epoch == started, let failure = error as? LiteRTLMError else { return false }
        return !Self.overflows(failure)
    }

    private static func overflows(_ failure: LiteRTLMError) -> Bool {
        // The runtime reports a full context only as text, without a dedicated case.
        let text = (failure.errorDescription ?? "").lowercased()
        return ["capacity", "exceed", "too long", "max_num_tokens", "maximum number of tokens"].contains { text.contains($0) }
    }

    /// Frees the engine's memory. An unfinished reply stops and reports that it was interrupted.
    func unload() {
        epoch += 1
        if let conversation { try? conversation.cancel() }
        engine = nil
        let failure: any Error = retired ? CancellationError() : memoryPressureError()
        for waiter in waiters { waiter.continuation.resume(throwing: failure) }
        waiters.removeAll()
    }

    /// A deleted model can never start another request. Wait for the last native
    /// load or reply to unwind before the owner removes its files.
    func retire() async {
        retired = true
        unload()
        if running {
            await withCheckedContinuation { onIdle = $0 }
        }
    }

    private func loaded(_ started: Int) async throws -> Engine {
        if let engine { return engine }
        try FileManager.default.createDirectory(at: cacheDirectory, withIntermediateDirectories: true)
        let fresh = Engine(engineConfig: try EngineConfig(
            modelPath: modelPath, backend: .cpu(), maxNumTokens: Self.contextTokens, cacheDir: cacheDirectory.path))
        do { try await fresh.initialize() } catch {
            throw DJError("\(name) couldn’t start on this iPhone. Close other apps and try again, or choose Apple Intelligence.")
        }
        // A release during the load must not leave a stray engine in memory.
        try current(started)
        engine = fresh
        return fresh
    }

    private func current(_ started: Int) throws {
        try Task.checkCancellation()
        guard epoch == started else { throw Released() }
    }

    private struct Released: Error {}

    private func translate(_ error: Error, started: Int) -> Error {
        if error is CancellationError || Task.isCancelled || retired { return CancellationError() }
        if error is Released || epoch != started { return memoryPressureError() }
        if error is DJError { return error }
        if let failure = error as? LiteRTLMError, Self.overflows(failure) { return DJContextOverflow() }
        // Never surface runtime messages: they can quote the prompt.
        return DJError("\(name) didn’t respond. Try again or use Search.")
    }

    private func memoryPressureError() -> DJError {
        DJError("\(name) stopped to free memory. Try again.")
    }

    // MARK: One reply at a time

    private func acquire() async throws {
        try Task.checkCancellation()
        guard !retired else { throw CancellationError() }
        guard running else {
            running = true
            return
        }
        let id = UUID()
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
                if Task.isCancelled {
                    continuation.resume(throwing: CancellationError())
                } else {
                    waiters.append((id, continuation))
                }
            }
        } onCancel: {
            Task { await self.abandon(id) }
        }
    }

    private func abandon(_ id: UUID) {
        guard let index = waiters.firstIndex(where: { $0.id == id }) else { return }
        waiters.remove(at: index).continuation.resume(throwing: CancellationError())
    }

    private func release() {
        if waiters.isEmpty {
            running = false
            onIdle?.resume()
            onIdle = nil
        } else {
            waiters.removeFirst().continuation.resume()
        }
    }
}
