import XCTest
@testable import HiPhiDJ

@MainActor
final class DJLineupTests: XCTestCase {
    private let edm = DJTrack(id: "ref1", title: "Bromley", artist: "Joy Orbison / Overmono")
    private let rock = DJTrack(id: "ref2", title: "Lonely Boy", artist: "The Black Keys")
    private let next = DJTrack(id: "ref3", title: "Tick Tick Boom", artist: "The Hives")

    func testOpeningTrackMustBeHeardBeforeAppendingAndQueueSurvivesAdvancement() async throws {
        let player = RoomPlayer(edm)
        let first = try await DJLineup.read(player.room, player: player)
        let opened = try await first.send(rock, enqueue: false, player: player)
        XCTAssertEqual(player.writes, ["play ref2"])
        let queued = try await opened.send(next, enqueue: true, player: player)
        XCTAssertEqual(player.writes, ["play ref2", "queue ref3"])
        XCTAssertEqual(queued.upcoming?.first?.title, "Tick Tick Boom")
        player.current = player.tail!.removeFirst()
        let afterLock = try await DJLineup.read(player.room, player: player)
        XCTAssertTrue(afterLock.continues(queued))
        player.tail = [edm]
        let foreign = try await DJLineup.read(player.room, player: player)
        XCTAssertFalse(foreign.continues(queued))
    }

    func testLateResultCannotDisplaceGuestQueueOrResumePausedPlayer() async throws {
        let player = RoomPlayer(edm)
        let before = try await DJLineup.read(player.room, player: player)
        player.tail = [next]
        do {
            _ = try await before.send(rock, enqueue: false, player: player)
            XCTFail("An unrelated controller took the queue")
        } catch { XCTAssertTrue(player.writes.isEmpty) }
        player.tail = []
        player.playing = false
        do {
            _ = try await before.send(rock, enqueue: true, player: player)
            XCTFail("A pause must interrupt DJ work")
        } catch { XCTAssertTrue(player.writes.isEmpty) }
        player.playing = true
        player.id = "other"
        do {
            _ = try await before.send(rock, enqueue: false, player: player)
            XCTFail("A stale room choice must never redirect to another room")
        } catch { XCTAssertTrue(player.writes.isEmpty) }
    }

    func testUnknownQueueAndUnconfirmedWriteAreNotAutomaticAuthority() async throws {
        let player = RoomPlayer(edm)
        player.tail = nil
        let snapshot = try await DJLineup.read(player.room, player: player)
        do {
            _ = try await snapshot.send(next, enqueue: true, player: player, timeout: .zero)
            XCTFail("An unreadable queue must not authorize an automatic append")
        } catch { XCTAssertTrue(player.writes.isEmpty) }
        player.acceptWithoutChange = true
        do {
            _ = try await snapshot.send(rock, enqueue: false, player: player, timeout: .zero)
            XCTFail("An accepted command isn't evidence of playback")
        } catch { XCTAssertEqual(player.writes, ["play ref2"]) }
    }

    func testUnchangedRoomDoesNotProvePlayOrQueueEvenWhenSongAlreadyThere() async throws {
        let player = RoomPlayer(rock)
        player.acceptWithoutChange = true
        for enqueue in [false, true] {
            player.tail = enqueue ? [next] : []
            let snapshot = try await DJLineup.read(player.room, player: player)
            let pick = enqueue ? next : rock
            do {
                _ = try await snapshot.send(pick, enqueue: enqueue, player: player, timeout: .zero)
                XCTFail("A prior play or queue entry is not evidence for this request")
            } catch {
                XCTAssertTrue(error.localizedDescription.contains(pick.title))
                XCTAssertTrue(error.localizedDescription.contains(enqueue ? "queue" : "Now Playing"))
            }
        }
        XCTAssertEqual(player.writes, ["play ref2", "queue ref3"])
    }

    func testUnconfirmedReplyWaitsForTheRightRecordingAndNeverResends() async throws {
        let player = RoomPlayer(edm)
        let start = try await DJLineup.read(player.room, player: player)
        let wrong = DJTrack(id: "", title: rock.title, artist: "Someone else")
        player.afterWrite = { [weak player, rock] in
            player?.current = wrong
            player?.onRead = { player?.current = rock }
            throw DJError("Check Now Playing.", playerReply: "Unexpected list", unconfirmedWrite: true)
        }
        let trace = DJTrace()
        let observed = try await DJTrace.$current.withValue(trace) {
            try await start.send(rock, enqueue: false, player: player, timeout: .seconds(1))
        }
        XCTAssertEqual(observed.room.current?.artist, rock.artist)
        XCTAssertEqual(player.writes, ["play ref2"])
        XCTAssertTrue(trace.report.contains("Unexpected list"))
        XCTAssertTrue(trace.report.contains("Playback confirmed"))
    }

