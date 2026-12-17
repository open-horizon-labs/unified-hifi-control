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
public struct DJLineup: Sendable {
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
        guard room.id == previous.room.id, room.outputID == previous.room.outputID,
              room.playing, previous.room.playing, let prior = previous.upcoming,
              let upcoming, let current = room.current else { return false }
        if prior.count == upcoming.count { return unchanged(previous) }
        guard prior.count > upcoming.count else { return false }
        let i = prior.count - upcoming.count - 1
        return Self.matches(current, prior[i]) && prior.suffix(upcoming.count).elementsEqual(upcoming, by: Self.matches)
    }

    public func needsPermission(replacing previous: DJLineup?) -> Bool {
        if let previous, continues(previous) { return false }
        return upcoming?.isEmpty != true
    }

    @MainActor public static func read(_ room: DJRoom, player: any DJSetPlayer) async throws -> DJLineup {
        try Task.checkCancellation()
        guard let actual = try await player.rooms().first(where: { $0.id == room.id }) else {
            throw DJError("\(room.name) is no longer connected. Refresh rooms and try again.")
        }
        guard room.outputID == actual.outputID else {
            throw DJError("The output in \(room.name) changed. Check the room before continuing.")
        }
        let upcoming = try await player.upcoming(in: actual)
        try Task.checkCancellation()
        return DJLineup(room: actual, upcoming: upcoming)
    }

    /// Re-read before each write. A dispatched write is never retried, even on a timeout.
    @MainActor public func send(_ track: DJTrack, enqueue: Bool, player: any DJSetPlayer,
                                timeout: Duration = .seconds(6)) async throws -> DJLineup {
        let before = try await Self.read(room, player: player)
        guard unchanged(before), !track.id.isEmpty,
              !enqueue || (room.playing && room.canQueue && upcoming != nil) else {
            throw DJError("Playback or the queue changed. Check the room before continuing.")
        }
        try Task.checkCancellation()
        DJTrace.record(enqueue ? "Queue request" : "Play request", "\(track.title) — \(track.artist) in \(room.name)")
        try await player.play(track, in: before.room, enqueue: enqueue)
        let deadline = ContinuousClock.now.advanced(by: timeout)
        repeat {
            let now = try await Self.read(room, player: player)
            if enqueue, let expected = upcoming, let actual = now.upcoming, now.samePlayer(room),
               actual.count == expected.count + 1, actual.dropLast().elementsEqual(expected, by: Self.matches),
               Self.matches(actual.last, track) {
                DJTrace.record("Queue confirmed", "\(track.title) is at the end of the queue.")
                return now
            }
            if !enqueue, now.room.playing, Self.matches(now.room.current, track) {
                // An opener does not give us ownership of an unexpected tail.
                if now.upcoming?.isEmpty != false {
                    DJTrace.record("Playback confirmed", "\(track.title) is playing in \(room.name).")
                    return now
                }
            }
            guard ContinuousClock.now < deadline else { break }
            try await Task.sleep(for: .milliseconds(250))
        } while true
        throw DJError("Couldn’t confirm \(track.title) in \(room.name). Check the queue before trying again.")
    }
}
