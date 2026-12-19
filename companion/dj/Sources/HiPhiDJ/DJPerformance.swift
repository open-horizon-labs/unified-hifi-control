import Foundation
import Observation

@MainActor protocol DJDirecting {
    func plan(_ request: String, previous: DJBrief?, room: DJRoom, history: [DJEvent], preferences: String) async throws -> DJPlan
    func more(for plan: DJPlan, room: DJRoom, history: [DJEvent], excluding: [DJTrack]) async throws -> [DJRecording]
    func rank(_ prompt: String, matching: Bool) async throws -> Int
    func ask(_ question: String, about track: DJTrack, facts: [String]) async throws -> String
}

extension LocalDJ: DJDirecting {}

/// Only one turn may program a room. The player, not this task, owns prepared music while suspended.
@MainActor @Observable
public final class DJPerformance {
    private let director: any DJDirecting
    @ObservationIgnored private var task: Task<Void, Never>?
    @ObservationIgnored private var turn = 0
    @ObservationIgnored private var pending: (@MainActor () async throws -> Void)?
    @ObservationIgnored private var played = [DJTrack]()
    private var plan: DJPlan?
    private var lease: DJLineup?
    public private(set) var trace = DJTrace()
    public func clearTrace() { trace = DJTrace() }
    public private(set) var activity: String?
    public private(set) var notice: String?
    public private(set) var confirmation: String?
    public private(set) var preview = [DJTrack]()
    public var direction: String? { plan?.brief.summary }
    public var active: Bool { lease != nil && plan?.continuous == true }
    public var next: DJTrack? { lease?.upcoming?.first }

    public init(model: LocalDJ) { director = model }
    init(director: any DJDirecting) { self.director = director }

    public func interrupt() {
        turn += 1
        task?.cancel()
        task = nil
        activity = nil
        pending = nil
        confirmation = nil
    }

    public func end() {
        interrupt()
        plan = nil
        lease = nil
        played.removeAll()
        preview.removeAll()
        notice = nil
    }

    public func dismissNotice() { notice = nil }
    public func clearPreview() { preview.removeAll() }

    private func run(_ label: String, _ operation: @escaping @MainActor () async throws -> Void) -> Task<Void, Never> {
        interrupt()
        activity = label
        let ticket = turn
        let work = Task { @MainActor [trace] in
            defer { if turn == ticket { activity = nil; task = nil } }
            await DJTrace.$current.withValue(trace) {
                do {
                    try Task.checkCancellation()
                    try await operation()
                } catch {
                    if !Task.isCancelled {
                        DJTrace.record("Stopped", error.localizedDescription)
                        notice = (error as? DJError)?.errorDescription ?? "I couldn’t finish that request. Try Search."
                    }
                }
            }
        }
        task = work
        return work
    }

    @discardableResult public func accept() -> Task<Void, Never>? {
        guard let pending else { return nil }
        return run("Checking the queue…", pending)
    }

    @discardableResult public func request(_ text: String, in room: DJRoom, history: [DJEvent], preferences: String,
                                         player: any DJSetPlayer, previewOnly: Bool = false,
                                         facts: @escaping @MainActor () async -> [String] = { [] }) -> Task<Void, Never> {
        notice = nil
        preview.removeAll()
        clearTrace()
        return run("Choosing music…") { [self] in
            DJTrace.record(previewOnly ? "Preview · \(room.name)" : "Request · \(room.name)", text)
            // Detect edits made during interpretation too, not just while resolving a recording.
            let needsPlayer = !previewOnly && DJChange.readOnlyIntent(text) == nil
            let initial = needsPlayer ? try await DJLineup.read(room, player: player) : nil
            let fresh = try await director.plan(text, previous: plan?.brief, room: room, history: history, preferences: preferences)
            try Task.checkCancellation()
            if case .question = fresh.intent {
                guard let track = room.current else { throw DJError("Play a track first, then ask about it.") }
                activity = "Checking track details…"
                let answer = try await director.ask(text, about: track, facts: await facts())
                try Task.checkCancellation()
                notice = answer
                return
            }
            if previewOnly || fresh.intent == .preview {
                let tracks = try await selections(fresh, in: room, history: history, player: player)
                try Task.checkCancellation()
                preview = tracks
                return
            }
            // A redirect revokes outstanding programming even if no new match can be found.
            lease = nil
            plan = fresh
            played.removeAll()
            guard let snapshot = initial, snapshot.samePlayer(room) else {
                throw DJError("Playback changed. I left the queue alone.")
            }
            let after = fresh.intent == .afterCurrent || fresh.intent == .append
            if after {
                guard room.canQueue else { throw DJError("\(room.name) can’t queue music. Use Play now instead.") }
                guard room.playing else { throw DJError("Resume playback in \(room.name) before adding music.") }
                guard snapshot.upcoming != nil else {
                    throw DJError("I can’t see the queue in \(room.name). Use Search to add a track.")
                }
            }
            let first = try await opener(fresh, in: room, history: history, player: player, excluding: snapshot.upcoming ?? [])
            try Task.checkCancellation()
            if fresh.intent == .afterCurrent, let next = snapshot.upcoming?.first {
                let conflict = "“\(next.title)” is next in \(room.name). “\(first.title)” would go at the end."
                confirmation = conflict
                DJTrace.record("Next slot occupied", conflict)
                pending = { [weak self] in
                    guard let self else { return }
                    try await self.begin(fresh, first: first, after: true, snapshot: snapshot, history: history, player: player)
                }
                return
            }
            try await begin(fresh, first: first, after: after, snapshot: snapshot, history: history, player: player)
        }
    }

