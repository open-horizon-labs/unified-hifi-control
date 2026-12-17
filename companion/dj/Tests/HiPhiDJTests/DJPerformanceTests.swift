import XCTest
@testable import HiPhiDJ

@MainActor
final class DJPerformanceTests: XCTestCase {
    private let rock = DJRecording(title: "Lonely Boy", artist: "The Black Keys")
    private let cue = "Something more lively than this edm stuff. Rock maybe"

    func testOpenerPrecedesFollowupsAndReturnsToSameBriefAfterAdvancing() async {
        let player = PerformanceRig()
        let set = DJPerformance(director: player)
        await set.request(cue, in: player.room, history: [], preferences: "EDM", player: player).value
        XCTAssertEqual(player.log, ["play Lonely Boy", "choose more", "queue Tick Tick Boom"])
        XCTAssertEqual(set.direction, "Energetic rock")
        XCTAssertEqual(set.next?.title, "Tick Tick Boom")
        player.current = player.queue.removeFirst()
        set.observe(player.room, history: [], player: player)?.cancel()
        await set.observe(player.room, history: [], player: player, force: true)?.value
        XCTAssertEqual(player.queue.first?.title, "Have Love Will Travel")
        XCTAssertEqual(player.log.filter { $0.hasPrefix("play ") }.count, 1)
        player.queue.append(player.foreign)
        await set.observe(player.room, history: [], player: player, force: true)?.value
        XCTAssertFalse(set.active)
        XCTAssertEqual(player.queue.last?.artist, "Guest")
    }

    func testCorrectionReplacesOnlyOurOwnSetAndNoMusicForQuestionsOrPreviews() async {
        let player = PerformanceRig()
        let set = DJPerformance(director: player)
        player.queue = [player.foreign]
        await set.request(cue, in: player.room, history: [], preferences: "", player: player).value
        XCTAssertTrue(player.log.isEmpty)
        XCTAssertNotNil(set.confirmation)
        await set.accept()?.value
        XCTAssertEqual(player.current.title, rock.title)
        let before = player.log
        await set.request("Who produced this?", in: player.room, history: [], preferences: "", player: player).value
        XCTAssertEqual(set.notice, "A recording credit")
        XCTAssertEqual(player.log, before)
        await set.request("Show me something quieter", in: player.room, history: [], preferences: "", player: player).value
        XCTAssertEqual(set.preview.first?.title, "Blue")
        XCTAssertEqual(player.log, before)
        await set.request("Actually, more bluesy.", in: player.room, history: [], preferences: "", player: player).value
        XCTAssertNil(set.confirmation)
        XCTAssertEqual(player.receivedBrief, "Energetic rock")
        XCTAssertEqual(player.current.title, "Blue")
        XCTAssertEqual(player.queue.count, 0)
    }

    func testAfterThisRespectsCurrentRecordingAndExactCountThenStopsProgramming() async {
        let player = PerformanceRig()
        let anchor = player.current
        let model = LocalDJ(direct: { _ in DJChange(direction: "Rock", count: 2) }, suggest: { _, first in
            first ? [DJRecording(title: "Lonely Boy", artist: "The Black Keys")] :
                    [DJRecording(title: "Tick Tick Boom", artist: "The Hives"),
                     DJRecording(title: "Have Love Will Travel", artist: "The Sonics")]
        })
        player.catalog = [
            DJTrack(id: "bad", title: "Lonely Boy", artist: "The Black Keys", kind: "album"),
            DJTrack(id: "right", title: "Lonely Boy", artist: "The Black Keys", kind: "track"),
            DJTrack(id: "follow", title: "Tick Tick Boom", artist: "The Hives", kind: "track"),
            DJTrack(id: "over", title: "Have Love Will Travel", artist: "The Sonics", kind: "track")
        ]
        let set = DJPerformance(model: model)
        await set.request("After this, two rock songs", in: player.room, history: [], preferences: "", player: player).value
        XCTAssertEqual(player.current, anchor)
        XCTAssertEqual(player.queue.map(\.id), ["right", "follow"])
        XCTAssertFalse(set.active)
        player.current = player.queue.removeLast()
        player.queue.removeAll()
        await set.observe(player.room, history: [], player: player, force: true)?.value
        XCTAssertEqual(player.log, ["queue Lonely Boy", "queue Tick Tick Boom"])
    }

