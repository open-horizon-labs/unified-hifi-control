import Foundation

/// One lookup batch. Never keep provider references across queue transitions.
@MainActor
final class DJCatalog {
    private let plan: DJPlan
    private let selection: DJSelection
    private let player: any DJPlayer
    private var results = [String: [DJTrack]]()
    private var pending = [[DJTrack]]()
    private var seen = DJProgram.Recordings()
    private lazy var observations = DJProgram.observations(room: selection.room, history: selection.history)
    private lazy var byTitle = Dictionary(grouping: observations) { DJProgram.key($0.track.title) }

    init(plan: DJPlan, room: DJRoom, history: [DJEvent], player: any DJPlayer) {
        self.plan = plan
        selection = DJSelection(brief: plan.brief, room: room, history: history)
        self.player = player
    }

    private func search(_ query: String) async throws -> [DJTrack] {
        try Task.checkCancellation()
        let key = DJProgram.key(query)
        if let cached = results[key] { return cached }
        let tracks = try await player.search(query, in: selection.room)
        try Task.checkCancellation()
        DJTrace.record("Search · \(selection.room.name)", "“\(query)” · matches: \(tracks.count)")
        results[key] = tracks
        if plan.named == nil && !tracks.isEmpty { pending.append(tracks) }
        return tracks
    }

    func exact(_ recording: DJRecording) async throws -> DJTrack? {
        try Task.checkCancellation()
        guard selection.room.canSearch else { throw DJError("Choose a room that supports music search.") }
        guard plan.intent != .question, selection.allows(recording, named: plan.named),
              let queries = try? DJProgram.searchTerms(["\(recording.artist) \(recording.title)", recording.title]) else {
            return nil
        }
        for query in queries {
            for result in try await search(query) {
                let reason = selection.rejection(result, recording: recording)
                DJTrace.record(reason ?? "Matched", "\(result.title) — \(result.artist)")
                if reason == nil { return result }
            }
        }
        return nil
    }

    func proposal(_ recording: DJRecording) async throws -> DJTrack? {
        let match = try await exact(recording)
        // An exact match proves identity, not that the guess fits the style
        // and occasion. In that case keep it in the pool for ranking.
        if plan.named == nil, let cue = plan.brief.cue, cue.reference != nil || !cue.occasion.isEmpty { return nil }
        return match
    }

    /// Only the listener can insist on an exact recording. For an open brief, try
    /// the results already in hand, then broaden the search one music term at a time.
    func recover(_ proposals: [DJRecording], excluding: [DJTrack],
                 rank: (String) async throws -> Int) async throws -> DJTrack? {
        guard plan.named == nil, plan.intent != .question, selection.room.canSearch else { return nil }
        if let hit = try await choose(excluding: excluding, rank: rank) { return hit }
        let brief = plan.brief
        var terms = plan.searches
        if let cue = brief.cue {
            terms += cue.occasion
            if let reference = cue.reference { terms.append(reference) }
        }
        terms += proposals.map(\.artist)
        if let anchor = brief.anchor { terms.append(anchor.artist) }
        terms.append(brief.direction)
        guard let queries = try? DJProgram.searchTerms(terms) else { return nil }
        for query in queries where results[DJProgram.key(query)] == nil {
            guard !brief.exclusions.contains(where: { DJProgram.contains(query, $0) }),
                  DJProgram.key(query) != DJProgram.key(brief.cue?.request ?? "") else { continue }
            _ = try await search(query)
            if let hit = try await choose(excluding: excluding, rank: rank) { return hit }
        }
        return nil
    }

    private func choose(excluding: [DJTrack], rank: (String) async throws -> Int) async throws -> DJTrack? {
        guard !pending.isEmpty else { return nil }
        let requested = plan.brief.cue?.request ?? plan.brief.summary
        let candidates = pending.joined().filter { track in
            guard DJProgram.playable(track), !DJProgram.key(track.artist).isEmpty,
                  !track.sameSong(as: selection.room.current), !track.sameSong(as: observations.first?.track),
                  !excluding.contains(where: { track.sameSong(as: $0) }), !selection.excluded(track),
                  !selection.wrongEdition([track.title, track.album ?? "", track.artist].joined(separator: " "), requested: requested)
            else { return false }
            // Roon search credits can contain writers as well as the performer shown in history.
            let prior = byTitle[DJProgram.key(track.title)]?.filter { track.sameSong(as: $0.track) } ?? []
            if plan.brief.discovery && !prior.isEmpty { return false }
            if prior.contains(where: { selection.excluded($0.track) }) { return false }
            let vote = prior.first(where: { $0.feedback != nil })?.feedback
            return vote != .skip && vote != .dislike && seen.insert(track)
        }
        pending.removeAll()
        guard !candidates.isEmpty else { return nil }
        DJTrace.record("Catalog alternatives", "\(candidates.count) playable choices in \(selection.room.name)")
        var remaining = candidates[...]
        var size = remaining.count
        while !remaining.isEmpty {
            try Task.checkCancellation()
            let batch = remaining.prefix(size)
            var rows = selection.musicRows
            for (index, track) in batch.enumerated() {
                rows.append([String(index + 1), track.artist, track.title, track.album ?? "", track.genre ?? ""])
            }
            do {
                let number = try await rank(String(decoding: try JSONEncoder().encode(rows), as: UTF8.self))
                try Task.checkCancellation()
                if number > 0 && number <= batch.count {
                    let track = batch[batch.startIndex + number - 1]
                    DJTrace.record("Catalog choice", "\(track.title) — \(track.artist)")
                    return track
                }
                DJTrace.record("No catalog choice", number == 0 ? "No match in this group." : "Invalid row: \(number)")
                remaining = remaining.dropFirst(batch.count)
            } catch is DJContextOverflow where batch.count > 1 {
                // Shrink only at the runtime limit. Keep the tail for the next decision.
                size = batch.count / 2
                DJTrace.record("Model context full", "Trying \(size) tracks at a time.")
            }
        }
        return nil
    }
}
