import Foundation
import HiPhiDJ
import SwiftUI
import UIKit

enum SelectionMode: Hashable { case mix, search, library, preview }

struct FavoriteTarget: Equatable {
    let roomID: String
    let track: DJTrack
    let profile: String
    let revision: Int

    var player: String { roomID.hasPrefix("roon:") ? "Roon" : "LMS" }

    init?(_ room: DJRoom?, library: LibraryStatus, listener: String, revision: Int) {
        guard let room, let track = room.current else { return nil }
        if room.id.hasPrefix("roon:") && library == .ready { profile = listener }
        else if room.id.hasPrefix("lms:") { profile = "server" }
        else { return nil }
        roomID = room.id
        self.track = track
        self.revision = revision
    }
}

enum FavoriteStatus {
    case loading, local
    case choose([RoonListener])
    case ready(TrackFavorite)
    case unavailable(String)
}

@MainActor
final class DJSession: ObservableObject {
    @Published private(set) var rooms: [DJRoom] = []
    @Published private(set) var selectedID = UserDefaults.standard.string(forKey: "dj.pinnedRoom")
    @Published private(set) var proposals: [DJTrack] = []
    @Published private(set) var message: String?
    @Published private(set) var busy = false
    @Published private(set) var refreshingRooms = false
    @Published private(set) var roomNotice: String?
    @Published private(set) var roonConnection: RoonConnection?
    @Published private(set) var approvalIssue: String?
    private var approvalTask: UIBackgroundTaskIdentifier = .invalid
    @Published private(set) var appleAuthorized = false
    @Published private(set) var musicIssue: String?
    @Published private(set) var roonListenerID = "" {
        didSet {
            guard oldValue != roonListenerID else { return }
            if room?.id.hasPrefix("roon:") == true { performance.end(); clearProposals() }
        }
    }
    private var enablingDeviceMusic = false
    @Published private(set) var lanEnabled = false
    @Published private(set) var settings = LANSettings()
    @Published private(set) var memory = ListeningMemory()
    @Published private(set) var amplifiers: Amplifiers?
    var room: DJRoom? { rooms.first { $0.id == selectedID } }
    var history: [DJEvent] { memory.events }
    @Published private(set) var modelAvailable = false
    @Published private(set) var modelName = DJModelSource.appleName
    /// Changes when the listener picks another model. Answers started before that are dropped.
    @Published private(set) var modelRevision = 0
    @Published private(set) var libraryStatus: LibraryStatus = .disabled
    @Published private(set) var transportPending = false
    @Published private(set) var favoritePending = false
    @Published private var favoriteRevision = 0
    private var favoriteRequest = 0
    @Published private var favoriteRead: (FavoriteTarget, FavoriteStatus)?
    var favoriteTarget: FavoriteTarget? {
        FavoriteTarget(room, library: libraryStatus, listener: roonListenerID, revision: favoriteRevision)
    }
    var favoriteStatus: FavoriteStatus {
        guard let target = favoriteTarget else { return .local }
        guard let (loaded, status) = favoriteRead, loaded == target else { return .loading }
        return status
    }
    @Published private(set) var activity = "Connecting…"
    private(set) var positionDate = Date()
    let volumeBatch = VolumeBatch()
    var preferences: String {
        get { UserDefaults.standard.string(forKey: "dj.preferences") ?? "" }
        set { UserDefaults.standard.set(newValue, forKey: "dj.preferences") }
    }

    let lan = LANPlayer()
    // A MusicKit grant (including one for remote pairing) is not a choice to
    // observe this device. Preserve an existing local pin across the upgrade.
    private let music = PhoneMusic(enabled: UserDefaults.standard.object(forKey: "dj.deviceMusic") as? Bool
        ?? (UserDefaults.standard.string(forKey: "dj.pinnedRoom") == "applemusic:iphone"))
    let dj: LocalDJ
    let models: DJModels
    let performance: DJPerformance
    private var reconcileOnReturn = false
    private var hydration: Task<Void, Never>?
    private var hydratedRoom: String?
    private var hydratedStatus: LibraryStatus?

    init() {
        let models = DJModels()
        let model = LocalDJ(source: models.source)
        self.models = models
        dj = model
        performance = DJPerformance(model: model)
        modelName = model.modelName
        models.onChange = { [weak self] interrupt in self?.applyModel(interrupt: interrupt) }
    }

