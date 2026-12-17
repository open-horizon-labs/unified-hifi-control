import Foundation

/// One snapshot of the selected room. No playback references leave the selection layer.
struct DJProgram {
    private let current: DJTrack?
    private var excluded = Recordings()
    private var affinity: [String: Int] = [:]
    private var seedArtists: [String] = []

    init(room: DJRoom, history: [DJEvent]) {
        current = room.current
        if let current { excluded.insert(current) }

        let events = Self.observations(room: room, history: history)
        var rated = Recordings()
        for (index, event) in events.enumerated() {
            let track = event.track
            let artist = Self.key(track.artist)
            // Don't immediately replay the last record; older listens affect ranking.
            if index == 0 { excluded.insert(track) }
            // A replay without a rating doesn't erase the most recent explicit vote.
            let rating = event.feedback.flatMap { rated.insert(track) ? $0 : nil }
            switch rating {
            case .like: affinity[artist, default: 0] += 4
            case .dislike:
                excluded.insert(track)
                affinity[artist, default: 0] -= 4
            case .skip: affinity[artist, default: 0] -= 2
            case nil:
                if event.feedback == nil && event.observedSeconds >= 60 {
                    affinity[artist, default: 0] += 1
                }
            }
            if rating == .like || (event.feedback == nil && event.observedSeconds >= 60) {
                seedArtists.append(track.artist)
            }
        }
    }

    // Undated queue rows describe catalog items, not listens. Local observations
    // without elapsed time or feedback aren't evidence that a track played either.
    static func observations(room: DJRoom, history: [DJEvent]) -> [DJEvent] {
        history.filter {
            $0.roomID == room.id && $0.source != .pastQueue && ($0.observedSeconds > 0 || $0.feedback != nil)
        }.sorted {
            guard let left = $0.date else { return false }
            guard let right = $1.date else { return true }
            return left > right
        }
    }

    func mixTerms(_ request: String) throws -> [String] {
        if !request.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            let terms = request.split(separator: ";")
            return try Self.searchTerms(terms.map(String.init))
        }
        var artists = [String]()
        if let current, affinity[Self.key(current.artist), default: 0] >= 0 { artists.append(current.artist) }
        for artist in seedArtists where affinity[Self.key(artist), default: 0] > 0 {
            artists.append(artist)
        }
        guard let terms = try? Self.searchTerms(artists) else {
            throw DJError("Name an artist or play something first to give this room a starting point.")
        }
        return terms
    }

    // These are only ever literal search terms, not URLs, provider references or tool calls.
    static func searchTerms(_ terms: [String]) throws -> [String] {
        var seen = Set<String>()
        var queries: [String] = []
        for term in terms {
            let text = term.trimmingCharacters(in: .whitespacesAndNewlines)
            guard text.contains(where: { $0.isLetter || $0.isNumber }),
                  text.allSatisfy({ $0.isLetter || $0.isNumber || " .,'’&/+!()-".contains($0) }),
                  seen.insert(key(text)).inserted else { continue }
            queries.append(text)
        }
        guard !queries.isEmpty else {
            throw DJError("The DJ couldn't find a search term. Try naming an artist or style.")
        }
        return queries
    }

    static func playable(_ track: DJTrack) -> Bool {
        guard !track.id.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              !track.title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return false }
        switch track.kind?.lowercased() {
        case nil, "track", "song": return true
        default: return false
        }
    }

    func candidates(from searches: [[DJTrack]]) -> [DJTrack] {
        var seen = excluded
        var pool: [(track: DJTrack, rank: Int, taste: Int)] = []
        for results in searches {
            var rank = 0
            for track in results {
                guard Self.playable(track), seen.insert(track) else { continue }
                let artist = Self.key(track.artist)
                pool.append((track, rank, artist.isEmpty ? 0 : affinity[artist, default: 0]))
                rank += 1
            }
        }
        pool.sort { $0.taste == $1.taste ? $0.rank < $1.rank : $0.taste > $1.taste }
        return pool.map(\.track)
    }

    /// Space out the selected catalog mix without adding unselected hits.
    func sequence(_ positions: [Int], from candidates: [DJTrack], horizon: Int) throws -> [DJTrack] {
        guard horizon > 0 else { throw DJError("Choose a positive number of tracks.") }
        var seen = Set<Int>()
        var picks: [(track: DJTrack, artist: String)] = []
        for position in positions where position > 0 && position <= candidates.count && seen.insert(position).inserted {
            let track = candidates[position - 1]
            picks.append((track, Self.key(track.artist)))
        }
        guard !picks.isEmpty else {
            throw DJError("The DJ couldn't match that request to these tracks. Try another artist or style.")
        }
        var last = current.map { Self.key($0.artist) }
        var previous: String?
        var result: [DJTrack] = []
        while !picks.isEmpty && result.count < horizon {
            // Keep rank order except when we can space out repeated artists.
            let index = picks.firstIndex { $0.artist != last && $0.artist != previous }
                ?? picks.firstIndex { $0.artist != last } ?? 0
            let pick = picks.remove(at: index)
            result.append(pick.track)
            previous = last
            last = pick.artist
        }
        return result
    }

    static func contains(_ text: String, _ term: String) -> Bool {
        let needle = key(term)
        return !needle.isEmpty && " \(key(text)) ".contains(" \(needle) ")
    }

    static func key(_ value: String) -> String {
        value.folding(options: [.caseInsensitive, .diacriticInsensitive, .widthInsensitive],
                      locale: Locale(identifier: "en_US_POSIX"))
            .split { !$0.isLetter && !$0.isNumber }.joined(separator: " ")
    }

    private struct Recordings {
        private var ids = Set<String>()
        private var songs = Set<String>()

        @discardableResult
        mutating func insert(_ track: DJTrack) -> Bool {
            // Observations can lack IDs; different providers/editions can name the same song.
            let id = track.id.trimmingCharacters(in: .whitespacesAndNewlines)
            let newID = id.isEmpty || ids.insert(id).inserted
            let title = DJProgram.key(track.title)
            let newSong = title.isEmpty || songs.insert(DJProgram.key(track.artist) + "\n" + title).inserted
            return newID && newSong
        }
    }
}
