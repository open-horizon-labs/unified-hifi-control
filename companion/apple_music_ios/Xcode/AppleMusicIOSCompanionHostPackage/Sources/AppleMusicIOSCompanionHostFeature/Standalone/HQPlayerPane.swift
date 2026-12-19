import HiPhiDJ
import SwiftUI

@MainActor
struct HQPlayerPane: View {
    @ObservedObject var session: DJSession
    @State private var player: HQPlayerSession
    @State private var question: String
    @State private var submitted = false
    @State private var sharing = false
    @State private var choice: HQChoice?
    @State private var pendingProfile: String?
    @State private var scrub: Double?
    @FocusState private var asking: Bool
    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var phase

    init(session: DJSession, route: HQPlayerRoute) {
        self.session = session
        _question = State(initialValue: route.question)
        _player = State(initialValue: HQPlayerSession(session: session, scope: route.scope))
    }

    var body: some View {
        Form {
            if !player.current {
                ContentUnavailableView("Room unavailable", systemImage: "link.badge.plus",
                    description: Text("Return to Controls to check the room and its HQPlayer pairing."))
            } else {
                if let data = player.snapshot, data.status.connected {
                    signal(data)
                    assistant
                    if let options = data.status.options {
                        Section("Output pipeline") {
                            ForEach([HQPlayerSetting.mode, .samplerate, .filter1x, .filterNx, .shaper], id: \.rawValue) { setting in
                                settingRow(setting, selection: options[setting])
                            }
                        }
                        Section("Processing") {
                            ForEach([HQPlayerSetting.matrixProfile, .junkFilter, .convolution, .adaptiveVolume], id: \.rawValue) { setting in
                                settingRow(setting, selection: options[setting])
                            }
                        }
                    } else {
                        Section("Output pipeline") {
                            Text(data.status.optionsUnavailableReason ?? "HQPlayer hasn’t reported its settings. Pull to refresh.")
                        }
                    }
                    profiles(data)
                    playback(data)
                } else if player.activity != nil {
                    ProgressView("Connecting to HQPlayer…")
                } else {
                    ContentUnavailableView("HQPlayer offline", systemImage: "waveform.slash",
                        description: Text("Check \(session.settings.hqpHost) and allow network control in HQPlayer."))
                    Button("Reconnect") { Task { await player.refresh() } }
                }
                if let room = session.room, player.scope.room != player.scope.target {
                    Section {
                        Button("Unpair HQPlayer", role: .destructive) {
                            Task {
                                await session.pairHQPlayer(nil, in: room)
                                if session.room?.hqpTarget == nil { dismiss() }
                                else { player.error = session.message }
                            }
                        }
                    } footer: {
                        Text("Removes HQPlayer controls from \(room.name). Playback and routing stay as they are.")
                    }
                }
            }
        }
        .hiPhiSurface()
        .navigationTitle("HQPlayer")
        .navigationBarTitleDisplayMode(.inline)
        .scrollDismissesKeyboard(.interactively)
        .disabled(player.busy)
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                if player.current, player.snapshot?.status.connected == true {
                    Button("Ask another model", systemImage: "square.and.arrow.up") { sharing = true }
                        .disabled(player.busy)
                }
                if let activity = player.activity {
                    ProgressView().accessibilityLabel(activity)
                } else {
                    Button("Refresh HQPlayer", systemImage: "arrow.clockwise") { Task { await player.refresh() } }
                        .disabled(!player.current)
                }
            }
        }
        .refreshable { await player.refresh() }
        .task(id: phase) {
            guard phase == .active else { player.suspend(); return }
            let initial = submitted ? "" : question
            submitted = true
            await player.open(question: initial)
        }
        .onDisappear { player.suspend() }
        .onChange(of: session.rooms) { _, _ in
            Task { await player.followPlayback() }
        }
        .onChange(of: session.modelRevision) { _, _ in
            player.modelChanged()
        }
        .onChange(of: player.snapshot?.room.current) { _, _ in
            scrub = nil
            player.clearAnswer()
        }
        .onChange(of: player.current) { _, current in
            if !current { choice = nil; pendingProfile = nil; sharing = false; player.suspend() }
            else if phase == .active { Task { await player.open(question: "") } }
        }
        .sheet(isPresented: $sharing) {
            HQPlayerShare(player: player)
        }
        .sheet(item: $choice) { list in
            HQChoiceList(list: list) { value in
                choice = nil
                if let setting = list.setting { change(.set(setting, value)) }
                else { pendingProfile = value }
            }
        }
        .confirmationDialog("Restart HQPlayer and load \(pendingProfile ?? "")?", isPresented: Binding(
            get: { pendingProfile != nil }, set: { if !$0 { pendingProfile = nil } }),
            titleVisibility: .visible, presenting: pendingProfile) { profile in
                Button("Load \(profile) and restart", role: .destructive) { change(.load(profile)) }
            } message: { _ in Text("Playback will stop while HQPlayer restarts.") }
        .alert("HQPlayer", isPresented: Binding(get: { player.error != nil }, set: { if !$0 { player.error = nil } })) {
            Button("OK", role: .cancel) {}
        } message: { Text(player.error ?? "") }
    }

    private func signal(_ data: HQPlayerSnapshot) -> some View {
        Section {
            VStack(alignment: .leading, spacing: 6) {
                Label(session.room?.name ?? data.room.name, systemImage: "waveform.path")
                    .font(.headline).foregroundStyle(Color.accentColor)
                if let pipeline = data.status.pipeline {
                    Text([pipeline.mode, pipeline.rate > 0 ? rateLabel(pipeline.rate) : ""]
                        .filter { !$0.isEmpty }.joined(separator: " · "))
                        .font(.title2.bold().monospacedDigit())
                    Text([pipeline.filter, pipeline.shaper].filter { !$0.isEmpty }.joined(separator: " · "))
                        .font(.subheadline).textSelection(.enabled)
                }
                Text([data.status.host ?? session.settings.hqpHost, data.status.pipeline?.state ?? ""]
                    .filter { !$0.isEmpty }.joined(separator: " · "))
                    .font(.footnote).foregroundStyle(.secondary)
            }.padding(.vertical, 4)
        } header: { Text("Active signal") }
    }

    @ViewBuilder private var assistant: some View {
        if session.modelAvailable {
            Section {
                HStack(alignment: .bottom) {
                    TextField("Ask about HQPlayer", text: $question,
                              prompt: Text("Ask about HQPlayer").foregroundStyle(.secondary), axis: .vertical)
                        .focused($asking).lineLimit(1...4).submitLabel(.send).onSubmit(ask)
                        .onChange(of: question) { _, _ in player.clearAnswer() }
                    Button("Ask \(session.modelName)", systemImage: "arrow.up.circle.fill", action: ask)
                        .font(.title2).labelStyle(.iconOnly).buttonStyle(.borderless)
                        .disabled(question.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
                if let answer = player.answer {
                    Text(answer.text).textSelection(.enabled)
                    if let proposal = answer.proposal {
                        Button(proposal.action.summary) { Task { await player.apply(proposal) } }
                        if case .load = proposal.action { Text("Loading this profile restarts HQPlayer and interrupts playback.") }
                    }
                }
            } header: { Text(session.modelName) } footer: {
                if player.answer == nil { Text("Ask about a filter or suggest a change. You decide what to apply.") }
            }
        } else if !question.isEmpty {
            Section {
                Text("\(session.modelName) isn’t available. Choose a model in Settings → Language model, or change the settings below.")
            }
        }
    }

    private func ask() {
        let text = question.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return }
        asking = false
        Task { await player.ask(text) }
    }

    private func change(_ action: HQPlayerAction) {
        Task { await player.change(action) }
    }

    @ViewBuilder private func settingRow(_ setting: HQPlayerSetting, selection: HQPlayerSelection?) -> some View {
        if let selection, !selection.choices.isEmpty {
            switch setting {
            case .convolution, .adaptiveVolume, .random:
                Toggle(setting.label, isOn: Binding(get: { selection.current == "true" }, set: {
                    change(.set(setting, String($0)))
                }))
            default:
                let label = setting == .shaper ? shaperLabel : setting.label
                choose(HQChoice(title: label, setting: setting, current: selection.current, choices: selection.choices))
            }
        }
    }

    private var shaperLabel: String {
        let pipeline = player.snapshot?.status
        let mode = pipeline?.options?[.mode].current ?? pipeline?.pipeline?.mode ?? ""
        if mode.hasPrefix("SDM") || mode.hasPrefix("DSD") { return "Modulator" }
        return mode == "PCM" ? "Dither / noise shaper" : "Shaper / modulator"
    }

    private func choose(_ list: HQChoice) -> some View {
        Button { choice = list } label: {
            HStack(spacing: 10) {
                ViewThatFits(in: .horizontal) {
                    HStack {
                        Text(list.title).foregroundStyle(.primary).fixedSize()
                        Spacer()
                        Text(list.selected).foregroundStyle(Color.accentColor).fixedSize()
                    }
                    VStack(alignment: .leading, spacing: 4) {
                        Text(list.title).foregroundStyle(.primary)
                        Text(list.selected).foregroundStyle(Color.accentColor).fixedSize(horizontal: false, vertical: true)
                    }.frame(maxWidth: .infinity, alignment: .leading)
                }
                Image(systemName: "chevron.right").font(.footnote.bold()).foregroundStyle(.secondary)
            }.contentShape(Rectangle())
        }.buttonStyle(.plain).accessibilityLabel(list.title).accessibilityValue(list.selected)
    }

    private func profiles(_ data: HQPlayerSnapshot) -> some View {
        Section {
            if !player.profiles.isEmpty {
                choose(HQChoice(title: "Load profile", setting: nil, current: data.status.activeProfile ?? "", choices: player.profiles))
            } else {
                if let active = data.status.activeProfile { LabeledContent("Active profile", value: active) }
                Text(player.profileIssue ?? (player.hasWebLogin ? "No saved profiles." :
                    "Add your HQPlayer Embedded web login in Local network settings to load profiles."))
                    .foregroundStyle(.secondary)
            }
        } header: { Text("Saved profiles") }
    }

    private func playback(_ data: HQPlayerSnapshot) -> some View {
        let room = data.room
        return Section {
            HStack {
                transport(.previous, "Previous", "backward.fill").disabled(!data.canPrevious)
                transport(.playPause, room.playing ? "Pause" : "Play", room.playing ? "pause.fill" : "play.fill")
                transport(.stop, "Stop", "stop.fill")
                transport(.next, "Next", "forward.fill").disabled(!data.canNext)
                if let muted = data.muted {
                    transport(.mute, muted ? "At minimum volume" : "Mute", muted ? "speaker.slash.fill" : "speaker.wave.2.fill")
                        .disabled(muted)
                }
            }.buttonStyle(.borderless)
            if room.canSeek, let duration = room.current?.duration, duration > 0, room.seekPosition != nil {
                TimelineView(.periodic(from: .now, by: 1)) { clock in
                    let time = min(duration, max(0, scrub ?? room.position(at: clock.date, since: player.receivedAt)))
                    HStack {
                        Text(songTime(time))
                        Slider(value: Binding(get: { time }, set: { scrub = $0 }), in: 0...duration) { moving in
                            if !moving, let value = scrub {
                                scrub = nil
                                Task { await player.change(.control(.seek, value.rounded(.down)), recording: room.current) }
                            }
                        }.accessibilityLabel("HQPlayer position")
                        Text(songTime(duration))
                    }.font(.caption.monospacedDigit())
                }
            }
            if let level = player.volume.projectedVolume(in: room), let low = room.volumeMin,
               let high = room.volumeMax, let step = room.volumeStep, low < high, step > 0 {
                RoomVolumeBar(level: level, range: low...high, step: step, scale: room.volumeScale,
                              setLevel: { change(.control(.volumeSet, $0)) }) {
                    player.adjust($0, in: room)
                }.buttonStyle(.borderless).id(room.outputID)
            }
            if let options = data.status.options {
                settingRow(.repeatMode, selection: options[.repeatMode])
                settingRow(.random, selection: options[.random])
            }
        } header: { Text("HQPlayer playback") } footer: {
            if player.scope.room != player.scope.target {
                Text("These controls go directly to HQPlayer. Use the main player to control \(session.room?.provider ?? "the source").")
            }
        }
    }

    private func transport(_ action: HQPlayerControl, _ title: String, _ image: String) -> some View {
        Button { change(.control(action, nil)) } label: {
            Label(title, systemImage: image).labelStyle(.iconOnly).font(.title3)
                .frame(maxWidth: .infinity, minHeight: 44).contentShape(Rectangle())
        }
    }
}

