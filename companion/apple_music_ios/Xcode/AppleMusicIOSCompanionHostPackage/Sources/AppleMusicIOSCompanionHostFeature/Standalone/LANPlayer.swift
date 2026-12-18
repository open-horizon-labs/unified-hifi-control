import Foundation
import HiPhiDJ
import Network
import PhoneBridge
import Security
import os

struct TrackFavorite: Decodable, Equatable {
    let profile: String
    let favorite: Bool
    let banned: Bool?
}

struct RoonConnection: Decodable, Equatable {
    enum State: String, Decodable { case connecting, authorizing, connected, offline }
    struct DirectOption: Equatable {
        enum Status: String, Decodable { case available, connecting, ready, unavailable }
        let id: String
        let status: Status
        var optedIn: Bool { status != .available }
    }

    let state: State
    let server: String?
    let `extension`: String?
    private let directID: String?
    private let direct: DirectOption.Status?

    var directOption: DirectOption? {
        guard state == .authorizing, let directID, !directID.isEmpty, let direct else { return nil }
        return DirectOption(id: directID, status: direct)
    }

    var activeDirectID: String? {
        guard let option = directOption, option.optedIn else { return nil }
        return option.id
    }

    var waitingForRooms: Bool { state == .authorizing && directOption?.status != .ready }
}

struct RoonServer: Decodable, Identifiable {
    let id: String
    let name: String
    let host: String
    let port: UInt16
}

struct LANSettings: Codable, Equatable {
    var roon = false, lms = false, musicAssistant = false, openhome = false, upnp = false
    var hqplayer = false, devices = false, maTLS = true
    // Absent on older installations, which retain their explicit address.
    var roonServerID: String?
    var roonLibraryEnabled: Bool?
    var roonCoreID = "", roonBrokerID = ""
    var roonHost = "", roonPort = "9330", lmsHost = "", lmsPort = "9000", lmsUser = "", lmsPassword = ""
    var maHost = "", maPort = "8095", maToken = ""
    var hqpHost = "", hqpPort = "4321"
    // Optional so existing Keychain entries still decode.
    var hqpWebPort: String?
    var hqpUsername: String?
    var hqpPassword: String?

    enum Player: CaseIterable, Hashable { case roon, lms, musicAssistant, discovery, hqplayer }

    var hasRoonLibrary: Bool { roonLibraryEnabled ?? !roonCoreID.isEmpty }
    var knownRoonServerID: String? {
        roonServerID ?? (roonHost.isEmpty && !roonCoreID.isEmpty ? roonCoreID : nil)
    }

    static func automaticRoonChoice(from servers: [RoonServer], knownID: String?) -> RoonServer? {
        guard servers.count == 1, let server = servers.first,
              knownID == nil || server.id == knownID else { return nil }
        return server
    }

    func changedCredentialEndpoints(from old: Self) -> Set<Player> {
        func sameHost(_ lhs: String, _ rhs: String) -> Bool {
            lhs.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() ==
                rhs.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        }
        var changed: Set<Player> = []
        if lms && (!old.lmsUser.isEmpty || !old.lmsPassword.isEmpty) &&
            (!sameHost(lmsHost, old.lmsHost) || UInt16(lmsPort) != UInt16(old.lmsPort)) {
            changed.insert(.lms)
        }
        if musicAssistant && !old.maToken.isEmpty &&
            (!sameHost(maHost, old.maHost) || UInt16(maPort) != UInt16(old.maPort) || maTLS != old.maTLS) {
            changed.insert(.musicAssistant)
        }
        if hqplayer && (!(old.hqpUsername ?? "").isEmpty || !(old.hqpPassword ?? "").isEmpty) &&
            (!sameHost(hqpHost, old.hqpHost) || UInt16(hqpPort) != UInt16(old.hqpPort) ||
                UInt16(hqpWebPort ?? "8088") != UInt16(old.hqpWebPort ?? "8088")) {
            changed.insert(.hqplayer)
        }
        return changed
    }

