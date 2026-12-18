import Foundation
import XCTest
@testable import HiPhiDJ

@MainActor
final class DJDirectorTests: XCTestCase {
    private let opener = DJRecording(title: "Fire Escape", artist: "The Fuses")
    private let now = DJTrack(id: "private-id", title: "Bass", artist: "Old Favorite", genre: "EDM")

    private func room(_ current: DJTrack? = nil) -> DJRoom {
        DJRoom(id: "den", name: "Private Room", provider: "roon", playing: current != nil,
               current: current, volume: nil, canSearch: true, canQueue: true)
    }

    private func event(_ track: DJTrack, _ vote: DJFeedback? = nil, room: String = "den", time: Int = 0) -> DJEvent {
        DJEvent(date: Date(timeIntervalSince1970: Double(time)), roomID: room, track: track,
                feedback: vote, observedSeconds: 120)
    }

    func testCorrectionKeepsEnergyAndExclusionsAndStopsUsingRejectedContext() async throws {
        let old = DJBrief(summary: "Club music", exclusions: ["Disco"])
        let loved = DJTrack(id: "favorite", title: "Intro", artist: "Great Band", genre: "Garage Rock")
        let history = [event(now, .like), event(loved, .like),
                       event(DJTrack(id: "z", title: "Back", artist: "Other Room", genre: "Rock"), .like, room: "office"),
                       event(DJTrack(id: "n", title: "Back", artist: "Disliked Artist", genre: "Rock"), .dislike)]
        var changes = [DJChange(direction: "Rock", energy: "Lively"),
                       DJChange(change: .adjust, direction: "more bluesy"),
                       DJChange(change: .adjust, energy: "Slow")]
        var inputs = [String]()
        let dj = LocalDJ(direct: { prompt in
            XCTAssertFalse(prompt.contains("Great Band"))
            return changes.removeFirst()
        }, suggest: { prompt, _ in
            inputs.append(prompt)
            return [self.opener]
        })
        let plan = try await dj.plan("Something more lively than this edm stuff. Rock maybe", previous: old,
                                     room: room(now), history: history, preferences: "Old Favorite plays EDM")
        XCTAssertEqual(plan.intent, .play)
        XCTAssertTrue(plan.continuous)
        XCTAssertNil(plan.count)
        XCTAssertEqual(plan.recordings, [opener])
        XCTAssertEqual(Set(plan.brief.exclusions.map { $0.lowercased() }), ["edm", "disco"])
        XCTAssertTrue(inputs[0].contains("Great Band"))
        for text in ["Club music", "Old Favorite", "Other Room", "Disliked Artist", "private-id", "Private Room"] {
            XCTAssertFalse(inputs[0].contains(text), text)
        }
        let blues = try await dj.plan("Actually, more bluesy", previous: plan.brief, room: room(), history: [], preferences: "")
        let slower = try await dj.plan("Slow it down", previous: blues.brief, room: room(), history: [], preferences: "")
        XCTAssertTrue(blues.brief.summary.contains("Lively"))
        XCTAssertTrue(slower.brief.summary.contains("Rock"))
        XCTAssertTrue(slower.brief.summary.contains("bluesy"))
        XCTAssertTrue(slower.brief.summary.contains("Slow"))
        XCTAssertFalse(slower.brief.summary.contains("Lively"))
        XCTAssertEqual(slower.brief.exclusions, plan.brief.exclusions)
        XCTAssertEqual(try JSONDecoder().decode(DJBrief.self, from: JSONEncoder().encode(slower.brief)), slower.brief)
    }

    func testMisclassifiedQuestionsAndSuggestionsCannotAuthorizePlayback() async throws {
        let dj = LocalDJ(direct: { _ in DJChange(intent: .play, direction: "Soul") },
                         suggest: { _, _ in [self.opener] })
        for (request, expected) in [("Who produced this? Don't change the music.", DJIntent.question),
                                    ("Who is this", .question), ("Show me what you'd play", .preview),
                                    ("Preview: After this, play soul", .preview),
                                    ("What would you play after this?", .preview),
                                    ("Please suggest some songs", .preview),
                                    ("Don’t play anything, just show me", .preview)] {
            let plan = try await dj.plan(request, previous: nil, room: room(now), history: [], preferences: "")
            XCTAssertEqual(plan.intent, expected, request)
            if expected == .question { XCTAssertTrue(plan.recordings.isEmpty) }
        }
    }

