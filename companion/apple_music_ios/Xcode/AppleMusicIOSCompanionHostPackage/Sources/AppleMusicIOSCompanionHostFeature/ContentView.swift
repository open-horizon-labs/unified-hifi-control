import AppleMusicIOSCompanion
import AVKit
import SwiftUI

func newAppleMusicCompanionInstallation() -> AppleMusicCompanionInstallation {
    AppleMusicCompanionInstallation(
        baseURL: URL(string: "http://127.0.0.1:18088")!,
        companionID: "ios-\(UUID().uuidString.lowercased())")
}

/// The bridge deliberately keeps its diagnostic payloads detailed for logs and
/// support. The companion turns the only expected pairing failure into a
/// recovery action instead of making someone decipher HTTP or JSON.
func pairingRecoveryMessage(for error: Error) -> String? {
    guard case let BridgeClientError.httpStatus(status, detail) = error,
          status == 400,
          detail.contains("pairing_failed") || detail.localizedCaseInsensitiveContains("pairing code")
    else { return nil }

    return "That code expired or was already used. Tap Find UHC for a new one."
}

private enum CompanionStage: Equatable {
    case findUHC
    case findingUHC
    case confirmCode
    case confirming
    case connected
}

@MainActor
private final class CompanionModel: ObservableObject {
    @Published private(set) var stage: CompanionStage
    @Published private(set) var message: String?
    private let bridgeID: String
    @Published private(set) var pairingCode = ""
    @Published private(set) var isPaired = false
    @Published private(set) var isLive = false
    @Published private(set) var outputLabel: String?
    /// The UHC web UI's address, once we know one. Nil until discovery or a
    /// pairing has given us a real server -- the fresh-install placeholder is
    /// a loopback address that would only render an error page.
    @Published private(set) var serverURL: URL?
    @Published private(set) var isFindingServer = false
    @Published private(set) var discoveryIssue: String?
    private var controlsDiscovery: UHCBonjourDiscovery?
    private let installationStore: KeychainAppleMusicCompanionInstallationStore
    private let companionID: String
    private var host: AppleMusicCompanionHost
    private let player = SystemMusicPlayerCompanion()
    private var heartbeatTask: Task<Void, Never>?
    private var commandTask: Task<Void, Never>?
    private var discovery: UHCBonjourDiscovery?

    init() {
        let store = KeychainAppleMusicCompanionInstallationStore()
        installationStore = store
        let installation: AppleMusicCompanionInstallation
        if let saved = store.load() {
            installation = saved
        } else {
            // The bridge identity is an installation identity, not a product
            // label. Persist a unique value before pairing so two iPhones do
            // not collapse into one owner/zone.
            let fresh = newAppleMusicCompanionInstallation()
            try? store.save(fresh)
            installation = fresh
        }
        companionID = installation.companionID
        host = AppleMusicCompanionHost(installation: installation, store: store)
        bridgeID = installation.bridgeID ?? companionID
        serverURL = Self.usableServerURL(installation.baseURL)
        let alreadyPaired = installation.accessToken != nil
        isPaired = alreadyPaired
        stage = alreadyPaired ? .connected : .findUHC
        message = alreadyPaired ? "Reconnecting to UHC…" : nil
        if alreadyPaired { reconnect() }
    }

    /// The placeholder a fresh install carries is loopback on a port nothing
    /// serves; treating it as a real address would show the user a failed page
    /// instead of "find your server".
    private static func usableServerURL(_ url: URL) -> URL? {
        guard let host = url.host else { return nil }
        if host == "127.0.0.1" || host == "localhost" || host == "::1" { return nil }
        return url
    }

    /// Find UHC for the Controls tab without starting the Apple Music pairing
    /// flow -- viewing the web UI needs an address, not a bridge credential.
    func findServerForControls() {
        guard !isFindingServer else { return }
        isFindingServer = true
        discoveryIssue = nil
        let browser = UHCBonjourDiscovery()
        controlsDiscovery = browser
        browser.onBaseURL = { [weak self] baseURL in
            Task { @MainActor in
                guard let self else { return }
                self.isFindingServer = false
                self.serverURL = Self.usableServerURL(baseURL)
                // Persist it, or every launch starts at "No UHC server yet"
                // even though we already know where the server is. Only the
                // address is stored; this path never touches credentials.
                if var installation = self.installationStore.load() {
                    installation.baseURL = baseURL
                    try? self.installationStore.save(installation)
                }
                self.controlsDiscovery = nil
            }
        }
        browser.onFailure = { [weak self] text in
            Task { @MainActor in
                guard let self else { return }
                self.isFindingServer = false
                self.discoveryIssue = text
                self.controlsDiscovery = nil
            }
        }
        browser.start()
    }

