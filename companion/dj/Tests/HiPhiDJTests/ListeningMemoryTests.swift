import XCTest
@testable import HiPhiDJ

final class ListeningMemoryTests: XCTestCase {
    private let start = Date(timeIntervalSince1970: 1_800_000_000)
    private let track = DJTrack(id: "transient-ref", title: "Song", artist: "Player", album: "Record", genre: "Jazz")
    private func room(_ id: String, playing: Bool = true) -> DJRoom {
        DJRoom(id: id, name: id, provider: "LMS", playing: playing, current: track, volume: nil, canSearch: true, canQueue: true)
    }

    func testNoListeningCreditForSuspensionPausesOrUnknownRooms() {
        var memory = ListeningMemory()
        memory.observe([room("one"), room("two", playing: false)], at: start)
        memory.observe([room("one")], at: start.addingTimeInterval(8))
        memory.observe([room("one")], at: start.addingTimeInterval(3600))
        memory.observe([], at: start.addingTimeInterval(3602))
        memory.observe([room("one")], at: start.addingTimeInterval(3604))
        XCTAssertEqual(memory.events.map(\.observedSeconds), [8])
        XCTAssertEqual(memory.events[0].track.id, "")
    }

    func testRemovingALikePreservesOtherRoomsEditionsSkipsAndLiveListeningTime() {
        var memory = ListeningMemory()
        let other = DJTrack(id: "", title: track.title, artist: track.artist, album: "Live")
        memory.rate(.like, track: track, roomID: "one", at: start)
        memory.rate(.like, track: track, roomID: "two", at: start)
        memory.rate(.like, track: other, roomID: "one", at: start)
        memory.rate(.skip, track: track, roomID: "one", at: start)
        memory.observe([room("one")], at: start)
        memory.observe([room("one")], at: start.addingTimeInterval(3))
        memory.removeLike(track: track, roomID: "one")
        memory.observe([room("one")], at: start.addingTimeInterval(7))
        XCTAssertEqual(memory.matching(roomID: "one", album: "Record").compactMap(\.feedback), [.skip])
        XCTAssertEqual(memory.matching(roomID: "two").compactMap(\.feedback), [.like])
        XCTAssertEqual(memory.matching(album: "Live").compactMap(\.feedback), [.like])
        XCTAssertEqual(memory.events.filter { $0.feedback == nil }.map(\.observedSeconds), [7])
    }

    func testFeedbackSurvivesRestartAndFilteringWithoutPretendingItWasPlayed() throws {
        var memory = ListeningMemory()
        memory.rate(.like, track: track, roomID: "one", at: start)
        memory.rate(.skip, track: track, roomID: "two", at: start)
        let data = try JSONEncoder().encode(memory.events)
        let fresh = ListeningMemory(events: try JSONDecoder().decode([DJEvent].self, from: data), now: start)
        XCTAssertEqual(fresh.events.map(\.observedSeconds), [0, 0])
        XCTAssertEqual(fresh.matching(roomID: "one", genre: "jazz", artist: "player", album: "Record").map(\.feedback), [.like])
        XCTAssertTrue(fresh.matching(roomID: "two", genre: "rock").isEmpty)
        let restored = ListeningMemory(events: fresh.events, now: start.addingTimeInterval(29 * 86400))
        XCTAssertEqual(restored.events.map(\.feedback), [.like, .skip])
    }

