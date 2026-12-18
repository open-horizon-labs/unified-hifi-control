import Foundation
import HiPhiDJ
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
    let state: State
    let server: String?
    let `extension`: String?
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
    var roonCoreID = "", roonBrokerID = ""
    var roonHost = "", roonPort = "9330", lmsHost = "", lmsPort = "9000", lmsUser = "", lmsPassword = ""
    var maHost = "", maPort = "8095", maToken = ""
    var hqpHost = "" { didSet { if oldValue != hqpHost { forgetWebLogin() } } }
    var hqpPort = "4321" { didSet { if oldValue != hqpPort { forgetWebLogin() } } }
    // Optional so existing Keychain entries still decode.
    var hqpWebPort: String? { didSet { if oldValue != hqpWebPort { forgetWebLogin() } } }
    var hqpUsername: String?
    var hqpPassword: String?

    private mutating func forgetWebLogin() {
        hqpUsername = nil
        hqpPassword = nil
    }

    var hasOtherPlayers: Bool { lms || musicAssistant || openhome || upnp || hqplayer || devices }

    func savedServer(in servers: [RoonServer]) throws -> RoonServer {
        guard let id = roonServerID, let saved = servers.first(where: { $0.id == id }) else {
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
    var catalogListener = ""
    private(set) var running = false
    private(set) var roonIssue: String?

    private func call<T: Decodable>(_ request: [String: Any], as: T.Type) async throws -> T? {
        let input = try JSONSerialization.data(withJSONObject: request)
        let queue: DispatchQueue
        switch request["op"] as? String {
        case "favoriteCurrent" where request["action"] as? String == "status":
            queue = Self.reads
        case "artwork", "details", "queue", "profiles", "albums", "catalog", "search", "discovery", "rooms", "libraryStatus", "history",
             "hqpStatus", "hqpProfiles":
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
        running = true
    }

    func stop() async throws {
        if running {
            _ = try await call(["op": "stop"], as: Empty.self)
            running = false
            roonIssue = nil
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
        let listener = catalogListener
        if room.id.hasPrefix("roon:"), !listener.isEmpty {
            let page = try await catalog(in: room, profile: listener, query: query)
            try Task.checkCancellation()
            guard listener == catalogListener else { throw DJError("The Roon profile changed. Choose the music again.") }
            if page.items.contains(where: { $0.kind == "track" }) {
                return page.items.map {
                    DJTrack(id: "catalog:" + $0.id, title: $0.title, artist: $0.artist, album: $0.album, kind: $0.kind)
                }
            }
        }
        return try await call(["op": "search", "room": room.id, "query": query], as: [DJTrack].self) ?? []
    }

    func play(_ track: DJTrack, in room: DJRoom, enqueue: Bool, matching: DJLineup?) async throws {
        try Task.checkCancellation()
        let catalog = track.id.hasPrefix("catalog:")
        try await sendSelection(in: room, profile: catalog ? catalogListener : nil,
                                item: catalog ? String(track.id.dropFirst("catalog:".count)) : track.id,
                                enqueue: enqueue, matching: matching)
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