/// Nothing leaves the app unless the listener chooses a destination in the share sheet.
private struct HQPlayerShare: View {
    let player: HQPlayerSession
    @State private var handoff = HQPlayerHandoff()
    @State private var shared: (prompt: String, tools: HQPlayerTools)?
    @State private var result: HQPlayerAnswer?
    @State private var issue: String?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    if let shared {
                        ShareLink(item: shared.prompt) { Label("Share settings", systemImage: "square.and.arrow.up") }
                            .accessibilityLabel("Share settings")
                    }
                } header: { Text("Ask in another app") } footer: {
                    Text("Share the signal, controls, available choices and profile names with your assistant. Room IDs and login details stay here.")
                }
                Section {
                    PasteButton(payloadType: String.self) { replies in
                        guard let reply = replies.first, let shared, let snapshot = player.snapshot else { return }
                        issue = nil
                        result = nil
                        do {
                            let reviewed = try handoff.review(reply, tools: shared.tools)
                            if let proposal = reviewed.proposal {
                                _ = try player.tools(snapshot).validate(proposal)
                            }
                            result = reviewed
                        } catch { issue = error.localizedDescription }
                    }.disabled(player.busy || shared == nil || player.snapshot == nil)
                    if let result {
                        Text(result.text)
                        if let proposal = result.proposal {
                            Button(proposal.action.summary) {
                                dismiss()
                                Task { await player.apply(proposal) }
                            }.disabled(player.busy)
                        }
                    }
                    if let issue { Text(issue).foregroundStyle(.secondary) }
                } header: { Text("Review a suggestion") } footer: {
                    Text("Copy the JSON from your assistant, then paste it here. Nothing changes until you tap the action.")
                }
            }
            .hiPhiSurface()
            .navigationTitle("Ask another model").navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
            .task {
                guard shared == nil, let snapshot = player.snapshot else { return }
                do {
                    let tools = try player.tools(snapshot)
                    shared = (try handoff.prompt(tools: tools), tools)
                } catch { issue = error.localizedDescription }
            }
        }
    }
}