    private func libraryPick(_ plan: DJPlan, in room: DJRoom, history: [DJEvent], player: any DJPlayer,
                             excluding: [DJTrack]) async throws -> DJTrack? {
        guard let source = player as? any DJDiscoveryPlayer else {
            throw DJError("This player can’t browse the Roon library.")
        }
        return try await DJSelection(brief: plan.brief, room: room, history: history)
            .surprise(player: source, excluding: excluding, preferences: plan.preferences) { prompt in
                try await director.rank(prompt, matching: false)
            }
    }

    private func opener(_ plan: DJPlan, in room: DJRoom, history: [DJEvent], player: any DJPlayer,
                        excluding: [DJTrack] = []) async throws -> DJTrack {
        if plan.libraryDiscovery {
            guard let pick = try await libraryPick(plan, in: room, history: history, player: player, excluding: excluding) else {
                throw DJError("No other playable tracks matched. Try Search or change your request.")
            }
            return pick
        }
        let catalog = DJCatalog(plan: plan, room: room, history: history, player: player)
        for recording in plan.recordings {
            if let hit = try await catalog.proposal(recording) { return hit }
        }
        if let named = plan.named {
            throw DJError("I couldn’t find “\(named.title)” by \(named.artist) in \(room.name). Check the title or artist.")
        }
        if let hit = try await catalog.recover(plan.recordings, excluding: excluding, rank: match) { return hit }
        let rejected = plan.recordings.map { DJTrack(id: "", title: $0.title, artist: $0.artist) }
        let alternatives = try await director.more(for: plan, room: room, history: history, excluding: rejected)
        for recording in alternatives {
            if let hit = try await catalog.proposal(recording) { return hit }
        }
        if let hit = try await catalog.recover(alternatives, excluding: excluding, rank: match) { return hit }
        throw DJError("I couldn’t find a track in \(room.name) that fits “\(plan.brief.summary)”.")
    }

    private func match(_ prompt: String) async throws -> Int {
        try await director.rank(prompt, matching: true)
    }

    private func followups(_ plan: DJPlan, in room: DJRoom, history: [DJEvent], player: any DJPlayer,
                           used: [DJTrack], queued: [DJTrack] = []) async throws -> [DJTrack] {
        let proposals = try await director.more(for: plan, room: room, history: history, excluding: used)
        let catalog = DJCatalog(plan: plan, room: room, history: history, player: player)
        var tracks = [DJTrack]()
        for proposal in proposals {
            guard let hit = try await catalog.proposal(proposal),
                  !used.contains(where: { hit.sameSong(as: $0) }),
                  !queued.contains(where: { hit.sameSong(as: $0) }),
                  !tracks.contains(where: { hit.sameSong(as: $0) }) else { continue }
            tracks.append(hit)
            if used.count + tracks.count == plan.count { break }
        }
        if tracks.isEmpty,
           let hit = try await catalog.recover(proposals + plan.recordings, excluding: used + queued, rank: match) {
            tracks.append(hit)
        }
        return tracks
    }

    private func selections(_ plan: DJPlan, in room: DJRoom, history: [DJEvent], player: any DJPlayer) async throws -> [DJTrack] {
        let first = try await opener(plan, in: room, history: history, player: player)
        var tracks = [first]
        if plan.libraryDiscovery {
            if let next = try await libraryPick(plan, in: room, history: history, player: player, excluding: tracks) {
                tracks.append(next)
            }
            return tracks
        }
        while plan.count.map({ tracks.count < $0 }) ?? true {
            let more = try await followups(plan, in: room, history: history, player: player, used: tracks)
            tracks += more
            if plan.count == nil || more.isEmpty { break }
        }
        return tracks
    }

