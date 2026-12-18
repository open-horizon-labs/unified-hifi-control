import Foundation
import XCTest
@testable import HiPhiDJ

/// Plays back scripted replies and records every request a model would receive.
final class ScriptedGenerator: DJGenerator, @unchecked Sendable {
    struct Request {
        let instructions: String
        let prompt: String
        let schema: String?
    }

    private let lock = NSLock()
    private var replies: [Result<String, Error>]
    private var seen = [Request]()

    init(_ replies: [Result<String, Error>]) { self.replies = replies }
    convenience init(_ replies: String...) { self.init(replies.map { .success($0) }) }

    var requests: [Request] { lock.withLock { seen } }

    func generate(instructions: String, prompt: String, schema: String?) async throws -> String {
        let next: Result<String, Error>? = lock.withLock {
            seen.append(Request(instructions: instructions, prompt: prompt, schema: schema))
            return replies.isEmpty ? nil : replies.removeFirst()
        }
        guard let next else {
            XCTFail("Unexpected model request")
            throw DJError("No scripted reply")
        }
        return try next.get()
    }
}

@MainActor
final class OnDeviceModelTests: XCTestCase {
    private let room = DJRoom(id: "roon:den", name: "Den", provider: "roon", playing: true,
                              current: DJTrack(id: "now", title: "Bass", artist: "Old Favorite"),
                              volume: nil, canSearch: true, canQueue: true)

    private func direction(intent: String = "play", count: Int = 0, title: String = "", artist: String = "") -> String {
        #"{"intent":"\#(intent)","change":"replace","direction":"Rock","energy":"Lively","avoid":["EDM"],"count":\#(count),"title":"\#(title)","artist":"\#(artist)","searches":["The Fuses"]}"#
    }

    private func model(_ generator: ScriptedGenerator) -> LocalDJ {
        LocalDJ(source: .onDevice(name: "Gemma 4", generator: generator))
    }

    func testOnDeviceRequestUsesSchemasAndKeepsOnlyTitleAndArtistFromReplies() async throws {
        let generator = ScriptedGenerator(
            direction(),
            // Unconstrained output may wrap the object; invented identifiers have nowhere to go.
            "Here you go:\n```json\n{\"title\":\"Fire Escape\",\"artist\":\"The Fuses\",\"id\":\"roon:other|secret\",\"room\":\"office\"}\n```")
        let dj = model(generator)
        XCTAssertTrue(dj.isAvailable)
        XCTAssertEqual(dj.modelName, "Gemma 4")
        let plan = try await dj.plan("Queue some lively rock instead of EDM", previous: nil, room: room,
                                     history: [], preferences: "Loves Prince")
        XCTAssertEqual(plan.intent, .append)
        XCTAssertEqual(plan.recordings, [DJRecording(title: "Fire Escape", artist: "The Fuses")])
        XCTAssertEqual(plan.brief.exclusions, ["EDM"])
        let requests = generator.requests
        XCTAssertEqual(requests.count, 2)
        XCTAssertEqual(requests[0].schema, DJSchema.direction)
        XCTAssertEqual(requests[1].schema, DJSchema.choice)
        XCTAssertTrue(requests[0].instructions.contains(DJSchema.direction))
        XCTAssertTrue(requests[1].prompt.contains("Loves Prince"))
    }

    func testOnDeviceDirectionOutsideTheClosedSetOrUnreadableReplyNeverBecomesPlayback() async {
        for reply in [direction(intent: "clearQueue"), "Sure, I’ll put on some rock for you."] {
            let generator = ScriptedGenerator(reply)
            do {
                _ = try await model(generator).plan("Play some rock", previous: nil, room: room, history: [], preferences: "")
                XCTFail("A reply outside the schema must not produce a plan")
            } catch {
                XCTAssertTrue(error is DJError, "\(error)")
            }
            XCTAssertEqual(generator.requests.count, 1)
        }
    }