    func discover() {
        guard !bridgeID.isEmpty else {
            message = "Reopen HiPhi DJ to pair with UHC."
            return
        }
        pairingCode = ""
        message = nil
        stage = .findingUHC
        let browser = UHCBonjourDiscovery()
        discovery = browser
        browser.onFailure = { [weak self] message in
            Task { @MainActor in
                self?.stage = .findUHC
                self?.message = "No UHC server found. Check that it’s running on this network."
            }
        }
        browser.onBaseURL = { [weak self] baseURL in
            Task { @MainActor in self?.requestPairing(at: baseURL) }
        }
        browser.start()
    }

    /// Restore the Keychain bearer, then use Bonjour to find UHC's current
    /// address after a server restart or network/OS change.
    private func reconnect() {
        let browser = UHCBonjourDiscovery()
        discovery = browser
        browser.onFailure = { [weak self] _ in
            Task { @MainActor in
                self?.isLive = false
                self?.message = "Still paired. Waiting for UHC to rejoin this network."
            }
        }
        browser.onBaseURL = { [weak self] baseURL in
            Task { @MainActor in self?.useReconnectedUHC(at: baseURL) }
        }
        browser.start()
    }

    private func useReconnectedUHC(at baseURL: URL) {
        discovery?.stop(); discovery = nil
        guard var installation = installationStore.load(), installation.accessToken != nil else { return }
        installation.baseURL = baseURL
        serverURL = Self.usableServerURL(baseURL)
        try? installationStore.save(installation)
        host = AppleMusicCompanionHost(installation: installation, store: installationStore)
        startPolling()
    }
    private func requestPairing(at baseURL: URL) {
        discovery?.stop(); discovery = nil
        host = AppleMusicCompanionHost(bridgeBaseURL: baseURL, companionID: companionID, store: installationStore)
        let discoverHost = host
        stage = .findingUHC
        Task { @MainActor in
            do {
                let pairing = try await discoverHost.discoverPairing(bridgeID: bridgeID)
                pairingCode = pairing.pairingCode
                stage = .confirmCode
            } catch {
                pairingCode = ""
                stage = .findUHC
                message = pairingRecoveryMessage(for: error) ?? "Couldn’t start pairing. Tap Find UHC to retry."
            }
        }
    }
    func confirm() {
        guard !bridgeID.isEmpty, !pairingCode.isEmpty else {
            stage = .findUHC
            message = "Find UHC again to get a confirmation code."
            return
        }
        message = nil
        stage = .confirming
        let claimHost = host
        Task { @MainActor in
            do {
                _ = try await claimHost.claim(bridgeID: bridgeID, pairingCode: pairingCode)
                isPaired = true
                serverURL = installationStore.load().flatMap { Self.usableServerURL($0.baseURL) }
                isLive = false
                pairingCode = ""
                stage = .connected
                message = "Paired. Connecting to UHC…"
                startPolling()
            } catch {
                pairingCode = ""
                stage = .findUHC
                message = pairingRecoveryMessage(for: error) ?? "Couldn’t finish pairing. Tap Find UHC to retry."
            }
        }
    }
    func startPolling() {
        guard isPaired else { return }
        stopPolling()
        let host = host
        let player = player
        heartbeatTask = Task { [weak self, host, player] in
            while !Task.isCancelled {
                do {
                    try await host.publishCurrentSnapshot(from: player)
                    let outputLabel = await player.currentOutputLabel()
                    await MainActor.run {
                        self?.isLive = true
                        self?.outputLabel = outputLabel
                        self?.message = "UHC can now control Apple Music on this device."
                    }
                } catch {
                    if !Task.isCancelled {
                        await MainActor.run {
                            if let bridgeError = error as? BridgeClientError, bridgeError.isAuthorizationFailure {
                                self?.isPaired = false
                                self?.stage = .findUHC
                                self?.stopPolling()
                                self?.isLive = false
                                self?.outputLabel = nil
                                self?.message = "UHC removed this pairing. Find UHC to pair again."
                                Task { try? await host.forgetAuthorization() }
                            } else {
                                self?.isLive = false
                                self?.outputLabel = nil
                                self?.message = "Still paired. Keep HiPhi DJ open to reconnect."
                            }
                        }
                    }
                }
                try? await Task.sleep(for: .seconds(5))
            }
        }
        commandTask = Task { [host, player] in
            while !Task.isCancelled {
                do {
                    try await host.pollAndHandle { command in try await player.execute(command) }
                    try await host.pollAndHandleContent { request in try await player.executeContent(request) }
                } catch {
                    try? await Task.sleep(for: .seconds(5))
                }
            }
        }
    }
    func stopPolling() {
        heartbeatTask?.cancel()
        heartbeatTask = nil
        commandTask?.cancel()
        commandTask = nil
        isLive = false
        outputLabel = nil
    }
    /// Clear this device's pairing without contacting UHC. Deliberately does
    /// not run automatically when `revoke()` fails: a reachable server that
    /// merely timed out would still list this companion, and silently
    /// dropping our side would leave that stale entry with nothing pointing
    /// at it. The user is told, and chooses.
    func resetThisDevice() {
        stopPolling()
        Task { @MainActor in
            // Best-effort: the store write is what matters, and it must happen
            // even if the host is in a bad state.
            try? await host.forgetAuthorization()
            let fresh = newAppleMusicCompanionInstallation()
            try? installationStore.save(fresh)
            host = AppleMusicCompanionHost(installation: fresh, store: installationStore)
            isPaired = false
            isLive = false
            outputLabel = nil
            pairingCode = ""
            stage = .findUHC
            message = "Pairing cleared here. If UHC still lists this device, remove it there too."
        }
    }