    private func begin(_ fresh: DJPlan, first: DJTrack, after: Bool, snapshot: DJLineup, history: [DJEvent],
                       player: any DJSetPlayer) async throws {
        activity = after ? "Queuing \(first.title)…" : "Starting \(first.title)…"
        let observed = try await snapshot.send(first, enqueue: after, player: player)
        try Task.checkCancellation()
        // Appending to someone else's queue does not authorize future refills.
        if after && snapshot.upcoming?.isEmpty == false && (fresh.intent == .afterCurrent || (fresh.count ?? 1) == 1) {
            notice = "Added “\(first.title)” to the end of the queue."
            return
        }
        guard fresh.continuous || (fresh.count ?? 1) > 1 else { return }
        if !after, let next = observed.upcoming?.first {
            notice = "“\(first.title)” started. “\(next.title)” is already next, so I left the queue alone."
            return
        }
        guard observed.room.canQueue, observed.upcoming != nil else {
            notice = "“\(first.title)” started. I can’t check the queue, so I won’t add more."
            return
        }
        played = [first]
        // Don't bring back the displaced queue in the next library draw.
        if fresh.libraryDiscovery, let displaced = snapshot.upcoming { played += displaced }
        lease = observed
        try await extend(fresh, from: observed, history: history, player: player)
        if !fresh.continuous && !Task.isCancelled { lease = nil }
    }

    private func extend(_ fresh: DJPlan, from start: DJLineup, history: [DJEvent], player: any DJSetPlayer) async throws {
        var current = start
        repeat {
            activity = "Choosing what’s next…"
            let tracks: [DJTrack]
            do {
                if fresh.libraryDiscovery {
                    // Refill on each observed transition, never enqueue a whole browse page.
                    guard let next = try await libraryPick(fresh, in: current.room, history: history, player: player, excluding: played) else {
                        try Task.checkCancellation()
                        DJTrace.record("Set complete", "No more eligible tracks in the Roon library.")
                        lease = nil
                        return
                    }
                    tracks = [next]
                } else {
                    tracks = try await followups(fresh, in: current.room, history: history, player: player,
                                                 used: played, queued: current.upcoming ?? [])
                }
                try Task.checkCancellation()
            } catch {
                try Task.checkCancellation()
                lease = nil
                DJTrace.record("Choosing what’s next", error.localizedDescription)
                notice = "I couldn’t pick the next song. Use Search to add one."
                return
            }
            guard !tracks.isEmpty else {
                notice = "I couldn’t find another match. Try a different artist or style."
                lease = nil
                return
            }
            for hit in tracks {
                activity = "Queuing \(hit.title)…"
                do {
                    current = try await current.send(hit, enqueue: true, player: player)
                    try Task.checkCancellation()
                } catch {
                    try Task.checkCancellation()
                    lease = nil
                    DJTrace.record("Queue · \(hit.title)", error.localizedDescription)
                    notice = (error as? DJError)?.errorDescription ?? "Check the queue in \(start.room.name) for “\(hit.title)” before adding it again."
                    return
                }
                lease = current
                played.append(hit)
            }
        } while !fresh.libraryDiscovery && played.count < (fresh.count ?? 0)
    }

    public func needsObservation(_ room: DJRoom, force: Bool) -> Bool {
        guard task?.isCancelled != false, pending == nil, let lease else { return false }
        return force || !lease.samePlayer(room)
    }

    /// Called for a new observed recording or on foreground entry, never as a background timer.
    @discardableResult public func observe(_ room: DJRoom, history: [DJEvent], player: any DJSetPlayer,
                                          force: Bool = false) -> Task<Void, Never>? {
        guard needsObservation(room, force: force), let previous = lease, let plan else { return nil }
        return run("Checking the queue…") { [self] in
            do {
                let current = try await DJLineup.read(room, player: player)
                guard current.continues(previous) else {
                    lease = nil
                    notice = "Playback changed. I left the queue alone."
                    return
                }
                lease = current
                if plan.continuous && current.upcoming?.isEmpty == true {
                    try await extend(plan, from: current, history: history, player: player)
                }
            } catch {
                if !Task.isCancelled { lease = nil }
                throw error
            }
        }
    }
}
