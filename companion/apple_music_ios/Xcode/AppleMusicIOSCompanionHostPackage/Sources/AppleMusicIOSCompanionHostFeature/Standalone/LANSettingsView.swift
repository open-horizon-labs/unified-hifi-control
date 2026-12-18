import SwiftUI

@MainActor
struct LANSettingsView: View {
    private typealias Player = LANSettings.Player
    private enum Field: Hashable {
        case roonHost, roonPort, roonCore, roonBroker
        case lmsHost, lmsPort, lmsUser, lmsPassword
        case maHost, maPort, maToken
        case hqpHost, hqpPort, hqpWebPort, hqpUser, hqpPassword
    }

    private struct Update {
        var settings: LANSettings
        var completed: Set<Player>
        var server: RoonServer?
        var close: Bool
        var resetLogin: Set<Player> = []
    }

    @Environment(\.dismiss) private var dismiss
    @ObservedObject var session: DJSession
    @FocusState private var field: Field?
    @State private var draft: LANSettings
    @State private var pending: Set<Player> = []
    @State private var fieldEdited = false
    @State private var manualRoon: Bool
    @State private var collections: Bool
    @State private var findingRoon = false
    @State private var discoverRoon = false
    @State private var discoveryError: String?
    @State private var choices: [RoonServer] = []
    @State private var attemptedServer: RoonServer?
    @State private var choosingServer = false
    @State private var applying = false
    @State private var validationErrors: [Player: String] = [:]
    @State private var connectionError: String?
    @State private var disconnectError: String?
    @State private var showingConnectionError = false
    @State private var confirmingDisconnect = false
    @State private var confirmingEndpointChange = false
    @State private var endpointUpdate: Update?

    private var busy: Bool { session.busy || applying }