    func testProviderContextIsRoomScopedReplaceableAndNeverPersisted() throws {
        let rows = try JSONDecoder().decode([DJHistoryRow].self, from: Data("""
        [
          {"roomID":"one","source":"aggregator","title":"Observed","artist":"Player","album":"Record",
           "genre":"Jazz","startedAt":100,"observedSeconds":12,"id":"private","feedback":"like"},
          {"roomID":"one","source":"pastQueue","title":"Earlier","artist":"Other","genre":"Pop",
           "artworkKey":"private","startedAt":100,"observedSeconds":300,"feedback":"like"},
          {"roomID":"one","source":"pastQueue","title":"Earlier","artist":"Other","genre":"Pop"},
          {"roomID":"two","source":"pastQueue","title":"Wrong room","artist":"Other"},
          {"roomID":"one","source":"aggregator","title":"No date","artist":"Other"},
          {"roomID":"one","source":"aggregator","title":"Future","artist":"Other","startedAt":9999999999}
        ]
        """.utf8))
        var memory = ListeningMemory()
        memory.hydrate(rows, roomID: "one")
        memory.hydrate(rows, roomID: "one")
        XCTAssertTrue(memory.hasHistory)
        XCTAssertTrue(memory.events.isEmpty)
        XCTAssertTrue(memory.context(for: "two").isEmpty)
        let events = memory.context(for: "one")
        XCTAssertEqual(events.map(\.track.title), ["Observed", "Earlier"])
        XCTAssertEqual(events.map(\.source), [.aggregator, .pastQueue])
        XCTAssertEqual(events.map(\.date), [Date(timeIntervalSince1970: 100), nil])
        XCTAssertEqual(events.map(\.observedSeconds), [12, 0])
        XCTAssertTrue(events.allSatisfy { $0.feedback == nil && $0.track.id.isEmpty && $0.track.artworkKey == nil })
        XCTAssertEqual(memory.matching(genre: "pop").map(\.track.title), ["Earlier"])
        XCTAssertEqual(memory.matching(genre: "jazz", artist: "play", album: "rec").map(\.track.title), ["Observed"])
        let day = Date(timeIntervalSince1970: 100)
        XCTAssertEqual(memory.matching(day: day).map(\.track.title), ["Observed"])
        XCTAssertTrue(memory.matching(weekday: Calendar.current.component(.weekday, from: day), genre: "Pop").isEmpty)
        XCTAssertTrue(memory.matching(fromHour: Calendar.current.component(.hour, from: day), untilHour: 0, genre: "Pop").isEmpty)
        memory.hydrate([], roomID: "one")
        XCTAssertFalse(memory.hasHistory)
        XCTAssertTrue(memory.matching().isEmpty)
    }

    func testHydrationReconcilesConcurrentSamplesButKeepsReplaysAndFeedback() throws {
        let rows = try JSONDecoder().decode([DJHistoryRow].self, from: Data("""
        [
          {"roomID":"one","source":"aggregator","title":"Song","artist":"Player","album":"Record","startedAt":100,"observedSeconds":15},
          {"roomID":"one","source":"aggregator","title":"Song","artist":"Player","album":"Record","startedAt":100,"observedSeconds":15},
          {"roomID":"one","source":"aggregator","title":"Song","artist":"Player","album":"Record","startedAt":200},
          {"roomID":"one","source":"pastQueue","title":"Song","artist":"Player","album":"Record"},
          {"roomID":"one","source":"pastQueue","title":"Song","artist":"Player","album":"Other edition"}
        ]
        """.utf8))
        var memory = ListeningMemory()
        let date = Date(timeIntervalSince1970: 103)
        memory.hydrate(rows, roomID: "one")
        memory.observe([room("one")], at: date)
        memory.observe([room("one")], at: date.addingTimeInterval(8))
        memory.rate(.skip, track: track, roomID: "one", at: date)
        memory.rate(.like, track: track, roomID: "two", at: date)
        let context = memory.context(for: "one")
        XCTAssertEqual(context.count, 4)
        XCTAssertEqual(context.compactMap(\.feedback), [.skip])
        XCTAssertEqual(context.filter { $0.source == .pastQueue }.map(\.track.album), ["Other edition"])
        XCTAssertEqual(context.filter { $0.feedback == nil }.compactMap(\.date).count, 2)
        XCTAssertEqual(context.map(\.observedSeconds).reduce(0, +), 15)
        XCTAssertEqual(memory.matching(roomID: "one", genre: "Jazz").map(\.observedSeconds).max(), 15)
        XCTAssertEqual(memory.events.map(\.observedSeconds), [8, 0, 0])
        XCTAssertEqual(memory.context(for: "two").compactMap(\.feedback), [.like])
        memory.hydrate([], roomID: "one")
        XCTAssertEqual(memory.context(for: "one").map(\.observedSeconds), [8, 0])
    }

    func testSearchTrackKindIsDistinctFromTitleAndBackwardsCompatible() throws {
        let hits = try JSONDecoder().decode([DJTrack].self, from: Data("""
        [{"id":"A","title":"Song","artist":"Player","kind":"album"},
         {"id":"B","title":"Song","artist":"Player","kind":"track"},
         {"id":"C","title":"Song","artist":"Player"}]
        """.utf8))
        XCTAssertEqual(hits.map(\.kind), ["album", "track", nil])
    }

    func testLocalOvernightIntervalUsesClockAndWeekdayOfObservation() {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(secondsFromGMT: 0)!
        let late = calendar.date(from: DateComponents(year: 2026, month: 1, day: 2, hour: 23))!
        var memory = ListeningMemory()
        for hour in [0, 2, 7] { memory.rate(.like, track: track, roomID: "one", at: late.addingTimeInterval(Double(hour * 3600))) }
        XCTAssertEqual(memory.matching(fromHour: 22, untilHour: 6, calendar: calendar).count, 2)
        XCTAssertEqual(memory.matching(day: late, weekday: 6, fromHour: 22, untilHour: 6, calendar: calendar).map(\.date), [late])
    }
}
