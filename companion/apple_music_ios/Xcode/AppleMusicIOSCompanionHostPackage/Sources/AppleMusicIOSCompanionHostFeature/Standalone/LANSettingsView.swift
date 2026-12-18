import HiPhiDJ
import Network
import SwiftUI

@MainActor
struct LANSettingsView: View {
    @Environment(\.dismiss) private var dismiss
    @ObservedObject var session: DJSession
    @State private var draft: LANSettings
    @State private var confirmingDisconnect = false
    @State private var connectionError: String?
    @State private var manualRoon: Bool
    @State private var collections: Bool
    @State private var findingRoon = false
    @State private var choices: [RoonServer] = []
    @State private var choosingServer = false

    private var busy: Bool { session.busy || findingRoon }

    init(session: DJSession) {
        self.session = session
        var settings = session.settings
        if settings.roonPort.isEmpty { settings.roonPort = "9330" }
        _draft = State(initialValue: settings)
        _manualRoon = State(initialValue: !settings.roonHost.isEmpty)
        _collections = State(initialValue: !settings.roonCoreID.isEmpty)
    }

    private var canConnect: Bool {
        if draft.roon && manualRoon {
            if IPv4Address(draft.roonHost) == nil && IPv6Address(draft.roonHost) == nil { return false }
            if collections && draft.roonCoreID.isEmpty { return false }
        }
        if draft.lms && draft.lmsHost.isEmpty { return false }
        if draft.musicAssistant && draft.maHost.isEmpty { return false }
        if draft.hqplayer {
            if draft.hqpHost.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return false }
            if (draft.hqpUsername ?? "").isEmpty != (draft.hqpPassword ?? "").isEmpty { return false }
        }
        return draft.roon || draft.hasOtherPlayers
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Text("Allow Local Network access so HiPhi DJ can find your players.")
                        .foregroundStyle(.secondary)
                }
                Section {
                    Toggle("Roon", isOn: $draft.roon)
                    if draft.roon {
                        Toggle("Enter address manually", isOn: $manualRoon)
                        if manualRoon {
                            address(host: $draft.roonHost, port: $draft.roonPort, hostPrompt: "IP address")
                        } else if findingRoon {
                            ProgressView("Finding Roon Server…")
                        }
                        Toggle("Roon library", isOn: $collections)
                        if collections && manualRoon {
                            TextField("Paired Core ID", text: $draft.roonCoreID)
                            if UUID(uuidString: draft.roonCoreID) == nil && !draft.roonCoreID.isEmpty {
                                TextField("Broker ID", text: $draft.roonBrokerID)
                            }
                        }
                    }
                } footer: {
                    if draft.roon {
                        if !manualRoon { Text("HiPhi DJ finds Roon Server on your Wi-Fi.") }
                        Text("In Roon, go to Settings → Extensions and enable HiPhi DJ (iOS).")
                        if collections {
                            Text("Roon library adds track details and available lyrics. Choose a profile to edit Favorites and Listen Later.")
                        }
                    }
                }
                Section {
                    Toggle("Lyrion Music Server (LMS)", isOn: $draft.lms)
                    if draft.lms {
                        address(host: $draft.lmsHost, port: $draft.lmsPort)
                        TextField("Username", text: $draft.lmsUser).textContentType(.username)
                        SecureField("Password", text: $draft.lmsPassword).textContentType(.password)
                    }
                } footer: {
                    if draft.lms { Text("Enter a username and password only if your server requires them. Use a trusted network.") }
                }
                Section {
                    Toggle("Music Assistant", isOn: $draft.musicAssistant)
                    if draft.musicAssistant {
                        address(host: $draft.maHost, port: $draft.maPort)
                        Toggle("Use TLS", isOn: $draft.maTLS)
                        SecureField("Access token", text: $draft.maToken)
                    }
                } footer: {
                    if draft.musicAssistant && !draft.maTLS {
                        Text("With TLS off, anyone who can read your network traffic can see the token. Use a trusted network.")
                    }
                }
                Section {
                    Toggle("OpenHome", isOn: $draft.openhome)
                    Toggle("UPnP", isOn: $draft.upnp)
                    Toggle("Amplifiers", isOn: $draft.devices)
                } header: {
                    Text("Network discovery")
                }
                Section {
                    Toggle("HQPlayer", isOn: $draft.hqplayer)
                    if draft.hqplayer {
                        LabeledContent("Server") {
                            TextField("HQPlayer host", text: $draft.hqpHost, prompt: Text("Host or IP address"))
                                .accessibilityIdentifier("HQPlayer host")
                                .keyboardType(.URL).multilineTextAlignment(.trailing)
                        }
                        LabeledContent("Control port") {
                            TextField("HQPlayer port", text: $draft.hqpPort)
                                .accessibilityIdentifier("HQPlayer port")
                                .keyboardType(.numberPad).multilineTextAlignment(.trailing)
                        }
                        DisclosureGroup("Web access for profiles") {
                            LabeledContent("Web port") {
                                TextField("HQPlayer web port", text: Binding(
                                    get: { draft.hqpWebPort ?? "8088" }, set: { draft.hqpWebPort = $0 }))
                                    .keyboardType(.numberPad).multilineTextAlignment(.trailing)
                            }
                            TextField("Username", text: Binding(
                                get: { draft.hqpUsername ?? "" }, set: { draft.hqpUsername = $0 }))
                                .textContentType(.username)
                            SecureField("Password", text: Binding(
                                get: { draft.hqpPassword ?? "" }, set: { draft.hqpPassword = $0 }))
                                .textContentType(.password)
                            Text("Use your HQPlayer Embedded login on a trusted network. Changing the server or either port clears the login.")
                                .font(.footnote).foregroundStyle(.secondary)
                        }
                    }
                } footer: {
                    if draft.hqplayer {
                        Text("Pin a room and choose Pair HQPlayer in Controls. Pairing doesn’t change the audio route.")
                    }
                }
                if session.lanEnabled {
                    Section {
                        Button("Disconnect local players", role: .destructive) { confirmingDisconnect = true }
                    }
                }
            }
            .disabled(busy)
            .interactiveDismissDisabled(busy)
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            .scrollDismissesKeyboard(.interactively)
            .hiPhiSurface()
            .navigationTitle("Local network")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                        .disabled(busy)
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(session.lanEnabled ? "Apply" : "Connect") {
                        Task { await connect() }
                    }
                    .disabled(!canConnect || busy)
                }
            }
            .confirmationDialog("Choose a Roon Server", isPresented: $choosingServer, titleVisibility: .visible) {
                ForEach(choices) { server in
                    Button("\(server.name) · \(server.host)") {
                        Task { await apply(server) }
                    }
                }
            }
            .alert("Couldn’t connect", isPresented: Binding(
                get: { connectionError != nil },
                set: { if !$0 { connectionError = nil } }
            )) {
                Button("OK", role: .cancel) {}
            } message: {
                Text(connectionError ?? "")
            }
            .alert("Disconnect all local players?", isPresented: $confirmingDisconnect) {
                Button("Disconnect", role: .destructive) {
                    dismiss()
                    Task { await session.disconnectLAN() }
                }
                Button("Cancel", role: .cancel) {}
            }
        }
    }

    private func connect() async {
        guard draft.roon && !manualRoon else {
            await apply(nil)
            return
        }
        findingRoon = true
        defer { findingRoon = false }
        do {
            let servers = try await session.lan.discoverRoon()
            guard let first = servers.first else {
                connectionError = "No Roon Server found. Check Wi-Fi and Local Network access, or enter the server’s IP address."
                return
            }
            if servers.count == 1 && (draft.roonServerID == nil || draft.roonServerID == first.id) {
                await apply(first)
            } else {
                choices = servers
                choosingServer = true
            }
        } catch {
            connectionError = error.localizedDescription
        }
    }

    private func apply(_ server: RoonServer?) async {
        var settings = draft
        if settings.roon {
            settings.roonServerID = server?.id
            if let server {
                // Persist identity only. The address and advertised port belong to this connection.
                settings.roonHost = ""
                settings.roonPort = "9330"
                settings.roonCoreID = collections ? server.id : ""
                settings.roonBrokerID = ""
            } else if !collections {
                settings.roonCoreID = ""
                settings.roonBrokerID = ""
            }
        }
        await session.connectLAN(settings, server: server)
        if let message = session.message {
            connectionError = message
        } else {
            dismiss()
        }
    }

    @ViewBuilder
    private func address(host: Binding<String>, port: Binding<String>, hostPrompt: String = "Host or IP address") -> some View {
        LabeledContent("Server") {
            TextField("Server", text: host, prompt: Text(hostPrompt))
                .keyboardType(.URL)
                .multilineTextAlignment(.trailing)
        }
        LabeledContent("Port") {
            TextField("Port", text: port)
                .keyboardType(.numberPad)
                .multilineTextAlignment(.trailing)
        }
    }
}
