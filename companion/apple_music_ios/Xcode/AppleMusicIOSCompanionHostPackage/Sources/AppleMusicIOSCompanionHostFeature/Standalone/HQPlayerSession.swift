import Foundation
import HiPhiDJ
import Observation

struct HQPlayerScope: Hashable {
    let room: String
    let target: String

    init?(_ source: DJRoom) {
        guard let id = source.hqpTarget else { return nil }
        room = source.id
        target = id
    }

    func request(_ operation: String, _ fields: [String: Any] = [:]) -> [String: Any] {
        var request = fields
        request["op"] = operation
        request["room"] = room
        request["target"] = target
        return request
    }
}

struct HQPlayerRoute: Hashable {
    let scope: HQPlayerScope
    var question: String = ""
}

/// The pane never follows a pin change. Proposals carry the same source/target
/// identity as manual commands and have to survive a new read before approval.
@MainActor @Observable
final class HQPlayerSession {
    let scope: HQPlayerScope
    private let session: DJSession
    private(set) var snapshot: HQPlayerSnapshot?
    private(set) var profiles: [String] = []
    private(set) var profileIssue: String?
    private(set) var answer: HQPlayerAnswer?
    private(set) var activity: String?
    private(set) var receivedAt = Date()
    var error: String?
    let volume = VolumeBatch()
    private var revision = 0
    private var visible = false
    @ObservationIgnored private var inference: Task<HQPlayerAnswer, Error>?

    init(session: DJSession, scope: HQPlayerScope) {
        self.session = session
        self.scope = scope
    }

    var current: Bool { session.room.flatMap(HQPlayerScope.init) == scope && session.lanEnabled }
    var busy: Bool { activity != nil || session.busy }
    var hasWebLogin: Bool { !(session.settings.hqpUsername ?? "").isEmpty }

    func suspend() {
        visible = false
        revision += 1
        inference?.cancel()
        inference = nil
        volume.cancel()
        activity = nil
        answer = nil
    }

    func open(question: String) async {
        visible = true
        let choice = session.modelRevision
        await refresh()
        if !question.isEmpty, snapshot?.status.connected == true,
           session.modelAvailable, session.modelRevision == choice {
            await ask(question)
        }
    }

    func followPlayback() async {
        // Only refresh the pipeline when the room projections show a change.
        guard current, visible, !busy, let snapshot,
              let direct = session.rooms.first(where: { $0.id == scope.target }),
              snapshot.room.current != direct.current || snapshot.room.playing != direct.playing
                || (snapshot.room.outputID == direct.outputID && snapshot.room.volume != direct.volume) else { return }
        // The source’s projected volume can belong to an amplifier. Never copy
        // that gain or its range into HQPlayer, or reload the web profile list.
        let ticket = revision
        let lastRead = receivedAt
        do {
            let fresh = try await session.lan.hqpStatus(scope)
            try check(ticket)
            guard lastRead == receivedAt, !busy else { return }
            self.snapshot = fresh
            receivedAt = Date()
        } catch is CancellationError { return }
        catch {
            if lastRead == receivedAt, !busy, ticket == revision { self.snapshot = nil }
        }
    }

    private func check(_ ticket: Int) throws {
        try Task.checkCancellation()
        guard current, visible, revision == ticket else { throw CancellationError() }
    }

    private func perform(_ message: String, _ work: (Int) async throws -> Void) async {
        guard !busy, current, visible else { return }
        activity = message
        error = nil
        let ticket = revision
        defer { if revision == ticket { activity = nil } }
        do { try await work(ticket) }
        catch is CancellationError { return }
        catch { if current, revision == ticket { self.error = error.localizedDescription } }
    }

