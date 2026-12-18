import Foundation

@MainActor public protocol DJSetPlayer: DJPlayer {
    /// nil means the rest of the queue cannot be established. Never treat that as empty.
    func upcoming(in room: DJRoom) async throws -> [DJTrack]?
}

extension DJTrack {
    // Extension browse subtitles include writers as well as performers, while
    // playback shows the performers. Only a Roon browse ref has this ambiguity.
    // Never weaken comparisons between two observed queue rows.
    func credits(_ name: String) -> Bool {
        let normalized = DJProgram.key(name)
        if DJProgram.key(artist) == normalized { return true }
        guard id.hasPrefix("roon:"), id.contains("|"), !normalized.isEmpty else { return false }
        let credits = artist.components(separatedBy: ", ").map(DJProgram.key)
        return name.components(separatedBy: " / ").allSatisfy {
            let key = DJProgram.key($0)
            return !key.isEmpty && credits.contains(key)
        }
    }

    func sameSong(as other: DJTrack?) -> Bool {
        guard let other, !title.isEmpty, DJProgram.key(title) == DJProgram.key(other.title) else { return false }
        return credits(other.artist) || other.credits(artist)
    }
}

/// A lease on a player is only as good as its last observed recording and queue.
/// Search references expire and never identify tracks in the observed queue.
public struct DJLineup: Sendable, Encodable {
    public let room: DJRoom
    public let upcoming: [DJTrack]?

    public static func matches(_ lhs: DJTrack?, _ rhs: DJTrack?) -> Bool {
        guard let lhs, let rhs else { return lhs == nil && rhs == nil }
        guard lhs.sameSong(as: rhs) else { return false }
        if let a = lhs.album, !a.isEmpty, let b = rhs.album, !b.isEmpty, DJProgram.key(a) != DJProgram.key(b) { return false }
        if let a = lhs.duration, let b = rhs.duration, a > 0, b > 0, abs(a - b) >= 2 { return false }
        return true
    }

    public func samePlayer(_ other: DJRoom) -> Bool {
        room.id == other.id && room.outputID == other.outputID && room.playing == other.playing &&
            Self.matches(room.current, other.current)
    }

    private func unchanged(_ other: DJLineup) -> Bool {
        guard samePlayer(other.room) else { return false }
        guard let upcoming, let rows = other.upcoming else { return upcoming == nil && other.upcoming == nil }
        return upcoming.elementsEqual(rows, by: Self.matches)
    }

    /// On resumption, accept only an unchanged queue or its naturally advanced suffix.
    public func continues(_ previous: DJLineup) -> Bool {
        guard let upcoming else { return false }
        return continues(previous, remaining: upcoming[...])
    }

    private func continues(_ previous: DJLineup, remaining: ArraySlice<DJTrack>) -> Bool {
        guard room.id == previous.room.id, room.outputID == previous.room.outputID,
              room.playing, previous.room.playing, let prior = previous.upcoming,
              let current = room.current, prior.count >= remaining.count else { return false }
        let advanced = prior.count - remaining.count
        let expected = advanced == 0 ? previous.room.current : prior[advanced - 1]
        return Self.matches(current, expected) && prior.dropFirst(advanced).elementsEqual(remaining, by: Self.matches)
    }

    @MainActor public static func read(_ room: DJRoom, player: any DJSetPlayer) async throws -> DJLineup {
        try await read(room, player: player, confirming: nil)
    }

    @MainActor private static func read(_ room: DJRoom, player: any DJSetPlayer,
                                        confirming opener: DJTrack?) async throws -> DJLineup {
        try Task.checkCancellation()
        guard let actual = try await player.rooms().first(where: { $0.id == room.id }) else {
            throw DJError("\(room.name) is no longer connected. Refresh rooms and try again.")
        }
        guard room.outputID == actual.outputID else {
            throw DJError("The speaker in \(room.name) changed. Check the room and try again.")
        }
        let upcoming: [DJTrack]?
        do {
            upcoming = try await player.upcoming(in: actual)
        } catch is CancellationError {
            throw CancellationError()
        } catch {
            // A queue read cannot negate observed playback or authorize a refill.
            guard let opener, actual.playing, matches(actual.current, opener) else { throw error }
            DJTrace.record("Queue unavailable", error.localizedDescription)
            upcoming = nil
        }
        try Task.checkCancellation()
        return DJLineup(room: actual, upcoming: upcoming)
    }

    /// Re-read before each write. A dispatched write is never retried, even on a timeout.
    @MainActor public func send(_ track: DJTrack, enqueue: Bool, player: any DJSetPlayer,
                                timeout: Duration = .seconds(6)) async throws -> DJLineup {
        let before = try await Self.read(room, player: player)
        guard unchanged(before) else {
            throw DJError("Playback or the queue changed in \(room.name). I didn’t \(enqueue ? "queue" : "start") “\(track.title)”.")
        }
        guard !track.id.isEmpty else { throw DJError("Search again for “\(track.title)” in \(room.name).") }
        guard !enqueue || (room.playing && room.canQueue && upcoming != nil) else {
            throw DJError("I can’t add “\(track.title)” here. Check the queue in \(room.name).")
        }
        try Task.checkCancellation()
        DJTrace.record(enqueue ? "Queue request" : "Play request", "\(track.title) — \(track.artist) in \(room.name)")
        do {
            try await player.play(track, in: before.room, enqueue: enqueue, matching: before)
        } catch let issue as DJError where issue.unconfirmedWrite {
            DJTrace.record("Checking \(enqueue ? "queue" : "playback")", "Looking for “\(track.title)” in \(room.name).")
        }

        let deadline = ContinuousClock.now.advanced(by: timeout)
        repeat {
            let now: DJLineup
            do {
                now = try await Self.read(room, player: player, confirming: enqueue ? nil : track)
            } catch is CancellationError {
                throw CancellationError()
            } catch {
                DJTrace.record("Couldn’t check \(room.name)", error.localizedDescription)
                break
            }
            // The new last row must follow exactly the previous queue or its
            // naturally advanced suffix. An existing duplicate isn't proof.
            if enqueue, let actual = now.upcoming, Self.matches(actual.last, track),
               !now.unchanged(before), now.continues(before, remaining: actual.dropLast()) {
                DJTrace.record("Queue confirmed", "\(track.title) is at the end of the queue.")
                return now
            }
            if !enqueue, now.room.playing, Self.matches(now.room.current, track),
               !before.room.playing || !Self.matches(before.room.current, track) {
                DJTrace.record("Playback confirmed", "\(track.title) is playing in \(room.name).")
                return now
            }
            guard ContinuousClock.now < deadline else { break }
            try await Task.sleep(for: .milliseconds(250))
        } while true
        try Task.checkCancellation()
        if enqueue {
            throw DJError("I couldn’t confirm “\(track.title)” was added. Check the queue in \(room.name) before adding it again.")
        }
        throw DJError("I couldn’t confirm “\(track.title)” started in \(room.name). Check Now Playing before trying again.")
    }
}
