import Foundation

@MainActor
public final class LocalDJ {
    /// Replacing the source doesn't cancel a turn. The owner interrupts turns on a provider change.
    public var source: DJModelSource
    private let direct: ((String) async throws -> DJChange)?
    private let suggest: ((String, Bool) async throws -> [DJRecording])?
    private let choose: ((String) async throws -> Int)?

    public init(source: DJModelSource = .apple) {
        self.source = source
        direct = nil
        suggest = nil
        choose = nil
    }

    init(direct: @escaping (String) async throws -> DJChange,
         suggest: @escaping (String, Bool) async throws -> [DJRecording],
         choose: ((String) async throws -> Int)? = nil) {
        source = .apple
        self.direct = direct
        self.suggest = suggest
        self.choose = choose
    }

    public var modelName: String { source.name }
    public var unavailableReason: String? { source.unavailableReason }
    public var isAvailable: Bool { unavailableReason == nil }

    private func interpret(_ prompt: String) async throws -> DJChange {
        if let direct { return try await direct(prompt) }
        return try await source.direction(prompt)
    }

    private func suggestions(_ prompt: String, first: Bool) async throws -> [DJRecording] {
        if let suggest { return try await suggest(prompt, first) }
        return try await source.recordings(prompt, first: first)
    }

    // A catalog mix is a separate user choice. Never send a failed natural-language
    // request straight to a provider or present a rules-based result as model output.
    public func mix(_ seeds: String, room: DJRoom, history: [DJEvent], player: any DJPlayer) async throws -> [DJTrack] {
        guard room.canSearch else { throw DJError("Choose a room that supports music search.") }
        let program = DJProgram(room: room, history: history)
        var searches: [[DJTrack]] = []
        for query in try program.mixTerms(seeds) {
            try Task.checkCancellation()
            searches.append(try await player.search(query, in: room))
        }
        try Task.checkCancellation()
        let candidates = program.candidates(from: searches)
        guard !candidates.isEmpty else {
            throw DJError("No new tracks for this mix. Try another artist.")
        }
        return try program.sequence(Array(1...candidates.count), from: candidates, horizon: candidates.count)
    }

    public func plan(_ request: String, previous: DJBrief?, room: DJRoom, history: [DJEvent],
                     preferences: String) async throws -> DJPlan {
        try Task.checkCancellation()
        let text = request.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { throw DJError("Name a song, an artist or a mood.") }
        let readOnly = DJChange.readOnlyIntent(text)
        let question = DJPlan(brief: previous ?? DJBrief(summary: ""), intent: .question, recordings: [])
        if readOnly == .question { return question }
        let input = DJProgram.key(text)
        let change: DJChange
        switch input {
        case "more like this":
            change = DJChange(intent: room.playing ? .append : .play, change: .similar)
        case "not this":
            change = DJChange(change: .reject)
        case "surprise me":
            change = DJChange(change: .surprise)
        default:
            var rows = [["request", text]]
            if let previous { rows.append(["previous", previous.summary] + previous.exclusions) }
            if let track = room.current, input.contains(#/\b(this|that|it|more|less|slower|faster)\b/#) {
                rows.append(["current", track.artist, track.title, track.genre ?? ""])
            }
            change = try await interpret(String(decoding: JSONEncoder().encode(rows), as: UTF8.self))
        }
        try Task.checkCancellation()
        var intent = readOnly ?? change.intent
        if intent == .question { return question }
        if intent == .play || intent == .append {
            if input.contains(#/\b(after (this|the current)|play next)\b/#) {
                intent = .afterCurrent
            } else if input.contains(#/^(please )?(queue|enqueue|append)\b/#) {
                intent = .append
            }
        }
        guard room.canSearch else { throw DJError("Choose a room that supports music search.") }
        let brief = change.brief(for: text, previous: previous, current: room.current)
        DJTrace.record("Interpreted request", [intent.rawValue, change.change.rawValue, change.energy, change.direction]
            .filter { !$0.isEmpty }.joined(separator: " · "))
        if input == "surprise me", room.id.hasPrefix("roon:") {
            // A prior direction like “lively rock” is still binding. Don't turn
            // a correction within that set into a whole-library shuffle.
            if brief.summary == "Surprise me" {
                DJTrace.record("Track source", "Roon library. No model call needed to interpret “Surprise me”.")
                var plan = DJPlan(brief: brief, intent: .play, recordings: [], preferences: preferences)
                plan.libraryDiscovery = true
                return plan
            }
        }

        let named = change.named.flatMap { DJProgram.contains(text, $0.title) ? $0 : nil }
        if let named, DJProgram.contains(text, "\(named.title) by"),
           !DJProgram.contains(text, "\(named.title) by \(named.artist)") {
            throw DJError("I couldn’t match that artist to the song. Check the title and artist or use Search.")
        }
        let count = change.trackCount(for: text) ?? (named != nil ? 1 : nil)
        if let count, count <= 0 { throw DJError("Choose at least one track.") }
        let recordings: [DJRecording]
        if let named {
            recordings = [named]
        } else {
            recordings = try await picks(brief: brief, room: room, history: history, preferences: preferences,
                                         excluding: [], first: true)
        }
        return DJPlan(brief: brief, intent: intent, recordings: recordings, count: count,
                      named: named, preferences: preferences)
    }

