import Foundation
import Observation

@MainActor protocol DJDirecting {
    func plan(_ request: String, previous: DJBrief?, room: DJRoom, history: [DJEvent], preferences: String) async throws -> DJPlan
    func resolve(_ recording: DJRecording, for plan: DJPlan, room: DJRoom, history: [DJEvent], player: any DJPlayer) async throws -> DJTrack?
    func more(for plan: DJPlan, room: DJRoom, history: [DJEvent], excluding: [DJTrack]) async throws -> [DJRecording]
    func rank(_ prompt: String) async throws -> Int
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
                        notice = error.localizedDescription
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
            let fresh = try await director.plan(text, previous: plan?.brief, room: room, history: history, preferences: preferences)
            try Task.checkCancellation()
            if case .question = fresh.intent {
                guard let track = room.current else { throw DJError("There’s no recording in this room to ask about.") }
                activity = "Checking recording details…"
                let answer = try await director.ask(text, about: track, facts: await facts())
                try Task.checkCancellation()
                notice = answer
                return
            }
            let propose: Bool
            let after: Bool
            switch fresh.intent {
            case .preview: propose = true; after = false
            case .afterCurrent: propose = previewOnly; after = true
            default: propose = previewOnly; after = false
            }
            if propose {
                let tracks = try await selections(fresh, in: room, history: history, player: player)
                try Task.checkCancellation()
                preview = tracks
                return
            }
            // A redirect revokes outstanding programming even if no new match can be found.
            let old = lease
            lease = nil
            plan = fresh
            played.removeAll()
            let snapshot = try await DJLineup.read(room, player: player)
            guard snapshot.samePlayer(room) else { throw DJError("The room changed while choosing music. Ask again.") }
            guard !after || (room.playing && room.canQueue && snapshot.upcoming != nil) else {
                throw DJError("Can’t verify what’s next in this room. Use Search to queue a track directly.")
            }
            let first = try await opener(fresh, in: room, history: history, player: player, excluding: snapshot.upcoming ?? [])
            try Task.checkCancellation()
            let start: @MainActor () async throws -> Void = { [weak self] in
                guard let self else { return }
                try await self.begin(fresh, first: first, after: after, snapshot: snapshot, history: history, player: player)
            }
            if after && snapshot.upcoming?.isEmpty == false {
                confirmation = "Other music is already queued. Append \(first.title) after it in \(room.name)?"
                pending = start
            } else if !after && snapshot.needsPermission(replacing: old) {
                let reason = snapshot.upcoming == nil ? "Can’t verify this queue." : "Other music is queued."
                confirmation = "\(reason) Replace it with \(first.title) in \(room.name)?"
                pending = start
            } else { try await start() }
            if let confirmation { DJTrace.record("Waiting for permission", confirmation) }
        }
    }

    private func libraryPick(_ plan: DJPlan, in room: DJRoom, history: [DJEvent], player: any DJPlayer,
                             excluding: [DJTrack]) async throws -> DJTrack? {
        guard let source = player as? any DJDiscoveryPlayer else {
            throw DJError("This player can’t browse the Roon library.")
        }
        return try await DJSelection(brief: plan.brief, room: room, history: history)
            .surprise(player: source, excluding: excluding, preferences: plan.preferences, rank: director.rank)
    }

    private func opener(_ plan: DJPlan, in room: DJRoom, history: [DJEvent], player: any DJPlayer,
                        excluding: [DJTrack] = []) async throws -> DJTrack {
        if plan.libraryDiscovery {
            guard let pick = try await libraryPick(plan, in: room, history: history, player: player, excluding: excluding) else {
                throw DJError("No other playable tracks in this Roon library. Search for a song or add music in Roon.")
            }
            return pick
        }
        for recording in plan.recordings {
            try Task.checkCancellation()
            if let hit = try await director.resolve(recording, for: plan, room: room, history: history, player: player) { return hit }
        }
        if plan.named == nil {
            let rejected = plan.recordings.map { DJTrack(id: "", title: $0.title, artist: $0.artist) }
            let alternatives = try await director.more(for: plan, room: room, history: history, excluding: rejected)
            for recording in alternatives {
                try Task.checkCancellation()
                if let hit = try await director.resolve(recording, for: plan, room: room, history: history, player: player) { return hit }
            }
        }
        throw DJError("No matching recording found in \(room.name). Try another artist or title.")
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
            let candidates = try await director.more(for: plan, room: room, history: history, excluding: tracks)
            let before = tracks.count
            for candidate in candidates {
                try Task.checkCancellation()
                guard let match = try await director.resolve(candidate, for: plan, room: room, history: history, player: player),
                      !tracks.contains(where: { DJLineup.matches($0, match) }) else { continue }
                tracks.append(match)
                if tracks.count == plan.count { break }
            }
            if plan.count == nil || tracks.count == before { break }
        }
        return tracks
    }

    private func begin(_ fresh: DJPlan, first: DJTrack, after: Bool, snapshot: DJLineup, history: [DJEvent],
                       player: any DJSetPlayer) async throws {
        activity = after ? "Queuing \(first.title)…" : "Starting \(first.title)…"
        let observed = try await snapshot.send(first, enqueue: after, player: player)
        try Task.checkCancellation()
        played = [first]
        guard fresh.continuous || (fresh.count ?? 1) > 1 else { return }
        guard observed.room.canQueue, observed.upcoming != nil else {
            notice = "Started \(first.title). This room can’t verify automatic queue updates."
            return
        }
        // Foreign rows are not ours even if the user agreed to append behind them.
        if after && snapshot.upcoming?.isEmpty == false {
            notice = "Queued \(first.title) after the existing music."
            return
        }
        lease = observed
        try await extend(fresh, from: observed, history: history, player: player)
    }

    private func extend(_ fresh: DJPlan, from start: DJLineup, history: [DJEvent], player: any DJSetPlayer) async throws {
        var current = start
        activity = "Choosing what’s next…"
        do {
            if fresh.libraryDiscovery {
                // Refill on each observed transition, never enqueue a whole browse page.
                guard let next = try await libraryPick(fresh, in: current.room, history: history, player: player, excluding: played) else {
                    DJTrace.record("Set complete", "No more eligible tracks in the Roon library.")
                    lease = nil
                    return
                }
                let updated = try await current.send(next, enqueue: true, player: player)
                try Task.checkCancellation()
                lease = updated
                played.append(next)
                return
            }
            while fresh.count.map({ played.count < $0 }) ?? true {
                let before = played.count
                let candidates = try await director.more(for: fresh, room: current.room, history: history, excluding: played)
                for candidate in candidates {
                    try Task.checkCancellation()
                    guard let hit = try await director.resolve(candidate, for: fresh, room: current.room, history: history, player: player),
                          !played.contains(where: { DJLineup.matches($0, hit) }) else { continue }
                    current = try await current.send(hit, enqueue: true, player: player)
                    try Task.checkCancellation()
                    lease = current
                    played.append(hit)
                    if played.count == fresh.count { break }
                }
                if before == played.count {
                    notice = "No more matching recordings found. The existing queue will keep playing."
                    lease = nil
                    break
                }
                if fresh.count == nil { break }
            }
        } catch {
            if !Task.isCancelled { lease = nil }
            throw error
        }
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
                    notice = "Playback changed. DJ left the queue alone."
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