    func testEmptyFollowupsAreDroppedAndOverflowRetriesWithoutOptionalContext() async throws {
        let generator = ScriptedGenerator([
            .success(direction()),
            .failure(DJContextOverflow()),
            .success(#"{"title":"Fire Escape","artist":"The Fuses"}"#),
            .success(#"{"songs":[{"title":"","artist":"Nobody"},{"title":"Second","artist":"Band"}]}"#)
        ])
        let dj = model(generator)
        let plan = try await dj.plan("Play some lively rock", previous: nil, room: room, history: [],
                                     preferences: "Loves Prince")
        XCTAssertEqual(plan.recordings.map(\.title), ["Fire Escape"])
        let requests = generator.requests
        XCTAssertTrue(requests[1].prompt.contains("Loves Prince"))
        XCTAssertFalse(requests[2].prompt.contains("Loves Prince"))
        let more = try await dj.more(for: plan, room: room, history: [], excluding: [])
        XCTAssertEqual(more, [DJRecording(title: "Second", artist: "Band")])
        XCTAssertEqual(generator.requests.last?.schema, DJSchema.followups)
    }

    func testOverflowWithoutOptionalContextIsNotRetried() async {
        let generator = ScriptedGenerator([
            .success(direction()),
            .failure(DJContextOverflow()),
            .success(#"{"title":"Fire Escape","artist":"The Fuses"}"#)
        ])
        do {
            _ = try await model(generator).plan("Play some lively rock", previous: nil, room: room,
                                                history: [], preferences: "")
            XCTFail("An oversized prompt with no optional context should not be sent again")
        } catch {
            XCTAssertTrue(error is DJContextOverflow, "\(error)")
        }
        XCTAssertEqual(generator.requests.count, 2)
    }

    func testTrackQuestionIsPlainTextAndAnEmptyAnswerIsAnError() async throws {
        let generator = ScriptedGenerator("  It was recorded in 1971.\n", "   ")
        let dj = model(generator)
        let track = DJTrack(id: "private", title: "Bass", artist: "Old Favorite", album: "Live")
        let answer = try await dj.ask("When was this recorded?", about: track, facts: ["Released: 1971"])
        XCTAssertEqual(answer, "It was recorded in 1971.")
        let request = try XCTUnwrap(generator.requests.first)
        XCTAssertNil(request.schema)
        XCTAssertTrue(request.prompt.contains("Released: 1971"))
        XCTAssertFalse(request.prompt.contains("private"))
        do {
            _ = try await dj.ask("Who produced it?", about: track, facts: [])
            XCTFail("An empty reply isn’t an answer")
        } catch {
            XCTAssertTrue(error is DJError)
        }
    }

    func testUnavailableChoiceReportsItsReasonAndNeverFallsBackToAnotherProvider() async {
        let dj = LocalDJ(source: .unavailable(name: "Gemma 4", reason: "Download Gemma 4 to make requests."))
        XCTAssertFalse(dj.isAvailable)
        XCTAssertEqual(dj.modelName, "Gemma 4")
        XCTAssertEqual(dj.unavailableReason, "Download Gemma 4 to make requests.")
        do {
            _ = try await dj.plan("Play some rock", previous: nil, room: room, history: [], preferences: "")
            XCTFail("No provider may answer")
        } catch {
            XCTAssertEqual(error.localizedDescription, "Download Gemma 4 to make requests.")
        }
        do {
            _ = try await dj.ask("Who is this?", about: DJTrack(id: "", title: "A", artist: "B"), facts: [])
            XCTFail("No provider may answer")
        } catch {
            XCTAssertEqual(error.localizedDescription, "Download Gemma 4 to make requests.")
        }
    }

    // MARK: HQPlayer

    private func tools(profiles: [String] = ["Den", "Late night", "Late show"], canNext: Bool = false) throws -> HQPlayerTools {
        let status: [String: Any] = [
            "connected": true, "active_profile": "Den",
            "pipeline": ["state": "playing", "mode": "PCM", "rate": 44100, "filter": "short", "shaper": "none"],
            "options": [
                "mode": ["current": "PCM", "choices": ["PCM", "DSD"]],
                "samplerate": ["current": "192000", "choices": ["96000", "192000"]],
                "filter1x": ["current": "short", "choices": ["short", "long"]],
                "filterNx": ["current": "poly-sinc", "choices": ["poly-sinc", "sinc-M", "sinc-MGa"]],
                "shaper": ["current": "none", "choices": ["none", "TPDF"]],
                "junk_filter": ["current": "none", "choices": ["none", "low"]],
                "matrix_profile": ["current": "[Default]", "choices": ["[Default]"]],
                "convolution": false, "adaptive_volume": true, "repeat": "off", "random": false
            ]
        ]
        let room: [String: Any] = [
            "id": "hqplayer:desk", "name": "Desk", "provider": "hqplayer", "playing": true,
            "current": ["title": "Song", "id": "track", "artist": "Artist", "duration": 240],
            "volume": -20, "volumeMin": -60, "volumeMax": -3, "volumeStep": 0.5, "seekPosition": 4,
            "canSeek": true, "canReadQueue": false, "canSearch": false, "canQueue": false, "canSkip": canNext
        ]
        let data = try JSONSerialization.data(withJSONObject: ["status": status, "room": room, "muted": false,
                                                                "canNext": canNext, "canPrevious": false])
        return try HQPlayerTools(roomID: "roon:den", target: "hqplayer:desk",
                                 snapshot: JSONDecoder().decode(HQPlayerSnapshot.self, from: data), profiles: profiles)
    }

    private func decision(_ tool: String, choice: String? = nil, value: Double? = nil, advice: String? = nil,
                          extra: String = "") -> String {
        func field(_ text: String?) -> String { text.map { "\"\($0)\"" } ?? "null" }
        return #"{"tool":"\#(tool)","choice":\#(field(choice)),"value":\#(value.map { String($0) } ?? "null"),"advice":\#(field(advice))\#(extra)}"#
    }

    private func ask(_ reply: String, tools: HQPlayerTools) async throws -> HQPlayerAnswer {
        try await HQPlayerAssistant.ask("Change it", tools: tools,
                                        model: .onDevice(name: "Gemma 4", generator: ScriptedGenerator(reply)))
    }

    func testOnDeviceHQPlayerChoiceMustIdentifyExactlyOneListedNameAndStaysBoundToTheRoom() async throws {
        let player = try tools()
        do {
            _ = try await ask(decision("load_profile", choice: "late"), tools: player)
            XCTFail("Several matching profiles must not be narrowed to the first")
        } catch {
            XCTAssertTrue(error.localizedDescription.contains("2"), error.localizedDescription)
        }
        do {
            _ = try await ask(decision("load_profile", choice: "Bedroom"), tools: player)
            XCTFail("An invented profile must not become a proposal")
        } catch {
            XCTAssertTrue(error is DJError)
        }
        let load = try await ask(decision("load_profile", choice: "late n", extra: #","target":"hqplayer:other","room":"office""#),
                                 tools: player)
        let proposal = try XCTUnwrap(load.proposal)
        XCTAssertEqual(proposal.action, .load("Late night"))
        XCTAssertEqual(proposal.roomID, "roon:den")
        XCTAssertEqual(proposal.target, "hqplayer:desk")
        let filter = try await ask(decision("set_filterNx", choice: "sinc-mga"), tools: player)
        XCTAssertEqual(filter.proposal?.action, .set(.filterNx, "sinc-MGa"))
    }

    func testOnDeviceHQPlayerReadsAndAdviceNeverPropose() async throws {
        let player = try tools()
        let status = try await ask(decision("status", value: 3), tools: player)
        XCTAssertNil(status.proposal)
        XCTAssertTrue(status.text.contains("44100"))
        let advice = try await ask(decision("advice", advice: "Try poly-sinc for this recording."), tools: player)
        XCTAssertNil(advice.proposal)
        XCTAssertEqual(advice.text, "Try poly-sinc for this recording.")
        do {
            _ = try await ask(decision("volume_up"), tools: player)
            XCTFail("A value control needs an amount")
        } catch { XCTAssertTrue(error is DJError) }
        do {
            _ = try await ask(decision("next"), tools: player)
            XCTFail("A control the player doesn’t offer must not be proposed")
        } catch { XCTAssertTrue(error is DJError) }
    }

    func testOnDeviceHQPlayerSchemaOffersOnlyTheCurrentPlayersTools() throws {
        let schema = try HQPlayerAssistant.decisionSchema(tools(canNext: false))
        XCTAssertTrue(schema.contains("\"load_profile\""))
        XCTAssertTrue(schema.contains("\"advice\""))
        XCTAssertFalse(schema.contains("\"next\""))
        XCTAssertTrue(try HQPlayerAssistant.decisionSchema(tools(canNext: true)).contains("\"next\""))
        XCTAssertFalse(try HQPlayerAssistant.decisionSchema(tools(profiles: [])).contains("\"load_profile\""))
        XCTAssertNoThrow(try JSONSerialization.jsonObject(with: Data(schema.utf8)))
    }

    func testSchemasAreValidJSON() throws {
        for schema in [DJSchema.direction, DJSchema.library, DJSchema.choice, DJSchema.followups] {
            XCTAssertNoThrow(try JSONSerialization.jsonObject(with: Data(schema.utf8)), schema)
        }
    }
}
