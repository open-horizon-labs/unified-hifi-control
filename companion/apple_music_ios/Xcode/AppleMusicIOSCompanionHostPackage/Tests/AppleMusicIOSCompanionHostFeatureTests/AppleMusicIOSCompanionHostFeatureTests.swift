import Testing
import Foundation
import AppleMusicIOSCompanion
import HiPhiDJ
import MusicKit
@testable import AppleMusicIOSCompanionHostFeature

@Test @MainActor func discoveringAControlsServerDoesNotMoveTheAppleMusicPairing() throws {
    let name = "ControlsAddressTests-\(UUID())"
    let defaults = try #require(UserDefaults(suiteName: name))
    defer { defaults.removePersistentDomain(forName: name) }
    let store = InMemoryAppleMusicCompanionInstallationStore()
    let paired = AppleMusicCompanionInstallation(baseURL: URL(string: "http://paired.local:8088")!,
                                                  companionID: "test-ios", bridgeID: "test-bridge",
                                                  accessToken: "test-token")
    try store.save(paired)
    let controls = URL(string: "http://another.local:8088")!
    CompanionModel(store: store, defaults: defaults).useControlsServer(at: controls)

    let reopened = CompanionModel(store: store, defaults: defaults)
    #expect(reopened.serverURL == controls)
    #expect(store.load() == paired)
}

@Test @MainActor func disablingDeviceMusicInvalidatesAnOldPinEvenWithOSAuthorization() async throws {
    let music = PhoneMusic(enabled: true, authorization: { .authorized })
    let pin = DJRoom(id: "applemusic:iphone", name: "This device", provider: "Apple Music",
                     playing: false, current: nil, volume: nil, canSearch: true, canQueue: true)
    _ = try await music.upcoming(in: pin)
    music.disable()
    let rooms = try await music.rooms()
    #expect(rooms.isEmpty)
    do {
        _ = try await music.upcoming(in: pin)
        Issue.record("A stale Apple Music pin could use the disabled player.")
    } catch {
        #expect(error.localizedDescription == "Enable Apple Music in Settings → Music on this device.")
    }
}

@Test func trackFavoritesFollowTheSourceAndListenerNotThePairedDAC() throws {
    let track = DJTrack(id: "", title: "I", artist: "Trio")
    func target(_ id: String, _ status: LibraryStatus, _ profile: String = "aa") -> FavoriteTarget? {
        let room = DJRoom(id: id, name: "hqp", provider: "Music", playing: true, current: track,
                          volume: nil, canSearch: true, canQueue: true, hqpTarget: "hqplayer:amp")
        return FavoriteTarget(room, library: status, listener: profile, revision: 0)
    }
    let roon = try #require(target("roon:office", .ready))
    #expect(roon.profile == "aa")
    #expect(roon != target("roon:office", .ready, "bb"))
    #expect(roon != target("roon:den", .ready))
    #expect(target("roon:office", .readOnly) == nil)
    #expect(target("lms:desk", .disabled)?.profile == "server")
    #expect(target("hqplayer:amp", .ready) == nil)
}

@Test @MainActor func playerRepliesTellListenersWhatToCheckWithoutShowingToolInstructions() {
    let reply = "Error: Play error: Roon returned another menu instead of invoking the action."
    for enqueue in [true, false] {
        let issue = LANPlayer.issue(reply, for: ["op": "play", "enqueue": enqueue])
        #expect(issue.localizedDescription.contains(enqueue ? "queue" : "Now Playing"))
        #expect(!issue.localizedDescription.contains("menu"))
    }
    let expired = LANPlayer.issue("Error: ref is unknown or expired. Refs are short-lived -- call hifi_search again",
                                  for: ["op": "play"])
    #expect(expired.localizedDescription.contains("Search again"))
    #expect(!expired.localizedDescription.contains("hifi_search"))
    let changed = "Playback or the queue changed. I left the room alone."
    #expect(LANPlayer.issue(changed, for: ["op": "playCatalog"]).localizedDescription == changed)
    for op in ["search", "catalog", "queue", "control", "volume", "mark", "favoriteCurrent", "discovery"] {
        let issue = LANPlayer.issue("Error: backend: unexpected MOO frame", for: ["op": op])
        #expect(!issue.localizedDescription.contains("MOO"))
    }
}

@Test func cancelledPlayerRequestDoesNotEnterTheRustLaneAfterQueuing() async throws {
    let (requests, worker) = AsyncStream<@Sendable () -> Void>.makeStream()
    let turn = Task {
        try await LANPlayer.dispatch(enqueue: { _ = worker.yield($0) }) {
            Issue.record("A cancelled request was physically dispatched.")
        }
    }
    defer {
        turn.cancel()
        worker.finish()
    }
    var waiting = requests.makeAsyncIterator()
    let dispatched = try #require(await waiting.next())
    turn.cancel()
    dispatched()
    await #expect(throws: CancellationError.self) { try await turn.value }
}

@Test @available(iOS 17.0, *) func pairingInstallationPersistsOnlyBridgeState() throws {
    let store = InMemoryAppleMusicCompanionInstallationStore()
    var installation = AppleMusicCompanionInstallation(
        baseURL: URL(string: "https://uhc.example.test")!,
        companionID: "ios-companion"
    )
    installation.bridgeID = "bridge-1"
    installation.accessToken = "opaque-bridge-bearer"
    try store.save(installation)

    #expect(store.load() == installation)
    #expect(store.load()?.baseURL.absoluteString == "https://uhc.example.test")
    #expect(store.load()?.companionID == "ios-companion")
}