    init(session: DJSession) {
        self.session = session
        _draft = State(initialValue: session.settings)
        _manualRoon = State(initialValue: !session.settings.roonHost.isEmpty)
        _collections = State(initialValue: session.settings.hasRoonLibrary)
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Text("Allow Local Network access so HiPhi DJ can find your players.")
                        .foregroundStyle(.secondary)
                    if applying && !findingRoon { ProgressView("Updating local players…") }
                    if let connectionError {
                        Text(connectionError)
                        Button("Retry") { submit(selected: attemptedServer) }
                    }
                }
                Section {
                    Toggle("Roon", isOn: toggle(\.roon, for: .roon))
                    Toggle("Enter address manually", isOn: Binding(get: { manualRoon }, set: { value in
                        manualRoon = value
                        discoverRoon = draft.roon && !value
                        discoveryError = nil
                        attemptedServer = nil
                        choices = []
                        if draft.roon { changed(.roon, submit: true) }
                    }))
                    if draft.roon {
                        if manualRoon {
                            address(host: edited(\.roonHost, for: .roon), port: edited(\.roonPort, for: .roon),
                                    hostField: .roonHost, portField: .roonPort, hostPrompt: "IP address")
                        } else if findingRoon {
                            ProgressView("Finding Roon Server…")
                        } else if let discoveryError {
                            Text(discoveryError)
                            Button("Retry Roon discovery") {
                                self.discoveryError = nil
                                submit()
                            }
                        } else if !choices.isEmpty {
                            Button("Choose a Roon Server") { choosingServer = true }
                        } else {
                            Button("Find Roon Server") {
                                discoverRoon = true
                                attemptedServer = nil
                                changed(.roon, submit: true)
                            }
                        }
                        Toggle("Roon library", isOn: Binding(get: { collections }, set: { value in
                            collections = value
                            changed(.roon, submit: true)
                        }))
                        if collections && manualRoon {
                            TextField("Paired Core ID", text: edited(\.roonCoreID, for: .roon))
                                .focused($field, equals: .roonCore)
                            if UUID(uuidString: draft.roonCoreID) == nil && !draft.roonCoreID.isEmpty {
                                TextField("Broker ID", text: edited(\.roonBrokerID, for: .roon))
                                    .focused($field, equals: .roonBroker)
                            }
                        }
                    }
                } footer: {
                    if draft.roon {
                        if let error = validationErrors[.roon] { Text(error) }
                        if !manualRoon { Text("HiPhi DJ finds Roon Server on your Wi-Fi.") }
                        if collections {
                            Text("Roon library adds track details and available lyrics. Choose a profile to edit Favorites and Listen Later.")
                        }
                    }
                }
                if session.roonConnection?.activeDirectID != nil || (draft.roon && !pending.contains(.roon)) {
                    RoonApprovalSection(session: session)
                }
                Section {
                    Toggle("Lyrion Music Server (LMS)", isOn: toggle(\.lms, for: .lms))
                    if draft.lms {
                        address(host: edited(\.lmsHost, for: .lms), port: edited(\.lmsPort, for: .lms),
                                hostField: .lmsHost, portField: .lmsPort)
                        TextField("Username", text: edited(\.lmsUser, for: .lms)).textContentType(.username)
                            .focused($field, equals: .lmsUser)
                        SecureField("Password", text: edited(\.lmsPassword, for: .lms)).textContentType(.password)
                            .focused($field, equals: .lmsPassword)
                    }
                } footer: {
                    if draft.lms {
                        if let error = validationErrors[.lms] { Text(error) }
                        Text("Enter a username and password only if your server requires them. Use a trusted network.")
                    }
                }
                Section {
                    Toggle("Music Assistant", isOn: toggle(\.musicAssistant, for: .musicAssistant))
                    if draft.musicAssistant {
                        address(host: edited(\.maHost, for: .musicAssistant), port: edited(\.maPort, for: .musicAssistant),
                                hostField: .maHost, portField: .maPort)
                        Toggle("Use TLS", isOn: toggle(\.maTLS, for: .musicAssistant))
                        SecureField("Access token", text: edited(\.maToken, for: .musicAssistant))
                            .focused($field, equals: .maToken)
                    }
                } footer: {
                    if draft.musicAssistant {
                        if let error = validationErrors[.musicAssistant] { Text(error) }
                        if !draft.maTLS {
                            Text("With TLS off, anyone who can read your network traffic can see the token. Use a trusted network.")
                        }
                    }
                }
                Section {
                    Toggle("OpenHome", isOn: toggle(\.openhome, for: .discovery))
                    Toggle("UPnP", isOn: toggle(\.upnp, for: .discovery))
                    Toggle("Amplifiers", isOn: toggle(\.devices, for: .discovery))
                } header: {
                    Text("Network discovery")
                }
                Section {
                    Toggle("HQPlayer", isOn: toggle(\.hqplayer, for: .hqplayer))
                    if draft.hqplayer {
                        LabeledContent("Server") {
                            TextField("HQPlayer host", text: edited(\.hqpHost, for: .hqplayer), prompt: Text("Host or IP address"))
                                .accessibilityIdentifier("HQPlayer host")
                                .keyboardType(.URL).multilineTextAlignment(.trailing)
                                .focused($field, equals: .hqpHost)
                        }
                        LabeledContent("Control port") {
                            TextField("HQPlayer port", text: edited(\.hqpPort, for: .hqplayer))
                                .accessibilityIdentifier("HQPlayer port")
                                .keyboardType(.numberPad).multilineTextAlignment(.trailing)
                                .focused($field, equals: .hqpPort)
                        }
                        DisclosureGroup("Web access for profiles") {
                            LabeledContent("Web port") {
                                TextField("HQPlayer web port", text: hqp(\.hqpWebPort, default: "8088"))
                                    .keyboardType(.numberPad).multilineTextAlignment(.trailing)
                                    .focused($field, equals: .hqpWebPort)
                            }
                            TextField("Username", text: hqp(\.hqpUsername)).textContentType(.username)
                                .focused($field, equals: .hqpUser)
                            SecureField("Password", text: hqp(\.hqpPassword)).textContentType(.password)
                                .focused($field, equals: .hqpPassword)
                            Text("Use your HQPlayer Embedded login on a trusted network. Logins are saved for one server and set of ports.")
                                .font(.footnote).foregroundStyle(.secondary)
                        }
                    }
                } footer: {
                    if draft.hqplayer {
                        if let error = validationErrors[.hqplayer] { Text(error) }
                        Text("Pin a room and choose Pair HQPlayer in Controls. Pairing doesn’t change the audio route.")
                    }
                }
                if session.settings != LANSettings() || session.lanEnabled {
                    Section {
                        if let disconnectError { Text(disconnectError) }
                        Button("Disconnect local players", role: .destructive) { confirmingDisconnect = true }
                    }
                }
            }
            .disabled(busy)
            .interactiveDismissDisabled(busy || fieldEdited || field != nil)
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            .scrollDismissesKeyboard(.interactively)
            .hiPhiSurface()
            .navigationTitle("Local network")
            .navigationBarTitleDisplayMode(.inline)
            .submitLabel(.done)
            .onSubmit { field = nil }
            .onChange(of: field) { old, new in
                // Moving between fields is still editing; finish once the keyboard is dismissed.
                if old != nil && new == nil && fieldEdited && !confirmingDisconnect { submit() }
            }
            .onChange(of: session.settings) { old, settings in
                guard pending.isEmpty, draft == old else { return }
                draft = settings
                manualRoon = !settings.roonHost.isEmpty
                collections = settings.hasRoonLibrary
            }
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") {
                        if fieldEdited { submit(close: true) }
                        else { dismiss() }
                    }
                    .disabled(busy)
                }
                ToolbarItemGroup(placement: .keyboard) {
                    Spacer()
                    Button("Done") { field = nil }
                }
            }
            .confirmationDialog("Choose a Roon Server", isPresented: $choosingServer, titleVisibility: .visible) {
                ForEach(choices) { server in
                    Button("\(server.name) · \(server.host)") { submit(selected: server) }
                }
            }
            .alert("Change connection and clear saved login?", isPresented: $confirmingEndpointChange, presenting: endpointUpdate) { update in
                Button("Change connection", role: .destructive) { applyConfirmed(update) }
                Button("Cancel", role: .cancel) { cancelEndpointChange(update) }
            } message: { _ in
                Text("The saved login won’t be reused with these connection settings. You can enter a login after the change.")
            }
            .alert("Couldn’t update local players", isPresented: $showingConnectionError) {
                Button("OK", role: .cancel) {}
            } message: {
                Text(connectionError ?? "")
            }
            .alert("Disconnect all local players?", isPresented: $confirmingDisconnect) {
                Button("Disconnect", role: .destructive, action: disconnect)
                Button("Cancel", role: .cancel) {}
            } message: {
                Text("This removes their saved addresses and credentials.")
            }
        }
    }

    private func changed(_ player: Player, submit immediately: Bool = false) {
        pending.insert(player)
        if immediately { submit() }
    }

    private func toggle(_ key: WritableKeyPath<LANSettings, Bool>, for player: Player) -> Binding<Bool> {
        Binding(get: { draft[keyPath: key] }, set: { value in
            draft[keyPath: key] = value
            if key == \LANSettings.roon {
                discoverRoon = value && !manualRoon
                discoveryError = nil
                attemptedServer = nil
                choices = []
            }
            changed(player, submit: true)
        })
    }

    private func edited(_ key: WritableKeyPath<LANSettings, String>, for player: Player) -> Binding<String> {
        Binding(get: { draft[keyPath: key] }, set: { value in
            draft[keyPath: key] = value
            fieldEdited = true
            changed(player)
        })
    }

    private func hqp(_ key: WritableKeyPath<LANSettings, String?>, default fallback: String = "") -> Binding<String> {
        Binding(get: { draft[keyPath: key] ?? fallback }, set: { value in
            draft[keyPath: key] = value
            fieldEdited = true
            changed(.hqplayer)
        })
    }

    private func submit(close: Bool = false, selected: RoonServer? = nil) {
        guard !busy else { return }
        guard !pending.isEmpty else {
            if close { dismiss() }
            return
        }
        applying = true
        fieldEdited = false
        field = nil
        connectionError = nil
        validationErrors.removeAll()

        Task {
            defer { applying = false }
            let previous = session.settings
            var server = selected
            if pending.contains(.roon), draft.roon, !manualRoon, discoverRoon,
               server == nil, choices.isEmpty, discoveryError == nil {
                findingRoon = true
                do {
                    let servers = try await session.lan.discoverRoon()
                    server = LANSettings.automaticRoonChoice(from: servers, knownID: previous.knownRoonServerID)
                    if server == nil {
                        if servers.isEmpty {
                            discoveryError = "No Roon Server found. Check Wi-Fi and Local Network access, or enter the server’s IP address."
                        } else {
                            choices = servers
                            findingRoon = false
                            choosingServer = true
                            return
                        }
                    }
                } catch {
                    discoveryError = error.localizedDescription
                }
                findingRoon = false
            }

            attemptedServer = server
            var update = Update(settings: previous, completed: [], server: server, close: close)
            for player in Player.allCases where pending.contains(player) {
                if player == .roon && draft.roon && !manualRoon && discoverRoon && server == nil { continue }
                do {
                    try update.settings.complete(player, from: draft, manualRoon: manualRoon, collections: collections, server: server)
                    update.completed.insert(player)
                } catch {
                    validationErrors[player] = error.localizedDescription
                }
            }

            update.resetLogin = update.settings.changedCredentialEndpoints(from: previous)
            if !update.resetLogin.isEmpty {
                endpointUpdate = update
                confirmingEndpointChange = true
            } else {
                await apply(update)
            }
        }
    }

    private func applyConfirmed(_ candidate: Update) {
        guard !busy else { return }
        var update = candidate
        update.settings.clearCredentials(for: update.resetLogin)
        endpointUpdate = nil
        applying = true
        Task {
            defer { applying = false }
            if await apply(update) { draft.clearCredentials(for: update.resetLogin) }
        }
    }

    private func cancelEndpointChange(_ update: Update) {
        endpointUpdate = nil
        draft.restoreCredentialPlayers(update.resetLogin, from: session.settings)
        pending.subtract(update.resetLogin)
        submit(selected: update.server)
    }

    @discardableResult
    private func apply(_ update: Update) async -> Bool {
        if !update.completed.isEmpty,
           !(await session.connectLAN(update.settings, server: update.server)) {
            connectionError = session.message ?? "Check the player settings and try again."
            showingConnectionError = true
            return false
        }
        pending.subtract(update.completed)
        if update.completed.contains(.roon) {
            discoverRoon = false
            attemptedServer = nil
            choices = []
            if update.server != nil && draft.roonHost.isEmpty {
                draft.roonCoreID = update.settings.roonCoreID
                draft.roonBrokerID = update.settings.roonBrokerID
            }
        }
        if update.close && connectionError == nil && validationErrors.isEmpty && pending.isEmpty { dismiss() }
        return true
    }

    private func disconnect() {
        applying = true
        field = nil
        disconnectError = nil
        Task {
            defer { applying = false }
            if await session.disconnectLAN() { dismiss() }
            else { disconnectError = session.message ?? "Couldn’t disconnect local players. Try again." }
        }
    }

    @ViewBuilder
    private func address(host: Binding<String>, port: Binding<String>, hostField: Field, portField: Field,
                         hostPrompt: String = "Host or IP address") -> some View {
        LabeledContent("Server") {
            TextField("Server", text: host, prompt: Text(hostPrompt))
                .keyboardType(.URL)
                .multilineTextAlignment(.trailing)
                .focused($field, equals: hostField)
        }
        LabeledContent("Port") {
            TextField("Port", text: port)
                .keyboardType(.numberPad)
                .multilineTextAlignment(.trailing)
                .focused($field, equals: portField)
        }
    }
}