    private func read(_ ticket: Int, includeProfiles: Bool = false) async throws -> HQPlayerSnapshot {
        try check(ticket)
        let data: HQPlayerSnapshot
        do { data = try await session.lan.hqpStatus(scope) }
        catch {
            if revision == ticket { snapshot = nil }
            throw error
        }
        try check(ticket)
        snapshot = data
        receivedAt = Date()
        if includeProfiles {
            profiles = []
            profileIssue = nil
            if data.status.connected && hasWebLogin {
                do {
                    let names = try await session.lan.hqpProfiles(scope)
                    try check(ticket)
                    profiles = names
                } catch {
                    try check(ticket)
                    profileIssue = error.localizedDescription
                }
            }
        }
        return data
    }

    func refresh() async {
        await perform("Reading HQPlayer…") { ticket in
            _ = try await read(ticket, includeProfiles: true)
        }
    }

    func tools(_ state: HQPlayerSnapshot) throws -> HQPlayerTools {
        try HQPlayerTools(roomID: scope.room, target: scope.target, snapshot: state, profiles: profiles)
    }

    func clearAnswer() { answer = nil }

    func modelChanged() {
        inference?.cancel()
        answer = nil
    }

    func ask(_ query: String) async {
        let choice = session.modelRevision
        let model = session.dj.source
        await perform("Asking \(model.name)…") { ticket in
            answer = nil
            let latest = try await read(ticket)
            guard session.modelRevision == choice else { throw CancellationError() }
            let scoped = try tools(latest)
            // Runs as its own task so leaving the pane stops the model, not just ignores it.
            let work = Task { try await HQPlayerAssistant.ask(query, tools: scoped, model: model) }
            inference = work
            defer { if inference == work { inference = nil } }
            let reply: HQPlayerAnswer
            do { reply = try await work.value }
            catch {
                if session.modelRevision != choice || work.isCancelled { throw CancellationError() }
                throw error
            }
            guard session.modelRevision == choice else { throw CancellationError() }
            try check(ticket)
            answer = reply
        }
    }

    func apply(_ proposal: HQPlayerProposal) async {
        await perform("Checking HQPlayer…") { ticket in
            let latest = try await read(ticket, includeProfiles: proposal.action.loadsProfile)
            let action = try tools(latest).validate(proposal)
            try await send(action, ticket: ticket, recording: latest.room.current)
        }
    }

    func change(_ action: HQPlayerAction, recording: DJTrack? = nil) async {
        guard let snapshot else { return }
        if case .control(.seek, _) = action, recording != snapshot.room.current {
            error = "The recording changed. Choose a position in the new track."
            return
        }
        do { await apply(try tools(snapshot).propose(action)) }
        catch { self.error = error.localizedDescription }
    }

    private func send(_ action: HQPlayerAction, ticket: Int, recording: DJTrack? = nil) async throws {
        try check(ticket)
        answer = nil
        switch action {
        case .control(.mute, _), .control(.volumeSet, _), .load: volume.cancel()
        default: break
        }
        try await session.lan.applyHQPlayer(action, in: scope, recording: recording)
        try check(ticket)
        _ = try await read(ticket, includeProfiles: action.loadsProfile)
        await session.sampleRooms()
    }

    func adjust(_ steps: Int, in room: DJRoom) {
        guard steps != 0, let step = room.volumeStep, current, !busy else { return }
        let ticket = revision
        volume.tap(steps, in: room) { [weak self] id, count in
            guard let self, let latest = self.snapshot, latest.room.id == id,
                  latest.room.volumeStep == step, latest.room.outputID == room.outputID else { return }
            guard let current = latest.room.volume, let floor = latest.room.volumeMin,
                  let ceiling = latest.room.volumeMax else { return }
            let amount = min(abs(Double(count)) * step, count > 0 ? ceiling - current : current - floor)
            guard amount >= step else { return }
            let action = HQPlayerAction.control(count > 0 ? .volumeUp : .volumeDown, amount)
            let proposal = try self.tools(latest).propose(action)
            try await self.send(proposal.action, ticket: ticket)
        } onFailure: { [weak self] error in
            self?.error = error.localizedDescription
        }
    }
}

private extension HQPlayerAction {
    var loadsProfile: Bool {
        if case .load = self { true } else { false }
    }
}