    mutating func clearCredentials(for players: Set<Player>) {
        if players.contains(.lms) { lmsUser = ""; lmsPassword = "" }
        if players.contains(.musicAssistant) { maToken = "" }
        if players.contains(.hqplayer) { hqpUsername = nil; hqpPassword = nil }
    }

    mutating func restoreCredentialPlayers(_ players: Set<Player>, from saved: Self) {
        if players.contains(.lms) {
            (lms, lmsHost, lmsPort, lmsUser, lmsPassword) =
                (saved.lms, saved.lmsHost, saved.lmsPort, saved.lmsUser, saved.lmsPassword)
        }
        if players.contains(.musicAssistant) {
            (musicAssistant, maHost, maPort, maTLS, maToken) =
                (saved.musicAssistant, saved.maHost, saved.maPort, saved.maTLS, saved.maToken)
        }
        if players.contains(.hqplayer) {
            (hqplayer, hqpHost, hqpPort, hqpWebPort, hqpUsername, hqpPassword) =
                (saved.hqplayer, saved.hqpHost, saved.hqpPort, saved.hqpWebPort, saved.hqpUsername, saved.hqpPassword)
        }
    }

    // Apply only complete edits for this player. Disabled or incomplete players
    // must not overwrite saved endpoints and logins when a different player saves.
    mutating func complete(_ player: Player, from edit: Self, manualRoon: Bool, collections: Bool,
                           server: RoonServer?) throws {
        func trimmed(_ value: String) -> String { value.trimmingCharacters(in: .whitespacesAndNewlines) }
        func port(_ value: String, _ name: String) throws -> String {
            guard let number = UInt16(trimmed(value)), number > 0 else {
                throw DJError("Enter a port between 1 and 65535 for \(name).")
            }
            return String(number)
        }
        func hostname(_ value: String, _ name: String) throws -> String {
            let host = trimmed(value)
            let ipv6 = host.hasPrefix("[") && host.hasSuffix("]") &&
                IPv6Address(String(host.dropFirst().dropLast())) != nil
            let plain = !host.isEmpty && host.utf8.allSatisfy {
                (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) ||
                    $0 == 45 || $0 == 46 || $0 == 95
            }
            guard ipv6 || plain else { throw DJError("Enter a host name or IP address for \(name).") }
            return host
        }
        func login(_ user: String, _ password: String, _ name: String) throws {
            guard user.isEmpty == password.isEmpty else {
                throw DJError("Enter both the username and password for \(name), or leave both blank.")
            }
        }
        switch player {
        case .roon:
            guard edit.roon else { roon = false; return }
            let host: String
            let control: String
            let core: String
            let broker: String
            let savedServerID = knownRoonServerID
            var serverID = savedServerID
            if manualRoon {
                host = trimmed(edit.roonHost)
                guard IPv4Address(host) != nil || IPv6Address(host) != nil else {
                    throw DJError("Enter the Roon Server IP address.")
                }
                control = try port(edit.roonPort, "Roon")
                core = collections ? trimmed(edit.roonCoreID) : roonCoreID
                if !collections { broker = roonBrokerID }
                else if UUID(uuidString: core) != nil && core != roonCoreID { broker = "" }
                else { broker = trimmed(edit.roonBrokerID) }
            } else {
                guard let id = server?.id ?? (roon && roonHost.isEmpty ? savedServerID : nil) else {
                    throw DJError("Find a Roon Server or enter its address manually.")
                }
                host = ""
                control = "9330"
                core = id
                broker = id == roonCoreID ? roonBrokerID : ""
                serverID = id
            }
            if collections {
                let validBroker = broker.utf8.count == 32 &&
                    broker.utf8.allSatisfy { (48...57).contains($0) || (65...70).contains($0) || (97...102).contains($0) }
                guard !core.isEmpty, broker.isEmpty ? UUID(uuidString: core) != nil : validBroker else {
                    throw DJError("Enter a paired Roon Core ID and a 32-digit hexadecimal broker ID if required.")
                }
            }
            roon = true
            roonHost = host
            roonPort = control
            roonServerID = serverID
            roonCoreID = core
            roonBrokerID = broker
            if collections != hasRoonLibrary { roonLibraryEnabled = collections }
        case .lms:
            guard edit.lms else { lms = false; return }
            let host = try hostname(edit.lmsHost, "LMS")
            let control = try port(edit.lmsPort, "LMS")
            try login(edit.lmsUser, edit.lmsPassword, "LMS")
            lms = true
            lmsHost = host
            lmsPort = control
            lmsUser = edit.lmsUser
            lmsPassword = edit.lmsPassword
        case .musicAssistant:
            guard edit.musicAssistant else { musicAssistant = false; return }
            let host = try hostname(edit.maHost, "Music Assistant")
            let control = try port(edit.maPort, "Music Assistant")
            musicAssistant = true
            maHost = host
            maPort = control
            maTLS = edit.maTLS
            maToken = edit.maToken
        case .discovery:
            openhome = edit.openhome
            upnp = edit.upnp
            devices = edit.devices
        case .hqplayer:
            guard edit.hqplayer else { hqplayer = false; return }
            let host = try hostname(edit.hqpHost, "HQPlayer")
            let control = try port(edit.hqpPort, "HQPlayer")
            let web = try port(edit.hqpWebPort ?? "8088", "HQPlayer web access")
            try login(edit.hqpUsername ?? "", edit.hqpPassword ?? "", "HQPlayer")
            hqplayer = true
            hqpHost = host
            hqpPort = control
            hqpWebPort = web == "8088" && hqpWebPort == nil ? nil : web
            hqpUsername = edit.hqpUsername.flatMap { $0.isEmpty ? nil : $0 }
            hqpPassword = edit.hqpPassword.flatMap { $0.isEmpty ? nil : $0 }
        }
    }