private func rateLabel(_ hz: Int) -> String {
    if hz == 0 { return "Auto" }
    return (Double(hz) / 1000).formatted(.number.precision(.fractionLength(0...3))) + " kHz"
}

private struct HQChoice: Identifiable {
    let title: String
    let setting: HQPlayerSetting?
    let current: String
    let choices: [String]
    var id: String { setting?.rawValue ?? "profile" }
    var selected: String { current.isEmpty ? "Choose" : display(current) }

    func display(_ value: String) -> String {
        if setting == .samplerate, let hz = Int(value) { return rateLabel(hz) }
        if setting == .repeatMode { return value.capitalized }
        return value
    }
}

private struct HQChoiceList: View {
    let list: HQChoice
    let select: (String) -> Void
    @State private var search = ""
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            List {
                ForEach(list.choices.indices, id: \.self) { index in
                    let value = list.choices[index]
                    if search.isEmpty || value.localizedCaseInsensitiveContains(search) || list.display(value).localizedCaseInsensitiveContains(search) {
                        Button {
                            if list.setting != nil && list.current == value { dismiss() }
                            else { select(value) }
                        } label: {
                            HStack {
                                Text(list.display(value)).foregroundStyle(.primary)
                                Spacer()
                                if list.current == value { Image(systemName: "checkmark") }
                            }.contentShape(Rectangle())
                        }.accessibilityAddTraits(value == list.current ? .isSelected : [])
                    }
                }
            }
            .hiPhiSurface()
            .navigationTitle(list.title).navigationBarTitleDisplayMode(.inline)
            .searchable(text: $search, prompt: "Find a setting")
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } } }
        }
    }
}
