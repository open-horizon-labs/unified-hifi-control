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

@Test func hqpWebCredentialsAreOptionalAndPortsMustBeValid() throws {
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
    restored.hqpWebPort = "0"
    #expect(throws: (any Error).self) { try restored.configuration() }
}

@Test func automaticPlayerEditsNeverSendSavedCredentialsToAnotherEndpoint() {
    var saved = LANSettings()
    saved.lms = true
    saved.lmsHost = "lms.local"
    saved.lmsUser = "owner"
    saved.lmsPassword = "saved-password"
    saved.musicAssistant = true
    saved.maHost = "ma.local"
    saved.maToken = "saved-token"
    saved.hqplayer = true
    saved.hqpHost = "hqp.local"
    saved.hqpUsername = "owner"
    saved.hqpPassword = "saved-password"

    var draft = saved
    draft.lmsHost = "replacement.local"
    draft.maTLS = false
    draft.hqpWebPort = "8089"
    let changes = draft.changedCredentialEndpoints(from: saved)
    #expect(changes == [.lms, .musicAssistant, .hqplayer])
    var canceled = draft
    canceled.restoreCredentialPlayers(changes, from: saved)
    #expect(canceled == saved)
    draft.clearCredentials(for: changes)
    #expect(draft.lmsUser.isEmpty && draft.lmsPassword.isEmpty)
    #expect(draft.maToken.isEmpty)
    #expect(draft.hqpUsername == nil && draft.hqpPassword == nil)

    var reverted = saved
    reverted.hqpWebPort = "8089"
    reverted.hqpWebPort = "8088" // Equivalent to the unset default.
    #expect(reverted.changedCredentialEndpoints(from: saved).isEmpty)
    #expect(reverted.hqpPassword == saved.hqpPassword)
}

@Test func incompletePlayerEditsDoNotReplaceAnExistingConnection() throws {
    var saved = LANSettings()
    saved.roon = true
    saved.roonHost = "192.168.1.10"
    saved.roonCoreID = "c9d1cc72-8253-40b5-8c32-af6657c08f77"
    var draft = saved
    draft.roonHost = "192.168.1."
    draft.upnp = true
    #expect(throws: (any Error).self) {
        try saved.complete(.roon, from: draft, manualRoon: true, collections: true, server: nil)
    }
    try saved.complete(.discovery, from: draft, manualRoon: true, collections: true, server: nil)
    #expect(saved.roonHost == "192.168.1.10")
    #expect(saved.hasRoonLibrary)
    #expect(saved.upnp)
}

@Test func turningOffTheLastPlayerKeepsItsSavedLogin() throws {
    var saved = LANSettings()
    saved.musicAssistant = true
    saved.maHost = "ma.local"
    saved.maToken = "saved-token"
    var draft = saved
    draft.musicAssistant = false
    draft.maHost = ""
    draft.maToken = ""
    try saved.complete(.musicAssistant, from: draft, manualRoon: false, collections: false, server: nil)
    let restored = try JSONDecoder().decode(LANSettings.self, from: JSONEncoder().encode(saved))
    #expect(!restored.hasPlayers)
    #expect(restored.maHost == "ma.local")
    #expect(restored.maToken == "saved-token")
}

@Test func turningOffRoonLibraryPreservesTheServerAndPairedCore() throws {
    var saved = LANSettings()
    saved.roon = true
    saved.roonCoreID = "c9d1cc72-8253-40b5-8c32-af6657c08f77"
    let draft = saved
    try saved.complete(.roon, from: draft, manualRoon: false, collections: false, server: nil)
    let restored = try JSONDecoder().decode(LANSettings.self, from: JSONEncoder().encode(saved))
    #expect(!restored.hasRoonLibrary)
    #expect(restored.roonCoreID == draft.roonCoreID)
    #expect(restored.knownRoonServerID == draft.roonCoreID)
    #expect(try restored.configuration()["roonCoreID"] == nil)
}

@Test func directRoonFollowsThePendingRegistrationNotJustTheServerName() throws {
    func pending(_ status: String, id: String) throws -> RoonConnection {
        let json = #"{"state":"authorizing","server":"Studio","extension":"HiPhi DJ (iOS)","directID":"\#(id)","direct":"\#(status)"}"#
        return try JSONDecoder().decode(RoonConnection.self, from: Data(json.utf8))
    }

    let first = try pending("available", id: "first:request")
    #expect(first.waitingForRooms)
    #expect(first.activeDirectID == nil)
    for status in ["connecting", "unavailable"] {
        let attempt = try pending(status, id: "first:request")
        #expect(attempt.waitingForRooms)
        #expect(attempt.activeDirectID == "first:request")
    }
    let ready = try pending("ready", id: "first:request")
    #expect(!ready.waitingForRooms)
    #expect(ready.activeDirectID == "first:request")

    let approved = try JSONDecoder().decode(RoonConnection.self, from: Data(#"{"state":"connected"}"#.utf8))
    #expect(!approved.waitingForRooms)
    #expect(approved.directOption == nil)
    let revoked = try pending("available", id: "next:request")
    #expect(revoked != first)
    #expect(revoked.waitingForRooms)
    #expect(revoked.activeDirectID == nil)
    #expect(revoked.directOption?.id == "next:request")
    #expect(try pending("available", id: "").directOption == nil)
}

@Test func newRoonDiscoveryDoesNotSwitchAwayFromAKnownServerSilently() {
    let known = RoonServer(id: "home", name: "Home", host: "192.168.1.10", port: 9330)
    let other = RoonServer(id: "other", name: "Other", host: "192.168.1.11", port: 9330)
    #expect(LANSettings.automaticRoonChoice(from: [known], knownID: nil)?.id == known.id)
    #expect(LANSettings.automaticRoonChoice(from: [known], knownID: known.id)?.id == known.id)
    #expect(LANSettings.automaticRoonChoice(from: [other], knownID: known.id) == nil)
    #expect(LANSettings.automaticRoonChoice(from: [known, other], knownID: known.id) == nil)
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