    func revoke() {
        Task { @MainActor in
            do {
                try await host.revoke()
                isPaired = false
                pairingCode = ""
                stopPolling()
                stage = .findUHC
                message = "Disconnected from UHC."
            } catch {
                message = "Couldn’t unpair with UHC. You can still clear the pairing on this device."
            }
        }
    }
}

extension View {
    func hiPhiSurface() -> some View {
        scrollContentBackground(.hidden)
            .background(Color("HiPhiCanvas").ignoresSafeArea())
    }
}

public struct ContentView: View {
    @Environment(\.scenePhase) private var scenePhase
    @StateObject private var model = CompanionModel()
    @StateObject private var session = DJSession()
    @State private var showingLAN = false
    public init() {}

    public var body: some View {
        TabView {
            StandaloneView(session: session, screen: .dj)
                .tabItem { Label("DJ", systemImage: "music.note.list") }
            StandaloneView(session: session, screen: .controls)
                .tabItem { Label("Controls", systemImage: "hifispeaker.2") }
            settings
                .tabItem { Label("Settings", systemImage: "gearshape") }
        }
        .tint(Color.accentColor)
        .environmentObject(model)
        // Switching tabs is not a background transition. Both screens drive
        // one pinned room, one sampling loop and one volume batch.
        .task(id: scenePhase) {
            guard scenePhase == .active else {
                if scenePhase == .background {
                    model.stopPolling()
                    session.keepApprovalAlive()
                    session.suspend()
                }
                return
            }
            session.endApprovalTask()
            model.startPolling()
            while !Task.isCancelled {
                await session.sampleRooms()
                let state = session.roonConnection?.state
                try? await Task.sleep(for: .seconds(state == .connecting || state == .authorizing ? 1 : 4))
            }
        }
        .onDisappear {
            model.stopPolling()
            session.endApprovalTask()
            session.suspend()
        }
    }

    private var settings: some View {
        NavigationStack {
            Form {
                Section("Players") {
                    Button("Local network settings", systemImage: "network") { showingLAN = true }
                        .disabled(session.busy)
                    NavigationLink {
                        deviceMusic
                    } label: {
                        Label("Music on this device", systemImage: "music.note")
                    }
                    LabeledContent("AirPlay output") { AirPlayRoutePicker().frame(width: 44, height: 44) }
                }
                Section {
                    NavigationLink("Language model") { ModelSettingsView(session: session) }
                    NavigationLink("Listening preferences") { TasteView(session: session) }
                    NavigationLink("Listening history") { MemoryView(session: session) }
                    NavigationLink("DJ diagnostics") { DJDiagnostics(performance: session.performance) }
                } header: {
                    Text("DJ")
                } footer: {
                    Text("HiPhi DJ by Open Horizon Labs")
                }
            }
            .hiPhiSurface()
            .navigationTitle("Settings")
            .sheet(isPresented: $showingLAN) { LANSettingsView(session: session) }
        }
    }