    var hasOtherPlayers: Bool { lms || musicAssistant || openhome || upnp || hqplayer || devices }
    var hasPlayers: Bool { roon || hasOtherPlayers }

    func savedServer(in servers: [RoonServer]) throws -> RoonServer {
        guard let id = knownRoonServerID, let saved = servers.first(where: { $0.id == id }) else {
            throw DJError("Couldn’t reach Roon Server. Check Wi-Fi or choose another server in Local network settings.")
        }
        return saved
    }

    func configuration(server: RoonServer? = nil) throws -> [String: Any] {
        guard var object = try JSONSerialization.jsonObject(with: JSONEncoder().encode(self)) as? [String: Any] else {
            throw DJError("Couldn’t read player settings.")
        }
        for (key, enabled) in [("roonPort", roon && !roonHost.isEmpty), ("lmsPort", lms), ("maPort", musicAssistant), ("hqpPort", hqplayer)] {
            guard enabled else { object.removeValue(forKey: key); continue }
            guard let value = object[key] as? String, let port = UInt16(value), port > 0 else {
                throw DJError("Enter a port between 1 and 65535 for each enabled player.")
            }
            object[key] = port
        }
        if hqplayer {
            guard let port = UInt16(hqpWebPort ?? "8088"), port > 0 else {
                throw DJError("Enter an HQPlayer web port between 1 and 65535.")
            }
            object["hqpWebPort"] = port
        }
        if !hqplayer || (hqpUsername ?? "").isEmpty {
            object.removeValue(forKey: "hqpUsername")
            object.removeValue(forKey: "hqpPassword")
        }
        if !hqplayer { object.removeValue(forKey: "hqpWebPort") }
        object.removeValue(forKey: "roonLibraryEnabled")
        if !hasRoonLibrary {
            object.removeValue(forKey: "roonCoreID")
            object.removeValue(forKey: "roonBrokerID")
        }
        if !roonHost.isEmpty { object.removeValue(forKey: "roonServerID") }
        if let server, roon, roonHost.isEmpty, server.id == roonServerID {
            object["roonHost"] = server.host
            object["roonPort"] = Int(server.port)
        }
        return object
    }