    func testPresetsDoNotAskTheModelWhetherToPlay() async throws {
        let dj = LocalDJ(direct: { _ in XCTFail("Unexpected interpretation"); return DJChange(intent: .question) },
                         suggest: { _, _ in [self.opener] })
        for cue in ["Not this", "Surprise me"] {
            let plan = try await dj.plan(cue, previous: nil, room: room(now), history: [], preferences: "")
            XCTAssertEqual(plan.intent, .play)
            XCTAssertEqual(plan.recordings, [opener])
        }
    }

    func testSteeringAndFiniteRunDoNotRequireGeneratingTheSetUpFront() async throws {
        var calls = [Bool]()
        let other = DJRecording(title: "B", artist: "Another")
        let dj = LocalDJ(direct: { _ in DJChange(direction: "Rock", count: 3) }, suggest: { _, first in
            calls.append(first)
            return first ? [self.opener] : [self.opener, other, other]
        })
        let plan = try await dj.plan("After this, more like this for three songs", previous: nil,
                                     room: room(now), history: [], preferences: "")
        XCTAssertEqual(plan.intent, .afterCurrent)
        XCTAssertEqual(plan.brief.anchor, DJRecording(title: now.title, artist: now.artist))
        XCTAssertEqual(plan.count, 3)
        XCTAssertFalse(plan.continuous)
        XCTAssertEqual(calls, [true])
        let chosen = DJTrack(id: "one", title: opener.title, artist: opener.artist)
        let batch = try await dj.more(for: plan, room: room(now), history: [], excluding: [chosen])
        XCTAssertEqual(batch, [other])
        XCTAssertEqual(calls, [true, false])
        let surprise = try await dj.plan("Surprise me", previous: plan.brief, room: room(now), history: [], preferences: "")
        XCTAssertNil(surprise.brief.anchor)
        XCTAssertTrue(surprise.brief.discovery)
        let rejected = try await dj.plan("Not this", previous: plan.brief, room: room(now), history: [], preferences: "")
        XCTAssertNil(rejected.brief.anchor)
        XCTAssertEqual(rejected.intent, .play)
    }

    func testRecordingResolutionRequiresExactArtistEditionAndPlayableTrack() async throws {
        let player = SearchPlayer()
        let plan = DJPlan(brief: DJBrief(summary: "Rock"), intent: .play, recordings: [opener])
        let dj = LocalDJ()
        player.results = [DJTrack(id: "1", title: opener.title, artist: "The Fuses Tribute"),
                          DJTrack(id: "2", title: opener.title + " (Live)", artist: opener.artist),
                          DJTrack(id: "3", title: opener.title, artist: opener.artist, kind: "album"),
                          DJTrack(id: "4", title: opener.title, artist: opener.artist, album: "Live at Home"),
                          DJTrack(id: " ", title: opener.title, artist: opener.artist)]
        let none = try await dj.resolve(opener, for: plan, room: room(), history: [], player: player)
        XCTAssertNil(none)
        let right = DJTrack(id: "real", title: "FIRE ESCAPE", artist: "The Fúses", kind: "track")
        player.results.append(right)
        let hit = try await dj.resolve(opener, for: plan, room: room(), history: [], player: player)
        XCTAssertEqual(hit, right)
    }

    func testExpandedGenreMetadataVetoesDirectlyConflictingSearchHit() async throws {
        let player = SearchPlayer()
        player.results = [DJTrack(id: "wrong", title: opener.title, artist: opener.artist, genre: "Electronic Dance Music")]
        let plan = DJPlan(brief: DJBrief(summary: "Rock", exclusions: ["EDM"]), intent: .play, recordings: [opener])
        let pick = try await LocalDJ().resolve(opener, for: plan, room: room(), history: [], player: player)
        XCTAssertNil(pick)
    }

    func testExplicitCountOutranksModelOpenEndedDefault() async throws {
        let dj = LocalDJ(direct: { _ in DJChange(direction: "Rock") }, suggest: { _, _ in [self.opener] })
        let plan = try await dj.plan("Play 14 rock songs", previous: nil, room: room(), history: [], preferences: "")
        XCTAssertEqual(plan.count, 14)
        XCTAssertFalse(plan.continuous)
    }