    func chooseModel(_ choice: DJModelChoice) {
        models.select(choice)
    }

    private func applyModel(interrupt: Bool) {
        if interrupt {
            // No turn continues on a model the listener didn't choose.
            performance.interrupt()
            modelRevision += 1
        }
        dj.source = models.source
        modelName = dj.modelName
        modelAvailable = dj.isAvailable
    }
    private var loaded = false
    private var sampling = false
    private var generation = 0
    private var lastSave = Date.distantPast
    private var historyURL: URL?

    private func player(_ room: DJRoom) -> any DJSetPlayer {
        if room.id == "applemusic:iphone" { return music }
        return lan
    }

    private func load() async throws {
        let base = try FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask,
                                                appropriateFor: nil, create: true)
        var root = base.appendingPathComponent("LocalPlayers", isDirectory: true)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true,
            attributes: [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication])
        var attributes = URLResourceValues()
        attributes.isExcludedFromBackup = true
        try root.setResourceValues(attributes)
        // Set the root before any Rust workers exist. The engine never uses the bundle or cwd.
        setenv("CONFIG_DIR", root.path, 1)
        let file = root.appendingPathComponent("listening.json")
        historyURL = file
        if FileManager.default.fileExists(atPath: file.path) {
            memory = ListeningMemory(events: try JSONDecoder().decode([DJEvent].self, from: Data(contentsOf: file)))
        }
        let saved = try LANSettings.load()
        loaded = true
        if let stored = saved {
            settings = stored
            if stored.hasPlayers {
                try await lan.start(stored)
                lanEnabled = true
            }
        }
    }

    // The four-second timer only samples projections. A tap or pull is an explicit
    // network request and must not be lost if a sample is already in flight.
    func sampleRooms() async {
        guard !busy, !sampling else { return }
        let available = dj.isAvailable
        if modelAvailable != available { modelAvailable = available }
        if !loaded {
            busy = true
            do { try await load() } catch { message = error.localizedDescription }
            busy = false
        }
        await sample()
    }

    func refreshRooms() async {
        guard !busy else { return }
        refreshingRooms = true
        roomNotice = nil
        defer { refreshingRooms = false; refreshFavorite() }
        var receivedSnapshot = false
        await perform {
            if !loaded { try await load() }
            let revision = generation
            guard settings.roon else {
                if !lan.running && settings.hasOtherPlayers {
                    try await lan.start(settings)
                    lanEnabled = true
                }
                return
            }
            var status = try await lan.refreshRoon()
            guard generation == revision else { return }
            if status == .offline {
                // Resolve the saved identity before changing any working connection.
                // An unrelated Roon Server on a different Wi-Fi network is not ours.
                let server: RoonServer?
                if settings.roonHost.isEmpty {
                    let servers = try await lan.discoverRoon()
                    server = try settings.savedServer(in: servers)
                } else {
                    server = nil
                }
                guard generation == revision, !Task.isCancelled else { return }
                // Approval or a direct session may have arrived during discovery.
                let live = try await lan.roonConnection()
                guard generation == revision, !Task.isCancelled else { return }
                if live?.state != .authorizing && live?.state != .connected {
                    endSet()
                    proposals.removeAll()
                    amplifiers = nil
                    memory.interrupt()
                    defer { lanEnabled = lan.running }
                    try await lan.start(settings, server: server)
                }
                status = try await lan.refreshRoon()
            }
            guard generation == revision else { return }
            switch status {
            case .offline:
                roomNotice = "Couldn’t reach Roon Server. Check that it’s running on this network, then refresh rooms."
            case .authorizing:
                break // The live registration state drives the approval instructions.
            case .updated:
                receivedSnapshot = true
            }
        }
        guard message == nil, roomNotice == nil, !Task.isCancelled else { return }
        if receivedSnapshot && !rooms.contains(where: { $0.id.hasPrefix("roon:") }) {
            roomNotice = "No Roon rooms found. Check Settings → Audio in Roon."
        } else if receivedSnapshot || !settings.roon {
            message = rooms.isEmpty ? "No rooms found. Check your players and Wi-Fi." : nil
        }
    }

    private func sample() async {
        let revision = generation
        sampling = true
        defer { sampling = false }
        do {
            let local = try await lan.rooms()
            // Direct rooms can be live while the extension still awaits approval.
            let connection = settings.roon ? try await lan.roonConnection() : nil
            let phone = try await music.rooms()
            let status = settings.roon ? (try? await lan.libraryStatus()) ?? .unavailable : .disabled
            guard generation == revision, !Task.isCancelled else { return }
            if status != libraryStatus {
                libraryStatus = status
            }
            if roonConnection != connection {
                roonConnection = connection
                approvalIssue = nil
                if connection?.state == .authorizing { roomNotice = nil }
            }
            if appleAuthorized != !phone.isEmpty { appleAuthorized = !phone.isEmpty }
            if phone.isEmpty && selectedID == "applemusic:iphone" { unpin() }
            let fresh = local + phone
            if rooms != fresh {
                let pin = fresh.first { $0.id == selectedID }
                if pin?.current != room?.current || pin?.seekPosition != room?.seekPosition || pin?.playing != room?.playing {
                    positionDate = Date()
                }
                if pin?.id != room?.id || pin?.current != room?.current { favoriteRead = nil }
                if pin?.id != room?.id || pin?.outputID != room?.outputID { volumeBatch.cancel() }
                rooms = fresh
            }
            if roomNotice != nil && fresh.contains(where: { $0.id.hasPrefix("roon:") }) { roomNotice = nil }
            memory.observe(fresh)
            if let room {
                hydrate(room, status: status)
                if performance.needsObservation(room, force: reconcileOnReturn) {
                    performance.observe(room, history: memory.context(for: room.id), player: player(room),
                                        force: reconcileOnReturn)
                }
                reconcileOnReturn = false
            } else {
                endSet()
                proposals.removeAll()
            }
            if Date().timeIntervalSince(lastSave) >= 30 && !history.isEmpty { saveMemory() }
        } catch {
            guard generation == revision, !Task.isCancelled else { return }
            roonConnection = nil
            rooms = []
            endSet()
            proposals.removeAll()
            memory.interrupt()
            message = error.localizedDescription
        }
    }

    private func changeRoonApproval(_ label: String, action: () async throws -> Void) async {
        await perform(label) {
            roomNotice = nil
            approvalIssue = nil
            do { try await action() }
            catch { approvalIssue = error.localizedDescription }
        }
    }

    func requestRoonApprovalAgain() async {
        guard roonConnection?.state == .authorizing, roonConnection?.activeDirectID == nil else { return }
        await changeRoonApproval("Requesting approval…") { try await lan.retryRoonRegistration() }
    }

    func useDirectRoon(_ enabled: Bool, directID: String) async {
        guard let option = roonConnection?.directOption, option.id == directID, option.optedIn != enabled else { return }
        await changeRoonApproval(enabled ? "Connecting directly…" : "Stopping direct connection…") {
            try await lan.useDirectRoon(directID: directID, enabled: enabled, listener: roonListenerID)
        }
    }

    func chooseRoonListener(_ id: String) {
        guard id != roonListenerID else { return }
        guard let directID = roonConnection?.activeDirectID else {
            roonListenerID = id
            return
        }
        Task {
            guard roonConnection?.activeDirectID == directID else { return }
            await perform("Choosing Roon profile…") {
                try await lan.directRoonListener(directID: directID, listener: id)
                roonListenerID = id
            }
        }
    }

    // Switching to Roon on the same phone would otherwise suspend the pending
    // extension socket. Request only the finite grace period iOS grants.
    func keepApprovalAlive() {
        guard roonConnection?.state == .authorizing, approvalTask == .invalid else { return }
        approvalTask = UIApplication.shared.beginBackgroundTask(withName: "Roon approval") { [weak self] in
            self?.endApprovalTask()
        }
    }

    func endApprovalTask() {
        guard approvalTask != .invalid else { return }
        UIApplication.shared.endBackgroundTask(approvalTask)
        approvalTask = .invalid
    }

    func suspend() {
        refreshFavorite()
        performance.interrupt()
        models.releaseMemory()
        reconcileOnReturn = true
        hydration?.cancel()
        hydratedRoom = nil
        volumeBatch.cancel()
        generation += 1
        memory.interrupt()
        if !history.isEmpty { saveMemory() }
    }

    func select(_ room: DJRoom) {
        guard !busy, selectedID != room.id, rooms.contains(where: { $0.id == room.id }) else { return }
        endSet()
        hydration?.cancel()
        hydratedRoom = nil
        generation += 1
        volumeBatch.cancel()
        music.clearPreview()
        proposals.removeAll()
        positionDate = Date()
        selectedID = room.id
        hydrate(room, status: libraryStatus)
        UserDefaults.standard.set(room.id, forKey: "dj.pinnedRoom")
        message = nil
    }

    private func perform(_ label: String = "Connecting…", action: () async throws -> Void) async {
        guard !busy else { return }
        activity = label
        busy = true
        message = nil
        generation += 1
        do { try await action() }
        catch is CancellationError { message = "Interrupted. Check the current queue before trying again." }
        catch { message = error.localizedDescription }
        await sample()
        busy = false
    }

    private func unpin() {
        endSet()
        hydration?.cancel()
        hydratedRoom = nil
        generation += 1
        volumeBatch.cancel()
        clearProposals()
        selectedID = nil
        UserDefaults.standard.removeObject(forKey: "dj.pinnedRoom")
    }

    func connectApple() async {
        guard !busy, !enablingDeviceMusic else { return }
        enablingDeviceMusic = true
        defer { enablingDeviceMusic = false }
        musicIssue = nil
        do {
            try await music.enable()
            UserDefaults.standard.set(true, forKey: "dj.deviceMusic")
            generation += 1
            await sample()
            if let phone = rooms.first(where: { $0.id == "applemusic:iphone" }), selectedID == nil { select(phone) }
        } catch { musicIssue = error.localizedDescription }
    }

    func disableApple() async {
        music.disable()
        UserDefaults.standard.set(false, forKey: "dj.deviceMusic")
        musicIssue = nil
        appleAuthorized = false
        rooms.removeAll { $0.id == "applemusic:iphone" }
        if selectedID == "applemusic:iphone" { unpin() }
        else { generation += 1 }
        await sample()
    }

    func connectLAN(_ config: LANSettings, server: RoonServer? = nil) async -> Bool {
        await changeLAN(to: config, server: server)
    }

    func disconnectLAN() async -> Bool {
        await changeLAN(to: nil, server: nil)
    }

    private func changeLAN(to config: LANSettings?, server: RoonServer?) async -> Bool {
        guard !busy else { return false }
        let previous = settings
        let previousServer = lan.discoveredRoonServer
        let next = config ?? LANSettings()
        if loaded, config == previous, lan.running == next.hasPlayers,
           server == nil || (server?.host == previousServer?.host && server?.port == previousServer?.port &&
                              roonConnection?.state != .offline) {
            return true
        }

        var applied = false
        await perform(config == nil ? "Disconnecting…" : "Connecting…") {
            if !loaded {
                try await load()
                guard settings == previous else { throw DJError("Saved players finished loading. Try again.") }
            }
            let wasRunning = lan.running
            let resolvedServer = server ?? lan.discoveredRoonServer.flatMap { cached in
                next.roon && next.roonHost.isEmpty && next.roonServerID == cached.id ? cached : nil
            }

            func restore(after failure: any Error) async throws -> Never {
                do {
                    if wasRunning { try await lan.start(previous, server: previousServer) }
                    else { try await lan.stop() }
                } catch {
                    throw DJError("\(failure.localizedDescription) Couldn’t restore the previous local connection: \(error.localizedDescription)")
                }
                throw failure
            }

            endSet()
            resetProviderHistory()
            volumeBatch.cancel()
            roomNotice = nil
            proposals.removeAll()
            amplifiers = nil
            memory.interrupt()
            defer { lanEnabled = lan.running }
            do {
                if next.hasPlayers { try await lan.start(next, server: resolvedServer) }
                else { try await lan.stop() }
            } catch {
                if wasRunning && !lan.running { try await restore(after: error) }
                throw error
            }
            do { try LANSettings.save(config) }
            catch { try await restore(after: error) }

            if config == nil || next.roonServerID != previous.roonServerID ||
                next.roonCoreID != previous.roonCoreID || next.roonHost != previous.roonHost ||
                next.roonBrokerID != previous.roonBrokerID || next.roonPort != previous.roonPort {
                roonListenerID = ""
            }
            settings = next
            if config == nil, let selectedID, selectedID != "applemusic:iphone" { unpin() }
            applied = true
        }
        return applied
    }

    private func resetProviderHistory() {
        refreshFavorite()
        hydration?.cancel()
        hydratedRoom = nil
        memory = ListeningMemory(events: memory.events)
    }

    private func hydrate(_ room: DJRoom, status: LibraryStatus) {
        guard room.id != "applemusic:iphone", hydratedRoom != room.id || hydratedStatus != status else { return }
        hydration?.cancel()
        hydratedRoom = room.id
        hydratedStatus = status
        hydration = Task { [weak self, lan] in
            // Provider context is optional. An unavailable library never disables direct playback.
            let rows = try? await lan.history(in: room)
            guard !Task.isCancelled, self?.selectedID == room.id else { return }
            self?.memory.hydrate(rows ?? [], roomID: room.id)
        }
    }

    func endSet() {
        performance.end()
    }

    func requestMusic(_ text: String, preview: Bool = false) {
        guard let room, room.canSearch, !busy else { return }
        clearProposals()
        performance.request(text, in: room, history: memory.context(for: room.id), preferences: preferences,
                            player: player(room), previewOnly: preview) { [lan] in
            guard room.id.hasPrefix("roon:"), let details = try? await lan.details(in: room),
                  DJLineup.matches(details.track, room.current) else { return [] }
            var facts = details.credits.map { "Credit: \($0.name)" }
            if let label = details.label { facts.append("Label: \(label)") }
            if let year = details.year { facts.append("Released: \(year)") }
            facts += details.genres.map { "Genre: \($0)" }
            return facts
        }
    }

    func presentPreview() {
        proposals = performance.preview
        performance.clearPreview()
    }

    func search(_ query: String, mode: SelectionMode) async {
        guard let room, room.canSearch, mode == .mix || mode == .search else { return }
        await perform(mode == .search ? "Searching \(room.name)…" : "Choosing music for \(room.name)…") {
            clearProposals()
            let revision = generation
            let engine = player(room)
            let picks: [DJTrack]
            if mode == .mix {
                picks = try await dj.mix(query, room: room, history: memory.context(for: room.id), player: engine)
            } else { picks = try await engine.search(query, in: room) }
            guard revision == generation, self.room?.id == room.id else { return }
            proposals = picks
            if picks.isEmpty { message = "No matches in \(room.name). Try another title or artist." }
        }
    }

    func clearProposals() {
        music.clearPreview()
        proposals.removeAll()
        message = nil
    }

    func remove(_ track: DJTrack) {
        proposals.removeAll { $0.id == track.id }
        if proposals.isEmpty { clearProposals() }
    }

    func play(_ tracks: [DJTrack], enqueue: Bool) async {
        let validIDs = Set(proposals.map(\.id))
        guard let room, !tracks.isEmpty, tracks.allSatisfy({ !$0.id.isEmpty && validIDs.contains($0.id) }),
              room.canQueue || (!enqueue && tracks.count == 1) else { return }
        endSet()
        await perform("Sending music to \(room.name)…") {
            let revision = generation
            let engine = player(room)
            var sent = 0
            do {
                for track in tracks {
                    guard revision == generation, self.room?.id == room.id else { throw CancellationError() }
                    try await engine.play(track, in: room, enqueue: enqueue || sent > 0, matching: nil)
                    sent += 1
                }
                message = "Sent \(sent) \(sent == 1 ? "track" : "tracks") to \(room.name)."
            } catch {
                if sent == 0 { throw error }
                message = "Sent \(sent) of \(tracks.count) to \(room.name). \(error.localizedDescription)"
            }
            let sentIDs = Set(tracks.prefix(sent).map(\.id))
            proposals.removeAll { sentIDs.contains($0.id) }
            if proposals.isEmpty { music.clearPreview() }
        }
    }

    func control(_ action: DJAction) async {
        guard let room, !transportPending else { return }
        performance.interrupt()
        transportPending = true
        defer { transportPending = false }
        do { try await player(room).control(action, in: room) }
        catch { if selectedID == room.id { message = error.localizedDescription } }
        await sample()
    }

    func adjust(_ steps: Int, in room: DJRoom) {
        guard steps != 0, room.id == selectedID else { return }
        volumeBatch.tap(steps, in: room) { [weak self] id, delta in
            guard let self, self.room?.id == id, self.room?.outputID == room.outputID else { return }
            try await self.lan.adjust(roomID: id, output: room.outputID, steps: delta)
            await self.sample()
        } onFailure: { [weak self] error in
            self?.message = error.localizedDescription
        }
    }

    func seek(_ seconds: Double, in room: DJRoom) async {
        guard room.canSeek, selectedID == room.id, self.room?.current == room.current else { return }
        do {
            if room.id == "applemusic:iphone" { try music.seek(seconds, in: room) }
            else { try await lan.seek(Int(seconds), in: room) }
        } catch { message = error.localizedDescription }
        await sample()
    }

    func pairHQPlayer(_ instance: String?, in source: DJRoom) async {
        guard room?.id == source.id, room?.hqpTarget == source.hqpTarget, settings.hqplayer else { return }
        await perform(instance == nil ? "Unpairing HQPlayer…" : "Pairing HQPlayer…") {
            try await lan.pairHQPlayer(instance, in: source)
        }
    }

    func loadAmplifiers() async {
        await perform("Finding amplifiers…") { amplifiers = try await lan.inventory() }
    }

    func link(_ id: String?) async {
        guard let room, settings.devices else { return }
        await perform("Updating amplifier…") {
            volumeBatch.cancel()
            try await lan.link(id, in: room)
            amplifiers = try await lan.inventory()
        }
    }

    func refreshFavorite() {
        favoriteRevision += 1
        favoriteRead = nil
    }

    func loadFavorite() async {
        guard let target = favoriteTarget, let room, !favoritePending else { return }
        favoriteRequest += 1
        let request = favoriteRequest
        let state: FavoriteStatus
        do {
            let result = try await lan.favorite(in: room, profile: target.profile, action: .status)
            state = .ready(result)
        } catch where error.localizedDescription == "Choose a Roon profile in Library." {
            guard !Task.isCancelled, target == favoriteTarget else { return }
            let profiles = (try? await lan.listeners(in: room)) ?? []
            state = profiles.isEmpty ? .unavailable("Couldn’t load Roon profiles.") : .choose(profiles)
        } catch where error.localizedDescription == "LMS Favorites only supports local tracks." {
            state = .local
        } catch {
            state = .unavailable(error.localizedDescription)
        }
        guard !Task.isCancelled, target == favoriteTarget, request == favoriteRequest else { return }
        favoriteRead = (target, state)
    }

    func toggleFavorite(_ item: TrackFavorite, for target: FavoriteTarget) async {
        guard target == favoriteTarget, let room, !favoritePending, item.banned != true,
              case .ready(let displayed) = favoriteStatus, displayed == item else { return }
        // A concurrent status read must not overwrite the write's readback.
        favoriteRequest += 1
        favoritePending = true
        message = nil
        defer {
            favoritePending = false
            if target != favoriteTarget && target.revision == favoriteRevision { refreshFavorite() }
        }
        do {
            let result = try await lan.favorite(in: room, profile: item.profile, action: item.favorite ? .remove : .add)
            guard target == favoriteTarget else { return }
            favoriteRead = (target, .ready(result))
            if result.favorite {
                memory.rate(.like, track: target.track, roomID: room.id)
            } else {
                memory.removeLike(track: target.track, roomID: room.id)
            }
            saveMemory()
        } catch {
            guard target == favoriteTarget else { return }
            message = error.localizedDescription
            // A missing receipt isn't permission to send the change again.
            refreshFavorite()
        }
    }

    func rate(_ feedback: DJFeedback, in displayed: DJRoom) {
        guard let room, let current = room.current, room.id == displayed.id, current == displayed.current else { return }
        if feedback == .like {
            guard case .local = favoriteStatus else { return }
        }
        memory.rate(feedback, track: current, roomID: room.id)
        switch feedback {
        case .like: message = "Liked in DJ: \(current.title)"
        case .dislike: message = "Disliked “\(current.title)”."
        case .skip: message = "Marked “\(current.title)” as skipped."
        }
        saveMemory()
    }

    func forgetHistory() {
        endSet()
        hydration?.cancel()
        memory = ListeningMemory()
        message = nil
        saveMemory()
    }

    private func saveMemory() {
        guard let historyURL else { return }
        do {
            try JSONEncoder().encode(history).write(to: historyURL, options: [.atomic, .completeFileProtection])
            lastSave = Date()
        } catch { message = "Couldn’t save listening history. \(error.localizedDescription)" }
    }
}
