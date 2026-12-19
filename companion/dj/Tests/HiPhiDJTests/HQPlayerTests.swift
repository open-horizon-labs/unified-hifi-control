import Foundation
import XCTest
@testable import HiPhiDJ

final class HQPlayerTests: XCTestCase {
    private func snapshot(filters: [String] = ["poly-sinc", "sinc-M"], hasOptions: Bool = true,
                          connected: Bool = true, volume: Double? = -23.5, duration: Double? = 240,
                          seek: Bool = true, skip: Bool = true, target: String = "hqplayer:desk",
                          artworkKey: String = "first-cover", position: Double = 4) throws -> HQPlayerSnapshot {
        let options: [String: Any] = [
            "mode": ["current": "DSD", "choices": ["PCM", "DSD"]],
            "samplerate": ["current": "192000", "choices": ["96000", "192000"]],
            "filter1x": ["current": "short", "choices": ["short", "long"]],
            "filterNx": ["current": "poly-sinc", "choices": filters],
            "shaper": ["current": "none", "choices": ["none", "TPDF"]],
            "junk_filter": ["current": "none", "choices": ["none", "low"]],
            "matrix_profile": ["current": "[Default]", "choices": ["[Default]", "Crossfeed"]],
            "convolution": false, "adaptive_volume": true, "repeat": "off", "random": false
        ]
        var status: [String: Any] = ["connected": connected, "host": "private.lan", "active_profile": "Den"]
        if hasOptions {
            status["pipeline"] = ["state": "playing", "mode": "PCM", "rate": 44100, "filter": "short", "shaper": "none"]
            status["options"] = options
        } else {
            status["options_unavailable_reason"] = "private diagnostic"
        }
        var room: [String: Any] = [
            "id": target, "name": "Private room", "provider": "hqplayer", "playing": true,
            "current": ["title": "Private song", "id": "track-secret", "artist": "Artist",
                        "duration": duration as Any, "artworkKey": artworkKey],
            "volumeMin": -60, "volumeMax": -3, "volumeStep": 0.5, "seekPosition": position,
            "canSeek": seek, "canReadQueue": false, "canSearch": false, "canQueue": false, "canSkip": skip
        ]
        room["volume"] = volume
        let data = try JSONSerialization.data(withJSONObject: ["status": status, "room": room, "muted": false,
                                                                "canNext": skip, "canPrevious": false])
        return try JSONDecoder().decode(HQPlayerSnapshot.self, from: data)
    }

    private func tools(_ snapshot: HQPlayerSnapshot, room: String = "roon:den", target: String = "hqplayer:desk",
                       profiles: [String] = ["Den", "Late night"]) throws -> HQPlayerTools {
        try HQPlayerTools(roomID: room, target: target, snapshot: snapshot, profiles: profiles)
    }

    func testWireReadbackKeepsRunningPipelineDistinctFromOptionsAndHandlesPartialStatus() throws {
        let full = try snapshot()
        XCTAssertEqual(full.status.pipeline?.mode, "PCM")
        XCTAssertEqual(full.status.activeProfile, "Den")
        XCTAssertEqual(full.status.options?[.mode].current, "DSD")
        XCTAssertEqual(full.status.options?[.filterNx].choices, ["poly-sinc", "sinc-M"])
        XCTAssertEqual(full.status.options?[.adaptiveVolume].current, "true")
        XCTAssertEqual(full.room.volume, -23.5)
        XCTAssertEqual(full.muted, false)
        let limited = try tools(snapshot(hasOptions: false))
        XCTAssertEqual(limited.snapshot.status.optionsUnavailableReason, "private diagnostic")
        XCTAssertThrowsError(try limited.propose(.set(.random, "true")))
        XCTAssertEqual(try limited.propose(.control(.pause, nil)).action, .control(.pause, nil))
        XCTAssertThrowsError(try tools(snapshot(connected: false)).propose(.control(.play, nil)))
    }