    private static var key: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: "com.openhorizon.uhc.dj",
         kSecAttrAccount as String: "local-players"]
    }

    static func load() throws -> LANSettings? {
        var query = key
        query[kSecReturnData as String] = true
        var value: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &value)
        if status == errSecItemNotFound { return nil }
        if status == errSecInteractionNotAllowed { throw DJError("Unlock the device to load player settings.") }
        guard status == errSecSuccess, let data = value as? Data else {
            throw DJError("Couldn’t load your saved players from Keychain.")
        }
        return try JSONDecoder().decode(Self.self, from: data)
    }

    static func save(_ settings: LANSettings?) throws {
        var status: OSStatus
        if let settings {
            let attributes: [String: Any] = [kSecValueData as String: try JSONEncoder().encode(settings),
                                             kSecAttrAccessible as String: kSecAttrAccessibleWhenUnlockedThisDeviceOnly]
            status = SecItemUpdate(key as CFDictionary, attributes as CFDictionary)
            if status == errSecItemNotFound {
                status = SecItemAdd(key.merging(attributes) { _, value in value } as CFDictionary, nil)
            }
        } else {
            status = SecItemDelete(key as CFDictionary)
            if status == errSecItemNotFound { return }
        }
        guard status == errSecSuccess else { throw DJError("Couldn’t save player settings in Keychain.") }
    }
}

struct Amplifiers: Decodable {
    struct Device: Decodable, Identifiable {
        let device_id: String
        let name: String
        let model: String
        var id: String { device_id }
    }
    struct Link: Decodable { let zone_id: String; let device_id: String }
    let devices: [Device]
    let links: [Link]
}

@MainActor
final class LANPlayer: DJDiscoveryPlayer {
    private static let worker = DispatchQueue(label: "com.openhorizon.uhc.dj.engine", qos: .userInitiated)
    private static let reads = DispatchQueue(label: "com.openhorizon.uhc.dj.read", qos: .userInitiated, attributes: .concurrent)
    private struct Response<T: Decodable>: Decodable { let data: T?; let error: String? }
    private struct Empty: Decodable { }
    private struct StartStatus: Decodable { let roonIssue: String? }
    private(set) var running = false
    private(set) var roonIssue: String?
    private(set) var discoveredRoonServer: RoonServer?

    private func call<T: Decodable>(_ request: [String: Any], as: T.Type) async throws -> T? {
        let input = try JSONSerialization.data(withJSONObject: request)
        let queue: DispatchQueue
        switch request["op"] as? String {
        case "favoriteCurrent" where request["action"] as? String == "status":
            queue = Self.reads
        case "artwork", "details", "queue", "profiles", "albums", "catalog", "search", "discovery", "rooms", "libraryStatus", "history",
             "roonConnection", "hqpStatus", "hqpProfiles":
            queue = Self.reads
        default: queue = Self.worker
        }
        let result = try await Self.dispatch(enqueue: { queue.async(execute: $0) }) {
            String(decoding: input, as: UTF8.self).withCString { pointer in
                let output = uhc_phone_call(pointer)
                defer { uhc_phone_free(output) }
                return Data(bytes: output, count: strlen(output))
            }
        }
        let response = try JSONDecoder().decode(Response<T>.self, from: result)
        if let error = response.error { throw Self.issue(error, for: request) }
        return response.data
    }