    func testAmbiguousAppendRequiresOldQueueOrItsNaturalAdvance() async throws {
        for guestEdit in [true, false] {
            let player = RoomPlayer(edm)
            player.tail = [rock, edm]
            let start = try await DJLineup.read(player.room, player: player)
            player.afterWrite = { [weak player, rock] in
                guard let player else { return }
                player.current = player.tail!.removeFirst()
                if guestEdit { player.tail![0] = rock }
                throw DJError("Check the queue.", playerReply: "Unexpected list", unconfirmedWrite: true)
            }
            do {
                let observed = try await start.send(next, enqueue: true, player: player, timeout: .zero)
                XCTAssertFalse(guestEdit)
                XCTAssertEqual(observed.upcoming?.map(\.title), [edm.title, next.title])
            } catch {
                XCTAssertTrue(guestEdit)
                XCTAssertTrue(error.localizedDescription.contains(next.title))
                XCTAssertFalse(error.localizedDescription.contains("Unexpected list"))
            }
            XCTAssertEqual(player.writes, ["queue ref3"])
        }
    }

    func testRefusalAndCancellationAreNotAmbiguousReplies() async throws {
        for cancel in [true, false] {
            let player = RoomPlayer(edm)
            let start = try await DJLineup.read(player.room, player: player)
            player.afterWrite = {
                if cancel { throw CancellationError() }
                throw DJError("Choose the item again for this room and listener.")
            }
            do {
                _ = try await start.send(rock, enqueue: false, player: player, timeout: .zero)
                XCTFail("A coincidental match cannot override cancellation or refusal")
            } catch {
                if cancel { XCTAssertTrue(error is CancellationError) }
                else { XCTAssertTrue(error.localizedDescription.contains("listener")) }
            }
            XCTAssertEqual(player.writes, ["play ref2"])
        }
    }

    func testQueueReadFailureCannotNegateAConfirmedStartOrAuthorizeARefill() async throws {
        let player = RoomPlayer(edm)
        let start = try await DJLineup.read(player.room, player: player)
        player.afterWrite = { [weak player] in player?.queueOffline = true }
        let observed = try await start.send(rock, enqueue: false, player: player, timeout: .zero)
        XCTAssertEqual(observed.room.current?.title, rock.title)
        XCTAssertNil(observed.upcoming)
        XCTAssertFalse(observed.continues(observed))
    }

    func testMatchingTitleAloneDoesNotAuthorizeFollowUp() async throws {
        let player = RoomPlayer(rock)
        let start = try await DJLineup.read(player.room, player: player)
        player.current = DJTrack(id: "", title: rock.title, artist: "Another band")
        let changed = try await DJLineup.read(player.room, player: player)
        XCTAssertFalse(changed.continues(start))
        do {
            _ = try await start.send(next, enqueue: true, player: player)
            XCTFail("The other recording shouldn't get an automatic follow-up")
        } catch { XCTAssertTrue(player.writes.isEmpty) }
    }
}

@MainActor
private final class RoomPlayer: DJSetPlayer {
    var id = "roon:studio"
    var playing = true
    var current: DJTrack
    var tail: [DJTrack]? = []
    var writes: [String] = []
    var acceptWithoutChange = false
    var queueOffline = false
    var onRead: (() -> Void)?
    var afterWrite: (() throws -> Void)?
    init(_ track: DJTrack) { current = track }
    var room: DJRoom {
        DJRoom(id: id, name: "Studio", provider: "roon", playing: playing, current: current,
               volume: nil, canReadQueue: true, canSearch: true, canQueue: true)
    }
    func rooms() async throws -> [DJRoom] {
        let snapshot = room
        onRead?()
        onRead = nil
        return [snapshot]
    }
    func upcoming(in room: DJRoom) async throws -> [DJTrack]? {
        if queueOffline { throw URLError(.cannotConnectToHost) }
        return tail
    }
    func search(_ query: String, in room: DJRoom) async throws -> [DJTrack] { XCTFail(); return [] }
    func control(_ action: DJAction, in room: DJRoom) async throws { XCTFail() }
    func play(_ track: DJTrack, in room: DJRoom, enqueue: Bool, matching: DJLineup?) async throws {
        XCTAssertEqual(matching?.room, self.room)
        XCTAssertEqual(matching?.upcoming, tail)
        writes.append((enqueue ? "queue " : "play ") + track.id)
        guard !acceptWithoutChange else { return }
        let observed = DJTrack(id: "", title: track.title, artist: track.artist)
        if enqueue { tail?.append(observed) } else { current = observed; tail = [] }
        try afterWrite?()
    }
}
