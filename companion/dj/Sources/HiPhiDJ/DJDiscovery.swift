import Foundation

public struct DJDiscoveryPage: Decodable, Sendable {
    let offset: Int
    let total: Int
    let consumed: Int
    let tracks: [DJTrack]
}

@MainActor public protocol DJDiscoveryPlayer: DJSetPlayer {
    /// A nil offset starts at a random row in the entire room library.
    func discovery(in room: DJRoom, offset: Int?) async throws -> DJDiscoveryPage
}

extension DJSelection {
    /// Browse from a random position, wrapping once if a page contains no usable recordings.
    /// Never keep a pool of expiring Roon references between player transitions.
    @MainActor func surprise(player: any DJDiscoveryPlayer, excluding: [DJTrack], preferences: String,
                             rank: (String) async throws -> Int) async throws -> DJTrack? {
        let observations = DJProgram.observations(room: room, history: history)
        let byTitle = Dictionary(grouping: observations, by: { DJProgram.key($0.track.title) })
        var offset: Int?
        var remaining: Int?
        while true {
            try Task.checkCancellation()
            let page = try await player.discovery(in: room, offset: offset)
            try Task.checkCancellation()
            DJTrace.record("Roon library", "\(page.tracks.count) playable tracks at offset \(page.offset) of \(page.total).")
            guard page.total > 0, page.consumed > 0 else { return nil }
            var fresh = [DJTrack]()
            var familiar = [DJTrack]()
            for track in page.tracks {
                guard track.kind == "track", DJProgram.playable(track), !track.artist.isEmpty,
                      !excluded(track), !track.sameSong(as: room.current),
                      !excluding.contains(where: { track.sameSong(as: $0) }) else { continue }
                let events = byTitle[DJProgram.key(track.title)] ?? []
                let prior = events.filter { track.sameSong(as: $0.track) }
                if prior.isEmpty {
                    fresh.append(track)
                } else if !track.sameSong(as: observations.first?.track), !prior.contains(where: { excluded($0.track) }) {
                    let vote = prior.first(where: { $0.feedback != nil })?.feedback
                    if vote != .skip && vote != .dislike { familiar.append(track) }
                }
            }
            let pool = (fresh.isEmpty ? familiar : fresh).shuffled()
            DJTrace.record("Selection", "\(fresh.count) unheard, \(familiar.count) familiar, \(page.tracks.count - fresh.count - familiar.count) excluded by playback, history, or the request.")
            if let first = pool.first {
                var candidates = pool[...]
                while candidates.count > 1 {
                    var rows = [["preferences", preferences], ["avoid"] + brief.exclusions]
                    if let current = room.current { rows.append(["current", current.artist, current.title]) }
                    rows += candidates.enumerated().map { [String($0.offset + 1), $0.element.artist, $0.element.title] }
                    let prompt = String(decoding: try JSONEncoder().encode(rows), as: UTF8.self)
                    do {
                        let number = try await rank(prompt)
                        try Task.checkCancellation()
                        guard number > 0, number <= candidates.count else {
                            DJTrace.record("Invalid choice", "Row \(number) isn’t in the list. Using library shuffle.")
                            break
                        }
                        let choice = candidates[number - 1]
                        DJTrace.record("DJ choice", "Row \(number): \(choice.title) — \(choice.artist)")
                        return choice
                    } catch is ContextOverflow {
                        candidates = candidates.prefix(candidates.count / 2)
                        DJTrace.record("Context full", "Retrying with \(candidates.count) shuffled tracks.")
                    } catch let error as DJError {
                        DJTrace.record("Library shuffle", error.localizedDescription)
                        break
                    }
                }
                try Task.checkCancellation()
                DJTrace.record("Library pick", "\(first.title) — \(first.artist)")
                return first
            }
            let left = (remaining ?? page.total) - page.consumed
            guard left > 0 else { return nil }
            remaining = left
            offset = (page.offset + page.consumed) % page.total
        }
    }
}