    private var deviceMusic: some View {
        Form {
            Section {
                if session.appleAuthorized {
                    Button("Disable Apple Music on this device") { Task { await session.disableApple() } }
                } else {
                    Button("Enable Apple Music") { Task { await session.connectApple() } }
                }
                if let issue = session.musicIssue { Text(issue).foregroundStyle(.secondary) }
            } footer: {
                Text("Use Apple Music as a room in DJ and Controls. This setting only affects this device.")
            }
            .disabled(session.busy)

            if session.appleAuthorized || model.isPaired {
                if let message = model.message {
                    Section {
                        Label(message, systemImage: model.isLive ? "checkmark.circle.fill" : "info.circle")
                            .foregroundStyle(model.isLive ? .green : .secondary)
                    }
                }

                switch model.stage {
                case .findUHC:
                    Section {
                        Button("Find UHC", action: model.discover)
                    } header: {
                        Text("Unified Hi-Fi Control (UHC)")
                    } footer: {
                        Text("Pair with your server to let other controllers play music on this device.")
                    }
                case .findingUHC:
                    Section {
                        HStack(spacing: 12) {
                            ProgressView()
                            Text("Looking for UHC on the local network…")
                        }
                    }
                case .confirmCode:
                    Section {
                        Text("Check the code on your UHC server before pairing.")
                            .foregroundStyle(.secondary)
                        Text(model.pairingCode)
                            .font(.system(.largeTitle, design: .monospaced).weight(.semibold))
                            .accessibilityLabel("Confirmation code \(model.pairingCode)")
                        Button("Confirm codes match", action: model.confirm)
                    }
                case .confirming:
                    Section {
                        HStack(spacing: 12) {
                            ProgressView()
                            Text("Confirming pairing…")
                        }
                    }
                case .connected:
                    Section("Shared with UHC") {
                        Label(
                            model.isLive ? "Connected" : "Waiting for UHC",
                            systemImage: model.isLive ? "dot.radiowaves.left.and.right" : "clock"
                        )
                        .foregroundStyle(model.isLive ? .green : .secondary)
                        if let outputLabel = model.outputLabel {
                            Label("Output: \(outputLabel)", systemImage: "hifispeaker.fill")
                        } else {
                            Label("Output: unavailable", systemImage: "speaker.slash")
                                .foregroundStyle(.secondary)
                        }
                    }
                    Section {
                        Button("Unpair from UHC", role: .destructive, action: model.revoke)
                    } footer: {
                        Text("Removes the pairing here and on the server.")
                    }
                    Section {
                        Button("Clear pairing on this device", role: .destructive, action: model.resetThisDevice)
                    } footer: {
                        Text("Use this if you can’t reach UHC. The server keeps its copy of the pairing.")
                    }
                }
            }
        }
        .hiPhiSurface()
        .navigationTitle("Music on this device")
        .navigationBarTitleDisplayMode(.inline)
    }
}

/// Optional web controls for rooms managed by another UHC instance.
/// Opening the server never requests a MusicKit credential.
struct ServerControls: View {
    @EnvironmentObject private var model: CompanionModel
    @State private var reloadToken = 0
    @State private var chromeColor = Color.black

    var body: some View {
        Group {
            if let url = model.serverURL {
                UHCWebView(url: url, reloadToken: $reloadToken, chromeColor: $chromeColor)
                    // Paint the status-bar strip to match the page's own top
                    // bar; a white sliver above a dark app is the tell that
                    // you are looking at a web page in a frame.
                    .background(chromeColor.ignoresSafeArea(edges: .top))
            } else {
                ContentUnavailableView {
                    Label("Unified Hi-Fi Control", systemImage: "server.rack")
                } description: {
                    Text(model.discoveryIssue ?? "Find your UHC server to manage its rooms and settings. Local playback works without one.")
                } actions: {
                    Button(model.isFindingServer ? "Searching…" : "Find UHC") {
                        model.findServerForControls()
                    }
                    .disabled(model.isFindingServer)
                }
            }
        }
        .navigationBarTitleDisplayMode(.inline)
    }
}

/// Native route selection deliberately stays outside the UHC bridge contract.
/// AVRoutePickerView is Apple's supported way to choose HomePod/AirPlay
/// destinations from an iPhone; UHC must not infer or persist route state from
/// the picker alone.
struct AirPlayRoutePicker: UIViewRepresentable {
    func makeUIView(context: Context) -> AVRoutePickerView {
        let picker = AVRoutePickerView()
        picker.prioritizesVideoDevices = false
        picker.accessibilityLabel = "Choose AirPlay output"
        picker.accessibilityIdentifier = "airPlayRoutePicker"
        return picker
    }

    func updateUIView(_ picker: AVRoutePickerView, context: Context) {}
}
