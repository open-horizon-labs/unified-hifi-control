import Foundation
import HiPhiDJ
import Testing
@testable import AppleMusicIOSCompanionHostFeature

/// Runs the real downloaded Gemma through LiteRT-LM. Skipped unless
/// HIPHI_GEMMA_MODEL names a verified gemma-4-E2B-it.litertlm file
/// (pass it to the simulator as TEST_RUNNER_HIPHI_GEMMA_MODEL).
private let gemmaPath = ProcessInfo.processInfo.environment["HIPHI_GEMMA_MODEL"]

@Suite(.enabled(if: gemmaPath != nil, "Set HIPHI_GEMMA_MODEL to a downloaded gemma-4-E2B-it.litertlm"), .serialized)
@MainActor
struct GemmaGenerationTests {
    private func generator() -> GemmaGenerator {
        GemmaGenerator(model: URL(fileURLWithPath: gemmaPath ?? ""),
                       cache: FileManager.default.temporaryDirectory.appendingPathComponent("GemmaGenerationTests"),
                       name: GemmaRelease.name)
    }

    @Test func realGemmaPlansARequestWithConstrainedJSONAndAnswersAQuestion() async throws {
        let gemma = generator()
        let dj = LocalDJ(source: .onDevice(name: GemmaRelease.name, generator: gemma))
        let room = DJRoom(id: "roon:den", name: "Den", provider: "roon", playing: false, current: nil,
                          volume: nil, canSearch: true, canQueue: true)
        let plan = try await dj.plan("Play some lively rock instead of EDM", previous: nil, room: room,
                                     history: [], preferences: "")
        #expect(plan.intent == .play)
        #expect(!plan.recordings.isEmpty)
        #expect(plan.recordings.allSatisfy { !$0.title.isEmpty && !$0.artist.isEmpty })
        // Fails if the runtime refused the JSON Schema constraint and the generator fell back.
        #expect(await gemma.constrainedDecoding)

        let track = DJTrack(id: "test", title: "Kind of Blue", artist: "Miles Davis", album: "Kind of Blue")
        let answer = try await dj.ask("Which instrument does this artist play?", about: track, facts: [])
        #expect(!answer.isEmpty)
        await gemma.unload()
    }

    @Test func realGemmaReturnsAReviewableHQPlayerDecision() async throws {
        let status: [String: Any] = [
            "connected": true, "active_profile": "Den",
            "pipeline": ["state": "playing", "mode": "PCM", "rate": 44100, "filter": "poly-sinc", "shaper": "none"],
            "options": [
                "mode": ["current": "PCM", "choices": ["PCM", "DSD"]],
                "samplerate": ["current": "192000", "choices": ["96000", "192000"]],
                "filter1x": ["current": "poly-sinc", "choices": ["poly-sinc", "sinc-M"]],
                "filterNx": ["current": "poly-sinc", "choices": ["poly-sinc", "sinc-M"]],
                "shaper": ["current": "none", "choices": ["none", "TPDF"]],
                "junk_filter": ["current": "none", "choices": ["none"]],
                "matrix_profile": ["current": "[Default]", "choices": ["[Default]"]],
                "convolution": false, "adaptive_volume": false, "repeat": "off", "random": false
            ]
        ]
        let room: [String: Any] = [
            "id": "hqplayer:desk", "name": "Desk", "provider": "hqplayer", "playing": true,
            "current": ["title": "Song", "id": "track", "artist": "Artist", "duration": 240],
            "volume": -20, "volumeMin": -60, "volumeMax": -3, "volumeStep": 0.5, "seekPosition": 4,
            "canSeek": true, "canReadQueue": false, "canSearch": false, "canQueue": false, "canSkip": false
        ]
        let data = try JSONSerialization.data(withJSONObject: ["status": status, "room": room, "muted": false,
                                                                "canNext": false, "canPrevious": false])
        let tools = try HQPlayerTools(roomID: "roon:den", target: "hqplayer:desk",
                                      snapshot: JSONDecoder().decode(HQPlayerSnapshot.self, from: data), profiles: [])
        let gemma = generator()
        let answer = try await HQPlayerAssistant.ask("Switch the oversampling filter to sinc-M", tools: tools,
                                                     model: .onDevice(name: GemmaRelease.name, generator: gemma))
        let proposal = try #require(answer.proposal)
        #expect(proposal.action == .set(.filterNx, "sinc-M") || proposal.action == .set(.filter1x, "sinc-M"))
        #expect(proposal.target == "hqplayer:desk")
        #expect(await gemma.constrainedDecoding)
        await gemma.unload()
    }
}