    // The embedded bridge keeps MCP's text envelope. Translate it here, before
    // it reaches either a DJ turn or a manual control. Keep local preflight
    // errors (including room, profile and queue changes) distinct from writes.
    static func issue(_ detail: String, for request: [String: Any]) -> DJError {
        let operation = request["op"] as? String
        let fromTool = detail.hasPrefix("Error: ")
        let message: String
        switch operation {
        case "play", "playCatalog":
            if detail.hasPrefix("Error: Play error") || detail.hasPrefix("Roon did not confirm playback") {
                let enqueue = request["enqueue"] as? Bool == true
                return DJError(enqueue ? "Check the queue before adding this again." : "Check Now Playing before trying again.",
                               playerReply: detail, unconfirmedWrite: true)
            }
            guard fromTool else { return DJError(detail) }
            message = detail.hasPrefix("Error: ref is unknown or expired")
                ? "This selection expired. Search again in the pinned room."
                : "The player couldn’t use that selection. Choose another track or album."
        case "search", "catalog":
            message = "I couldn’t search this player. Check the connection and try again."
        case "discovery", "albums", "profiles":
            message = "I couldn’t open the Roon library. Check that Roon is connected."
        case "favoriteCurrent":
            if detail == "Choose a Roon profile in Library." || detail == "LMS Favorites only supports local tracks." ||
                detail == "This track is banned in Roon." || detail.hasPrefix("The track changed.") { return DJError(detail) }
            let player = (request["room"] as? String)?.hasPrefix("lms:") == true ? "LMS" : "Roon"
            message = request["action"] as? String == "status"
                ? "Couldn’t read \(player) Favorites."
                : "Check \(player) Favorites. The player didn’t confirm the change."
        case "mark" where fromTool:
            message = "I couldn’t confirm the library change. Refresh from Roon before trying again."
        case "queue":
            message = "I couldn’t read the queue. Refresh the room and try again."
        case "control" where fromTool:
            message = "The player didn’t confirm the change. Check Now Playing."
        case "volume" where fromTool:
            message = "Check the volume on the player before adjusting it again."
        default:
            return DJError(detail)
        }
        return DJError(message, playerReply: detail)
    }