@Test @available(iOS 17.0, *) func systemPlayerQueueReadIsTruthfullyUnsupported() async throws {
    let request = try JSONDecoder().decode(
        MusicKitContentCommand.self,
        from: Data("""
        {"request_id":"queue-read","owner_id":"ios-companion","operation":"queue_read","params":{},"confirm":false,"expires_at":0}
        """.utf8)
    )
    let result = try await SystemMusicPlayerCompanion().executeContent(request)
    #expect(result.outcome == "unsupported")
    #expect(result.error?.code == "queue_visibility_unavailable")
}

@Test func hqpWebCredentialsAreOptionalAndNeverFollowAnEndpointChange() throws {
    var settings = LANSettings()
    settings.hqplayer = true
    settings.hqpHost = "studio.local"
    let saved = try JSONEncoder().encode(settings)
    var restored = try JSONDecoder().decode(LANSettings.self, from: saved)
    #expect(try restored.configuration()["hqpUsername"] == nil)
    restored.hqpWebPort = "8999"
    restored.hqpUsername = "owner"
    restored.hqpPassword = "test-pass"
    let config = try restored.configuration()
    #expect(config["hqpWebPort"] as? UInt16 == 8999)
    #expect(config["hqpUsername"] as? String == "owner")
    #expect(config["hqpPassword"] as? String == "test-pass")
    var host = restored, nativePort = restored, webPort = restored
    host.hqpHost = "elsewhere.local"
    nativePort.hqpPort = "9876"
    webPort.hqpWebPort = "9876"
    for other in [host, nativePort, webPort] {
        #expect(try other.configuration()["hqpUsername"] == nil)
        #expect(try other.configuration()["hqpPassword"] == nil)
    }
    restored.hqpWebPort = "0"
    #expect(throws: (any Error).self) { try restored.configuration() }
}

@Test func automaticRoonUsesAdvertisedPortWithoutPersistingTheAddress() throws {
    var settings = LANSettings()
    settings.roon = true
    settings.roonServerID = "home"
    settings.roonPort = "invalid manual port"
    let server = RoonServer(id: "home", name: "Home", host: "192.168.1.12", port: 9331)
    let config = try settings.configuration(server: server)
    #expect(config["roonHost"] as? String == server.host)
    #expect(config["roonPort"] as? Int == 9331)
    let saved = try JSONDecoder().decode(LANSettings.self, from: JSONEncoder().encode(settings))
    #expect(saved.roonHost.isEmpty)
    #expect(saved.roonServerID == server.id)
    #expect(try saved.configuration()["roonPort"] == nil)

    settings.roonHost = "192.168.1.20"
    settings.roonPort = "9440"
    let manual = try settings.configuration(server: server)
    #expect(manual["roonHost"] as? String == settings.roonHost)
    #expect(manual["roonPort"] as? UInt16 == 9440)
}

@Test func refreshRecoversSavedRoonAfterAnOfflineLaunchWithoutSwitchingServers() throws {
    var settings = LANSettings()
    settings.roon = true
    settings.roonServerID = "saved"
    let restored = try JSONDecoder().decode(LANSettings.self, from: JSONEncoder().encode(settings))
    let other = RoonServer(id: "other", name: "Home", host: "192.168.1.40", port: 9330)
    let moved = RoonServer(id: "saved", name: "Home", host: "192.168.1.42", port: 9332)
    #expect(throws: (any Error).self) { try restored.savedServer(in: []) }
    #expect(throws: (any Error).self) { try restored.savedServer(in: [other]) }
    let match = try restored.savedServer(in: [other, moved])
    let retry = try restored.configuration(server: match)
    #expect(retry["roonHost"] as? String == moved.host)
    #expect(retry["roonPort"] as? Int == Int(moved.port))
}

@Test func playlistTracksPaginationIsBoundedAndOffset() {
    #expect(Array(playlistEntryRange(limit: 50, offset: 3, count: 100)) == Array(3..<53))
    #expect(Array(playlistEntryRange(limit: 500, offset: 98, count: 100)) == Array(98..<100))
    #expect(playlistEntryRange(limit: 0, offset: 0, count: 10).isEmpty)
    #expect(playlistEntryRange(limit: 50, offset: 100, count: 100).isEmpty)
}

@Test func freshCompanionInstallationsHaveUniqueOwnerSafeIDs() {
    let first = newAppleMusicCompanionInstallation()
    let second = newAppleMusicCompanionInstallation()
    #expect(first.companionID.hasPrefix("ios-"))
    #expect(!first.companionID.contains(":"))
    #expect(first.companionID != second.companionID)
}

@Test func usedOrExpiredPairingCodeOffersAPlainLanguageRetry() {
    let error = BridgeClientError.httpStatus(
        400,
        #"{\"error\":\"pairing code is unknown or already used\",\"code\":\"pairing_failed\"}"#
    )

    #expect(pairingRecoveryMessage(for: error) == "That code expired or was already used. Tap Find UHC for a new one.")
}