    public func more(for plan: DJPlan, room: DJRoom, history: [DJEvent],
                     excluding: [DJTrack]) async throws -> [DJRecording] {
        guard plan.intent != .question, plan.named == nil || plan.count != 1 else { return [] }
        return try await picks(brief: plan.brief, room: room, history: history,
                               preferences: plan.preferences, excluding: excluding, first: false)
    }

    private func picks(brief: DJBrief, room: DJRoom, history: [DJEvent], preferences: String,
                       excluding: [DJTrack], first: Bool) async throws -> [DJRecording] {
        try Task.checkCancellation()
        let selection = DJSelection(brief: brief, room: room, history: history)
        let prompt = try selection.prompt(preferences: preferences, excluding: excluding)
        let proposals: [DJRecording]
        do {
            proposals = try await suggestions(prompt, first: first)
        } catch let overflow as DJContextOverflow {
            // Drop optional material only on actual model overflow. Still enforce all
            // exclusions, votes and repeats locally against the complete snapshot.
            let reduced = try selection.prompt(preferences: "", excluding: [], includeMemory: false)
            guard reduced != prompt else { throw overflow }
            proposals = try await suggestions(reduced, first: first)
        }
        try Task.checkCancellation()
        var used = Set(excluding.map { DJRecording($0).key })
        var output = [DJRecording]()
        for recording in proposals {
            guard used.insert(recording.key).inserted, selection.allows(recording, named: nil) else {
                DJTrace.record("Skipped proposal", "\(recording.title) — \(recording.artist) · repeat, exclusion, or listening history")
                continue
            }
            DJTrace.record("Proposal", "\(recording.title) — \(recording.artist)")
            output.append(recording)
            if first { break }
        }
        return output
    }

    public func resolve(_ recording: DJRecording, for plan: DJPlan, room: DJRoom, history: [DJEvent],
                        player: any DJPlayer) async throws -> DJTrack? {
        try Task.checkCancellation()
        guard room.canSearch else { throw DJError("Choose a room that supports music search.") }
        let selection = DJSelection(brief: plan.brief, room: room, history: history)
        guard plan.intent != .question, selection.allows(recording, named: plan.named),
              let queries = try? DJProgram.searchTerms(["\(recording.artist) \(recording.title)", recording.title]) else {
            return nil
        }
        for query in queries {
            let results = try await player.search(query, in: room)
            try Task.checkCancellation()
            DJTrace.record("Search · \(room.name)", "“\(query)” · matches: \(results.count)")
            for result in results {
                let reason = selection.rejection(result, recording: recording)
                DJTrace.record(reason ?? "Matched", "\(result.title) — \(result.artist)")
                if reason == nil { return result }
            }
        }
        return nil
    }

    func rank(_ prompt: String) async throws -> Int {
        if let choose { return try await choose(prompt) }
        return try await source.libraryChoice(prompt)
    }

    public func ask(_ question: String, about track: DJTrack, facts: [String]) async throws -> String {
        try Task.checkCancellation()
        let fields = [question, track.title, track.artist, track.album ?? ""] + facts
        return try await source.answer(String(decoding: try JSONEncoder().encode(fields), as: UTF8.self))
    }
}