@MainActor
struct RoonApprovalSection: View {
    @ObservedObject var session: DJSession

    var body: some View {
        if let connection = session.roonConnection, connection.state == .authorizing,
           let server = connection.server, let name = connection.extension {
            Section {
                if let option = connection.directOption {
                    switch option.status {
                    case .available:
                        Label("Waiting for approval on \(server)", systemImage: "person.badge.key.fill")
                            .font(.headline)
                    case .connecting:
                        ProgressView("Connecting directly to \(server)…")
                    case .ready:
                        Label("Connected directly to \(server)", systemImage: "checkmark.circle")
                    case .unavailable:
                        Label("Couldn’t connect directly to \(server). DJ will try again.", systemImage: "wifi.exclamationmark")
                    }
                    Text("We recommend enabling **\(name)** in **Roon → Settings → Extensions**. DJ will use the direct connection only for features the extension doesn’t support.")
                        .font(.subheadline)
                    if option.optedIn {
                        Button("Stop direct connection") {
                            Task { await session.useDirectRoon(false, directID: option.id) }
                        }
                    } else {
                        Button("Use direct while waiting for approval") {
                            Task { await session.useDirectRoon(true, directID: option.id) }
                        }
                        .id(option.id)
                    }
                } else {
                    Label("Authorize in Roon", systemImage: "person.badge.key.fill")
                        .font(.headline)
                    Text("In Roon on **\(server)**, open **Settings → Extensions**. Tap **Enable** next to **\(name)**.")
                }
                if connection.activeDirectID == nil {
                    Button("Request approval again") {
                        Task { await session.requestRoonApprovalAgain() }
                    }
                }
                if let issue = session.approvalIssue { Text(issue) }
            } footer: {
                if connection.activeDirectID == nil {
                    Text("Keep HiPhi DJ open until your rooms appear. You can approve it from another device.")
                }
            }
            .disabled(session.busy)
        }
    }
}