    func testHandoffToAnotherModelSharesChoicesWithoutRoutingAndRejectsForeignReplies() throws {
        let player = try tools(snapshot())
        let handoff = HQPlayerHandoff()
        let message = try handoff.prompt(tools: player)
        for word in ["sinc-M", "set_filterNx", "Late night", "volume_set", "load_profile", "pause", "seek"] {
            XCTAssertTrue(message.contains(word), word)
        }
        for secret in ["private.lan", "roon:den", "hqplayer:desk", "Private song", "track-secret", "Private room"] {
            XCTAssertFalse(message.contains(secret), secret)
        }
        let response = #"{"request":"\#(handoff.id)","tool":"set_filterNx","choice":"sinc-M"}"#
        let reply = try handoff.review(response, tools: player)
        XCTAssertEqual(reply.proposal?.action, .set(.filterNx, "sinc-M"))
        XCTAssertThrowsError(try HQPlayerHandoff().review(response, tools: player))
        XCTAssertThrowsError(try handoff.review(response, tools: tools(snapshot(filters: ["short"]))))
        XCTAssertThrowsError(try handoff.review(#"{"request":"\#(handoff.id)","tool":"pause","target":"other"}"#, tools: player))
    }

    func testPlannerReadsAndSelectsOnlyAdvertisedExactChoices() throws {
        let tools = try tools(snapshot())
        let calls: [(HQPlayerSetting, String)] = [
            (.mode, "PCM"), (.samplerate, "96000"), (.filter1x, "long"), (.filterNx, "sinc-M"),
            (.shaper, "TPDF"), (.junkFilter, "low"), (.matrixProfile, "Crossfeed"),
            (.convolution, "true"), (.adaptiveVolume, "false"), (.repeatMode, "all"), (.random, "true")
        ]
        for (setting, value) in calls {
            guard case .options(let options) = try tools.dispatch(.init(.options(setting))),
                  case .proposal(let change) = try tools.dispatch(.init(.set(setting), choice: value)) else {
                return XCTFail("Expected choices and a proposal for \(setting)")
            }
            XCTAssertTrue(options.choices.contains(value))
            XCTAssertEqual(try tools.validate(change), .set(setting, value))
        }
        XCTAssertThrowsError(try tools.propose(.set(.filterNx, "long")))
        XCTAssertThrowsError(try tools.propose(.set(.random, "on")))
        XCTAssertThrowsError(try tools.propose(.set(.repeatMode, "unknown")))
        XCTAssertThrowsError(try tools.propose(.load("late night")))
        XCTAssertThrowsError(try tools.dispatch(.init(.load, choice: "Late night", value: 2)))
        XCTAssertThrowsError(try tools.dispatch(.init(.status, choice: "Late night")))
        let load = try JSONDecoder().decode(HQPlayerCall.self, from: Data(#"{"tool":"load_profile","choice":"Late night"}"#.utf8))
        guard case .proposal(let proposal) = try tools.dispatch(load) else { return XCTFail("Expected profile proposal") }
        XCTAssertEqual(proposal.action, .load("Late night"))
    }

    func testChoiceUsesTheExactWireSpellingRatherThanASwiftEquivalentString() throws {
        // The Rust player compares UTF-8 names, while Swift String equality normalizes them.
        let player = try tools(snapshot(filters: ["\u{00c9}cho"]), profiles: ["\u{00c9}tude"])
        XCTAssertThrowsError(try player.propose(.load("E\u{0301}tude")))
        XCTAssertThrowsError(try player.propose(.set(.filterNx, "E\u{0301}cho")))
        let match = try XCTUnwrap(player.lookup(tool: "load_profile", matching: "E\u{0301}tude").choice)
        XCTAssertTrue(match.utf8.elementsEqual("\u{00c9}tude".utf8))
        XCTAssertEqual(try player.propose(.load(match)).action, .load("\u{00c9}tude"))
    }

    func testAProposalCannotFollowAChangedPairingOrStaleOptions() throws {
        let source = try tools(snapshot())
        let change = try source.propose(.set(.filterNx, "sinc-M"))
        let load = try source.propose(.load("Late night"))
        XCTAssertThrowsError(try tools(snapshot(), target: "hqplayer:other"))
        XCTAssertThrowsError(try tools(snapshot(), room: "hqplayer:other"))
        XCTAssertThrowsError(try tools(snapshot(target: "roon:other"), target: "roon:other"))
        XCTAssertThrowsError(try tools(snapshot(), room: "lms:kitchen").validate(change))
        XCTAssertThrowsError(try tools(snapshot(target: "hqplayer:new"), target: "hqplayer:new").validate(change))
        XCTAssertThrowsError(try tools(snapshot(filters: ["short"])).validate(change))
        XCTAssertThrowsError(try tools(snapshot(), profiles: ["Den"]).validate(load))
        let direct = try tools(snapshot(), room: "hqplayer:desk")
        XCTAssertEqual(try direct.propose(.control(.stop, nil)).target, "hqplayer:desk")
    }

    func testReviewedSeekCannotFollowAnotherEditionWithTheSameTitleAndDuration() throws {
        let source = try tools(snapshot())
        let handoff = HQPlayerHandoff()
        let reply = #"{"request":"\#(handoff.id)","tool":"seek","value":60}"#
        let proposal = try XCTUnwrap(handoff.review(reply, tools: source).proposal)
        let laterPosition = try tools(snapshot(position: 12))
        XCTAssertEqual(try laterPosition.validate(proposal), .control(.seek, 60))

        let anotherEdition = try tools(snapshot(artworkKey: "second-cover"))
        XCTAssertThrowsError(try anotherEdition.validate(proposal))
        let longerEdition = try tools(snapshot(duration: 250))
        XCTAssertThrowsError(try longerEdition.validate(proposal))
        XCTAssertEqual(try anotherEdition.validate(source.propose(.control(.pause, nil))), .control(.pause, nil))
    }

    func testTransportLimitsUseTheDirectPlayerAndRejectInvalidArgumentsRatherThanClamping() throws {
        let player = try tools(snapshot())
        for action: HQPlayerAction in [.control(.play, nil), .control(.pause, nil), .control(.stop, nil),
                                       .control(.playPause, nil), .control(.next, nil), .control(.mute, nil),
                                       .control(.volumeSet, -23.5), .control(.volumeUp, 20.5),
                                       .control(.volumeDown, 36.5), .control(.seek, 240)] {
            XCTAssertEqual(try player.propose(action).action, action)
        }
        for action: HQPlayerAction in [.control(.play, 1), .control(.mute, 0), .control(.volumeUp, nil),
                                       .control(.volumeUp, 21), .control(.volumeDown, 37), .control(.volumeUp, 0),
                                       .control(.volumeDown, -1), .control(.volumeSet, .nan), .control(.volumeSet, 0),
                                       .control(.volumeSet, -61), .control(.seek, .infinity), .control(.seek, -1), .control(.seek, 241)] {
            XCTAssertThrowsError(try player.propose(action), "\(action)")
        }
        XCTAssertThrowsError(try tools(snapshot(volume: nil)).propose(.control(.mute, nil)))
        XCTAssertThrowsError(try tools(snapshot(seek: false)).propose(.control(.seek, 1)))
        XCTAssertThrowsError(try tools(snapshot(skip: false)).propose(.control(.next, nil)))
        XCTAssertThrowsError(try player.propose(.control(.previous, nil)), "No previous item at the start of the queue.")
        XCTAssertFalse(player.catalog.contains { $0.tool == .control(.previous) })
        XCTAssertThrowsError(try tools(snapshot(duration: nil)).propose(.control(.seek, 1)))
        let raise = try player.propose(.control(.volumeUp, 5))
        XCTAssertThrowsError(try tools(snapshot(volume: -4)).validate(raise))
    }

    func testCatalogOnlyOffersFeasibleChangesAndCanResolveANameAtTheEndOfALongList() throws {
        let names = (0...3000).map { "Room \($0)" }
        let player = try tools(snapshot(volume: -3, seek: false), profiles: names)
        XCTAssertFalse(player.catalog.contains { $0.tool == .control(.volumeUp) || $0.tool == .control(.seek) })
        let spec = try XCTUnwrap(player.catalog.first { $0.tool == .control(.volumeDown) })
        guard case .value(let units, let low, let high, let step) = spec.parameter else {
            return XCTFail("Expected relative volume limits")
        }
        XCTAssertEqual(units, "dB delta")
        XCTAssertEqual(low, 0.5)
        XCTAssertEqual(high, 57)
        XCTAssertEqual(step, 0.5)
        let match = try player.lookup(tool: "load_profile", matching: "room 3000")
        XCTAssertEqual(match.choice, "Room 3000")
        let broad = try player.lookup(tool: "load_profile", matching: "Room")
        XCTAssertNil(broad.choice)
        XCTAssertEqual(broad.matches, names.count)
        XCTAssertThrowsError(try player.lookup(tool: "set_volume", matching: "10"))
        XCTAssertThrowsError(try JSONDecoder().decode(HQPlayerCall.self, from: Data(#"{"tool":"play","target":"hqplayer:other"}"#.utf8)))
    }

    func testPlannerInputIsScopedAndLongListsStayQueryableWithoutBeingPutIntoThePrompt() throws {
        let longList = (0...3000).map { "filter-\($0)" }
        let player = try tools(snapshot(filters: longList), profiles: ["Den"] + longList)
        let prompt = try player.prompt("Tell me about the current filter")
        XCTAssertTrue(prompt.contains("poly-sinc"))
        XCTAssertTrue(prompt.contains("44100"))
        XCTAssertTrue(prompt.contains("-23.5"))
        for privateField in ["private.lan", "roon:den", "hqplayer:desk", "Private song", "track-secret", "Private room", "filter-3000"] {
            XCTAssertFalse(prompt.contains(privateField))
        }
        XCTAssertFalse(try tools(snapshot(hasOptions: false)).prompt("Status").contains("private diagnostic"))
        let answer = try player.answer(.init(.set(.filterNx), choice: "filter-3000"))
        XCTAssertEqual(answer.proposal?.action, .set(.filterNx, "filter-3000"))
        XCTAssertThrowsError(try player.answer(.init(.set(.filterNx), choice: "filter-3001")))
        let profiles = try player.answer(.init(.profiles))
        XCTAssertNil(profiles.proposal)
        XCTAssertTrue(profiles.text.contains("filter-3000"))
        let status = try player.answer(.init(.status))
        XCTAssertNil(status.proposal)
        XCTAssertTrue(status.text.contains("44100"))
    }
}