    nonisolated static func dispatch<Value: Sendable>(
        enqueue: @Sendable (@escaping @Sendable () -> Void) -> Void,
        _ operation: @escaping @Sendable () -> Value
    ) async throws -> Value {
        let cancelled = OSAllocatedUnfairLock(initialState: false)
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                enqueue {
                    // Check on the worker, not just when queuing. Once Rust owns
                    // the request, unwind normally; a write already sent cannot be retried.
                    if cancelled.withLock({ $0 }) { continuation.resume(throwing: CancellationError()) }
                    else { continuation.resume(returning: operation()) }
                }
            }
        } onCancel: {
            cancelled.withLock { $0 = true }
        }
    }

    func discoverRoon() async throws -> [RoonServer] {
        try await call(["op": "discoverRoon"], as: [RoonServer].self) ?? []
    }

    func start(_ settings: LANSettings, server: RoonServer? = nil) async throws {
        let config = try settings.configuration(server: server)
        try await stop()
        let status = try await call(["op": "start", "config": config], as: StartStatus.self)
        roonIssue = status?.roonIssue
        discoveredRoonServer = server
        running = true
    }

    func stop() async throws {
        if running {
            _ = try await call(["op": "stop"], as: Empty.self)
            running = false
            roonIssue = nil
            discoveredRoonServer = nil
        }
    }

    enum RoonRefresh: String, Decodable {
        case updated, authorizing, offline
    }

    func roonConnection() async throws -> RoonConnection? {
        guard running, roonIssue == nil else { return nil }
        return try await call(["op": "roonConnection"], as: RoonConnection.self)
    }

    func retryRoonRegistration() async throws {
        _ = try await call(["op": "retryRoonRegistration"], as: Empty.self)
    }

    func useDirectRoon(directID: String, enabled: Bool, listener: String) async throws {
        var request: [String: Any] = ["op": "useDirectRoon", "directID": directID, "enabled": enabled]
        if enabled { request["listener"] = listener }
        _ = try await call(request, as: Empty.self)
    }

    func directRoonListener(directID: String, listener: String) async throws {
        _ = try await call(["op": "directRoonListener", "directID": directID, "listener": listener], as: Empty.self)
    }

    func refreshRoon() async throws -> RoonRefresh {
        guard running else { return .offline }
        guard let status = try await call(["op": "refreshRoon"], as: RoonRefresh.self) else {
            throw DJError("Roon didn’t return a refresh status.")
        }
        return status
    }

    func rooms() async throws -> [DJRoom] {
        guard running else { return [] }
        return try await call(["op": "rooms"], as: [DJRoom].self) ?? []
    }

    func history(in room: DJRoom) async throws -> [DJHistoryRow] {
        try await call(["op": "history", "room": room.id], as: [DJHistoryRow].self) ?? []
    }

    func upcoming(in room: DJRoom) async throws -> [DJTrack]? {
        guard room.canReadQueue else { return nil }
        var result = [DJTrack]()
        var offset = 0
        while true {
            try Task.checkCancellation()
            let page = try await queue(in: room, offset: offset)
            if page.partial { return nil }
            result += page.items.map {
                DJTrack(id: "", title: $0.title, artist: $0.artist ?? "", album: $0.album, duration: $0.duration)
            }
            guard let next = page.next else { break }
            guard next > offset else { return nil }
            offset = next
        }
        if result.isEmpty { return room.playing ? nil : [] }
        guard let current = room.current,
              let index = result.firstIndex(where: { DJLineup.matches($0, current) }) else { return nil }
        // Roon starts at the current item. Some players include played rows too.
        guard index == 0 || !room.id.hasPrefix("roon:") else { return nil }
        return Array(result.dropFirst(index + 1))
    }

    func discovery(in room: DJRoom, offset: Int?) async throws -> DJDiscoveryPage {
        var request: [String: Any] = ["op": "discovery", "room": room.id]
        if let offset { request["offset"] = offset }
        guard let page = try await call(request, as: DJDiscoveryPage.self) else {
            throw DJError("Roon didn’t return its track list.")
        }
        return page
    }

    func search(_ query: String, in room: DJRoom) async throws -> [DJTrack] {
        try Task.checkCancellation()
        return try await call(["op": "search", "room": room.id, "query": query], as: [DJTrack].self) ?? []
    }

    func play(_ track: DJTrack, in room: DJRoom, enqueue: Bool, matching: DJLineup?) async throws {
        try Task.checkCancellation()
        try await sendSelection(in: room, profile: nil, item: track.id, enqueue: enqueue, matching: matching)
    }

    func control(_ action: DJAction, in room: DJRoom) async throws {
        _ = try await call(["op": "control", "room": room.id, "action": action.rawValue], as: Empty.self)
    }

    func adjust(roomID: String, output: String?, steps: Int) async throws {
        var request: [String: Any] = ["op": "volume", "room": roomID, "steps": steps]
        request["outputID"] = output
        _ = try await call(request, as: Empty.self)
    }

    private func recordingGuard(_ current: DJTrack?) throws -> [String: Any] {
        guard let current else { throw DJError("No track in this room.") }
        var track: [String: Any] = ["title": current.title, "artist": current.artist]
        track["album"] = current.album
        track["artworkKey"] = current.artworkKey
        track["duration"] = current.duration
        return track
    }

    func seek(_ seconds: Int, in room: DJRoom) async throws {
        _ = try await call(["op": "control", "room": room.id,
                            "action": ["seek": ["seconds": seconds, "track": try recordingGuard(room.current)]]], as: Empty.self)
    }

    func artwork(_ key: String, in room: DJRoom) async throws -> Data? {
        let text = try await call(["op": "artwork", "room": room.id, "key": key], as: String.self)
        return text.flatMap { Data(base64Encoded: $0) }
    }

    func details(in room: DJRoom) async throws -> PlayingDetails? {
        try await call(["op": "details", "room": room.id], as: PlayingDetails.self)
    }

    func queue(in room: DJRoom, offset: Int) async throws -> QueuePage {
        guard let page = try await call(["op": "queue", "room": room.id, "offset": offset], as: QueuePage.self)
            else { throw DJError("The player didn’t return a queue.") }
        return page
    }

    func libraryStatus() async throws -> LibraryStatus {
        guard running else { return .disabled }
        return try await call(["op": "libraryStatus"], as: LibraryStatus.self) ?? .unavailable
    }

    func listeners(in room: DJRoom) async throws -> [RoonListener] {
        try await call(["op": "profiles", "room": room.id], as: [RoonListener].self) ?? []
    }

    func albums(in room: DJRoom, profile: String, shelf: RoonShelf, offset: Int) async throws -> RoonAlbums {
        guard let page = try await call(["op": "albums", "room": room.id, "profile": profile,
                                        "shelf": shelf.rawValue, "offset": offset], as: RoonAlbums.self) else {
            throw DJError("Couldn’t load this collection from Roon.")
        }
        return page
    }

    func catalog(in room: DJRoom, profile: String, query: String) async throws -> RoonAlbums {
        guard let page = try await call(["op": "catalog", "room": room.id, "profile": profile,
                                        "query": query], as: RoonAlbums.self)
            else { throw DJError("Roon didn’t return a catalog.") }
        return page
    }

    func sendSelection(in room: DJRoom, profile: String?, item: String, enqueue: Bool, matching: DJLineup?) async throws {
        var request: [String: Any] = ["op": profile == nil ? "play" : "playCatalog",
                                      "room": room.id, "id": item, "enqueue": enqueue]
        request["profile"] = profile
        if let matching {
            request["expected"] = try JSONSerialization.jsonObject(with: JSONEncoder().encode(matching))
        }
        _ = try await call(request, as: Empty.self)
    }

    func favorite(in room: DJRoom, profile: String, action: RoonMark) async throws -> TrackFavorite {
        guard let result = try await call(["op": "favoriteCurrent", "room": room.id, "profile": profile,
                                           "track": try recordingGuard(room.current), "action": action.rawValue],
                                          as: TrackFavorite.self) else {
            throw DJError("Check Favorites in the player.")
        }
        return result
    }

    func mark(in room: DJRoom, profile: String, item: String, shelf: RoonShelf, action: RoonMark) async throws -> RoonMarks {
        guard let result = try await call(["op": "mark", "room": room.id, "profile": profile, "id": item,
                                           "shelf": shelf.rawValue, "action": action.rawValue], as: RoonMarks.self)
            else { throw DJError("Roon didn’t confirm the change.") }
        return result
    }

    func pairHQPlayer(_ instance: String?, in room: DJRoom) async throws {
        var request: [String: Any] = ["op": "hqpLink", "room": room.id, "instance": instance ?? NSNull() as Any]
        request["target"] = room.hqpTarget
        _ = try await call(request, as: Empty.self)
    }

    func hqpStatus(_ scope: HQPlayerScope) async throws -> HQPlayerSnapshot {
        guard let snapshot = try await call(scope.request("hqpStatus"), as: HQPlayerSnapshot.self),
              snapshot.room.id == scope.target else { throw DJError("Refresh to reconnect to HQPlayer.") }
        return snapshot
    }

    func hqpProfiles(_ scope: HQPlayerScope) async throws -> [String] {
        try await call(scope.request("hqpProfiles"), as: [String].self) ?? []
    }

    func applyHQPlayer(_ action: HQPlayerAction, in scope: HQPlayerScope, recording: DJTrack?) async throws {
        let request: [String: Any]
        switch action {
        case let .set(setting, value):
            request = scope.request("hqpSet", ["setting": setting.rawValue, "value": value])
        case let .load(name):
            request = scope.request("hqpLoad", ["profile": name])
        case let .control(control, value):
            var arguments: [String: Any] = ["action": control.rawValue]
            arguments["value"] = value
            if control == .seek { arguments["track"] = try recordingGuard(recording) }
            request = scope.request("hqpControl", arguments)
        }
        _ = try await call(request, as: Empty.self)
    }

    func inventory() async throws -> Amplifiers {
        guard let devices = try await call(["op": "devices"], as: Amplifiers.self) else {
            throw DJError("Couldn’t load amplifiers. Pull to refresh.")
        }
        return devices
    }

    func link(_ device: String?, in room: DJRoom) async throws {
        var request = ["op": "link", "room": room.id]
        request["device"] = device
        _ = try await call(request, as: Empty.self)
    }
}