    func testUnresolvableTrackNeverSubstitutesFirstSearchHitOrRepeatsWrite() async {
        let player = PerformanceRig()
        let set = DJPerformance(director: player)
        player.unavailable = true
        await set.request(cue, in: player.room, history: [], preferences: "", player: player).value
        XCTAssertFalse(set.active)
        XCTAssertFalse(player.log.contains(where: { $0.hasPrefix("play ") || $0.hasPrefix("queue ") }))
        XCTAssertNotNil(set.notice)
    }

    func testCancelledSlowSearchCannotTurnIntoPlaybackAfterNewTurn() async {
        let player = PerformanceRig()
        let set = DJPerformance(director: player)
        let started = expectation(description: "Slow search in progress")
        player.startSearch = { started.fulfill() }
        let obsolete = set.request(cue, in: player.room, history: [], preferences: "", player: player)
        await fulfillment(of: [started], timeout: 2)
        player.startSearch = nil
        let correction = set.request("Actually, more bluesy.", in: player.room, history: [], preferences: "", player: player)
        player.searchContinuation?.resume()
        await obsolete.value
        await correction.value
        XCTAssertEqual(player.log, ["play Blue"])
    }
}

@MainActor private final class PerformanceRig: DJSetPlayer, DJDirecting {
    let foreign = DJTrack(id: "guest", title: "Other", artist: "Guest")
    var current = DJTrack(id: "", title: "Bromley", artist: "Joy Orbison / Overmono")
    var queue = [DJTrack]()
    var log = [String]()
    var startSearch: (() -> Void)?
    var searchContinuation: CheckedContinuation<Void, Never>?
    var receivedBrief: String?
    var unavailable = false
    var catalog: [DJTrack] = []
    var room: DJRoom {
        DJRoom(id: "roon:den", name: "Den", provider: "roon", playing: true, current: current,
               volume: nil, canReadQueue: true, canSearch: true, canQueue: true)
    }
    func rooms() async throws -> [DJRoom] { [room] }
    func upcoming(in room: DJRoom) async throws -> [DJTrack]? { queue }
    func play(_ track: DJTrack, in room: DJRoom, enqueue: Bool) async throws {
        log.append((enqueue ? "queue " : "play ") + track.title)
        if enqueue { queue.append(track) } else { current = track; queue = [] }
    }
    func control(_ action: DJAction, in room: DJRoom) async throws { XCTFail() }
    func search(_ query: String, in room: DJRoom) async throws -> [DJTrack] { catalog }
    func plan(_ request: String, previous: DJBrief?, room: DJRoom, history: [DJEvent], preferences: String) async throws -> DJPlan {
        receivedBrief = previous?.summary
        let blues = request.hasPrefix("Actually") || request.hasPrefix("Show me")
        let track = blues ? DJRecording(title: "Blue", artist: "Joni Mitchell") : DJRecording(title: "Lonely Boy", artist: "The Black Keys")
        return DJPlan(brief: DJBrief(summary: blues ? "Blues" : "Energetic rock"),
                      intent: request.contains("?") ? .question : request.hasPrefix("Show me") ? .preview : .play,
                      recordings: [track], continuous: !blues, count: blues ? 1 : nil)
    }
    func resolve(_ recording: DJRecording, for plan: DJPlan, room: DJRoom, history: [DJEvent], player: any DJPlayer) async throws -> DJTrack? {
        if let startSearch { await withCheckedContinuation { searchContinuation = $0; startSearch() } }
        if unavailable { return nil }
        return DJTrack(id: recording.title, title: recording.title, artist: recording.artist)
    }
    func more(for plan: DJPlan, room: DJRoom, history: [DJEvent], excluding: [DJTrack]) async throws -> [DJRecording] {
        log.append("choose more")
        return current.title == "Lonely Boy" ? [DJRecording(title: "Tick Tick Boom", artist: "The Hives")] : [DJRecording(title: "Have Love Will Travel", artist: "The Sonics")]
    }
    func ask(_ question: String, about track: DJTrack, facts: [String]) async throws -> String { "A recording credit" }
}