    func testExcludedTagsVetoEvenHighlyFavoredExactHitsAndUntaggedReissues() async throws {
        let player = SearchPlayer()
        let dj = LocalDJ()
        let track = DJTrack(id: "private", title: opener.title, artist: opener.artist, genre: "Dance / EDM")
        let history = [event(track, .like)] + (1...50).map {
            event(DJTrack(id: "\($0)", title: "song \($0)", artist: opener.artist), .like, time: $0)
        }
        let plan = DJPlan(brief: DJBrief(summary: "Rock", exclusions: ["edm"]), intent: .play, recordings: [opener])
        for (result, events) in [(track, []), (DJTrack(id: "new", title: opener.title, artist: opener.artist), history)] {
            player.results = [result]
            let pick = try await dj.resolve(opener, for: plan, room: room(), history: events, player: player)
            XCTAssertNil(pick)
        }
    }

    func testNoFamiliarityFromUndatedQueueOrPassiveReplayOfDislikedSong() async throws {
        let track = DJTrack(id: "one", title: "Tune", artist: "Unknown", genre: "Rock")
        let unplayed = [DJEvent(date: nil, roomID: "den", track: track, source: .pastQueue),
                        DJEvent(date: Date(timeIntervalSince1970: 1), roomID: "den", track: track, source: .aggregator)]
        let history = unplayed + [event(track, .dislike), event(track, time: 3)]
        let brief = DJBrief(summary: "Rock", discovery: true)
        let selection = DJSelection(brief: brief, room: room(), history: history)
        XCTAssertFalse(try selection.prompt(preferences: "", excluding: []).contains("Unknown"))
        let player = SearchPlayer()
        player.results = [track]
        let dj = LocalDJ()
        let plan = DJPlan(brief: brief, intent: .play, recordings: [DJRecording(track)])
        let heard = try await dj.resolve(DJRecording(track), for: plan, room: room(), history: history, player: player)
        XCTAssertNil(heard)
        let fresh = try await dj.resolve(DJRecording(track), for: plan, room: room(), history: unplayed, player: player)
        XCTAssertEqual(fresh, track)
    }

    func testMisidentifiedNamedArtistCannotBecomeAnotherArtistsSong() async throws {
        let dj = LocalDJ(direct: { _ in DJChange(direction: "Rock", named: self.opener) },
                         suggest: { _, _ in [self.opener] })
        do {
            let plan = try await dj.plan("Play Fire Escape by Another Artist", previous: nil,
                                         room: room(), history: [], preferences: "")
            XCTAssertFalse(plan.recordings.contains(opener))
        } catch let error as DJError {
            XCTAssertNotNil(error.errorDescription)
        }
    }

    func testNamedRecordingCanReplayButAnInventedRequestCannot() async throws {
        let player = SearchPlayer()
        let hit = DJTrack(id: "hit", title: opener.title, artist: opener.artist)
        player.results = [hit]
        let dj = LocalDJ(direct: { _ in DJChange(direction: "Rock", named: self.opener) },
                         suggest: { _, _ in [self.opener] })
        let history = [event(hit)]
        let plan = try await dj.plan("Play Fire Escape by The Fuses", previous: nil, room: room(), history: history, preferences: "")
        XCTAssertEqual(plan.count, 1)
        let replay = try await dj.resolve(opener, for: plan, room: room(), history: history, player: player)
        XCTAssertEqual(replay, hit)
        let generic = try await dj.plan("Play rock", previous: nil, room: room(), history: history, preferences: "")
        let repeatHit = try await dj.resolve(opener, for: generic, room: room(), history: history, player: player)
        XCTAssertNil(repeatHit)
    }
}

@MainActor
private final class SearchPlayer: DJPlayer {
    var results = [DJTrack]()
    func search(_ query: String, in room: DJRoom) async throws -> [DJTrack] { results }
    func rooms() async throws -> [DJRoom] { XCTFail("Unexpected room lookup"); return [] }
    func play(_ track: DJTrack, in room: DJRoom, enqueue: Bool, matching: DJLineup?) async throws { XCTFail("Selection must not play") }
    func control(_ action: DJAction, in room: DJRoom) async throws { XCTFail("Selection must not operate a player") }
}
