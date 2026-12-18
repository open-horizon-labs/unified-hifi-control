import HiPhiDJ
import SwiftUI

@MainActor
struct DJDiagnostics: View {
    let performance: DJPerformance

    var body: some View {
        let trace = performance.trace
        List {
            if trace.entries.isEmpty {
                ContentUnavailableView("No DJ request yet", systemImage: "music.note.list",
                    description: Text("Your next request and the DJ’s picks will appear here."))
            } else {
                Section {
                    ForEach(trace.entries) { entry in
                        VStack(alignment: .leading, spacing: 5) {
                            HStack(alignment: .firstTextBaseline) {
                                Text(entry.stage).font(.headline)
                                Spacer()
                                Text("\(entry.elapsed, specifier: "%.2f") s")
                                    .monospacedDigit().font(.caption).foregroundStyle(.secondary)
                            }
                            if entry.stage.hasPrefix("Apple input") {
                                DisclosureGroup("View prompt") {
                                    Text(verbatim: entry.detail).font(.footnote).textSelection(.enabled)
                                }
                            } else {
                                Text(verbatim: entry.detail).font(.subheadline).textSelection(.enabled)
                            }
                        }
                        .padding(.vertical, 3)
                    }
                } header: {
                    Text("Last request")
                } footer: {
                    Text("The next request replaces this log. If you share it, others can see your request, model prompts, tracks and preferences.")
                }
                Section {
                    ShareLink(item: trace.report) { Label("Share diagnostics", systemImage: "square.and.arrow.up") }
                }
            }
        }
        .hiPhiSurface()
        .navigationTitle("DJ diagnostics")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if !trace.entries.isEmpty {
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Clear diagnostics", systemImage: "trash", role: .destructive) {
                        performance.clearTrace()
                    }
                }
            }
        }
    }
}

@MainActor
struct DJDirection: View {
    @ObservedObject var session: DJSession
    private var set: DJPerformance { session.performance }
    @State private var showingDiagnostics = false

    var body: some View {
        if set.direction != nil || set.activity != nil || set.notice != nil || set.confirmation != nil {
            VStack(alignment: .leading, spacing: 6) {
                Divider()
                if let direction = set.direction {
                    HStack {
                        Text(direction).font(.headline).fixedSize(horizontal: false, vertical: true)
                        Spacer()
                        if set.confirmation == nil && set.activity == nil {
                            Button(set.active ? "End set" : "Clear") { session.endSet() }
                                .accessibilityHint("Clears the DJ request without changing the queue.")
                                .frame(minHeight: 44)
                        }
                    }
                }
                if let next = set.next {
                    Text("Next · \(next.title) — \(next.artist)").foregroundStyle(.secondary)
                }
                if let activity = set.activity {
                    HStack {
                        ProgressView().controlSize(.small)
                        Text(activity).foregroundStyle(.secondary)
                        Spacer()
                        Button("Cancel") { set.interrupt() }.frame(minHeight: 44)
                    }
                }
                if let confirmation = set.confirmation {
                    Text(confirmation).fixedSize(horizontal: false, vertical: true)
                    HStack {
                        Button("Add to end") { set.accept() }
                            .buttonStyle(.borderedProminent).foregroundStyle(Color("HiPhiCanvas"))
                        Button("Cancel", role: .cancel) { session.endSet() }.buttonStyle(.bordered)
                    }
                    .controlSize(.large)
                }
                if let notice = set.notice {
                    HStack(alignment: .top) {
                        Text(notice).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                        Spacer()
                        Button("Dismiss", systemImage: "xmark.circle.fill") { set.dismissNotice() }
                            .labelStyle(.iconOnly).frame(minWidth: 44, minHeight: 44)
                    }
                    if !set.trace.entries.isEmpty {
                        Button("DJ diagnostics") { showingDiagnostics = true }.frame(minHeight: 44)
                            .sheet(isPresented: $showingDiagnostics) {
                                NavigationStack {
                                    DJDiagnostics(performance: set)
                                        .toolbar {
                                            ToolbarItem(placement: .confirmationAction) {
                                                Button("Done") { showingDiagnostics = false }
                                            }
                                        }
                                }
                            }
                    }
                }
            }
            .font(.subheadline).buttonStyle(.borderless)
        }
    }
}

@MainActor
struct DJRequestBar: View {
    @ObservedObject var session: DJSession
    let discover: (String, SelectionMode) -> Void
    let askHQPlayer: (String) -> Void
    @State private var speech = DJDictation()
    @State private var text = ""
    @FocusState.Binding var focused: Bool
    @Environment(\.scenePhase) private var phase
    private var term: String { text.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var addressesHQPlayer: Bool { term.contains(#/(?i)\bhq\s*(?:player|p)\b/#) }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            if !focused && !speech.recording && term.isEmpty {
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 8) { cues }.fixedSize(horizontal: true, vertical: false)
                    ScrollView(.horizontal) { HStack(spacing: 8) { cues } }.scrollIndicators(.hidden)
                }
                .buttonStyle(.bordered).buttonBorderShape(.capsule).font(.subheadline.weight(.medium))
                .disabled(session.busy).frame(maxWidth: .infinity)
            }
            if let issue = speech.issue, term.isEmpty { Text(issue).font(.footnote).foregroundStyle(.secondary) }
            HStack(spacing: 0) {
                let prompt = speech.recording ? "Listening…" : session.modelAvailable ? "Song, artist or mood" : "Search songs, artists or albums"
                TextField("Music request", text: $text,
                          prompt: Text(prompt).foregroundStyle(Color.primary.opacity(0.7)), axis: .vertical)
                    .accessibilityLabel("Music request").accessibilityIdentifier("Music request")
                    .textFieldStyle(.plain).focused($focused).lineLimit(1...4)
                    .disabled(speech.recording).submitLabel(.send).onSubmit { send() }
                    .padding(.leading, 16).padding(.vertical, 10)
                if speech.recording || speech.preparing {
                    Button("Stop dictation", systemImage: "stop.circle.fill") { speech.stop() }
                        .foregroundStyle(.red).font(.title2).frame(width: 44, height: 44)
                } else if term.isEmpty {
                    Button("Dictate request", systemImage: "mic.fill") {
                        focused = false
                        Task { await speech.start() }
                    }.frame(width: 44, height: 44)
                } else {
                    Button("Clear request", systemImage: "xmark.circle.fill") { text = ""; focused = false }
                        .foregroundStyle(.secondary).frame(width: 44, height: 44)
                    Button("Send request", systemImage: "arrow.up.circle.fill") { send() }
                        .font(.title).frame(width: 44, height: 44).disabled(session.busy)
                        .accessibilityHint(addressesHQPlayer ? "Opens HQPlayer for review." :
                            session.modelAvailable ? "Plays now. Touch and hold for a preview." : "Searches this player’s catalog.")
                        .contextMenu {
                            if session.room?.hqpTarget != nil {
                                Button("Ask about HQPlayer", systemImage: "waveform.path") { sendToHQPlayer() }
                            }
                            if session.modelAvailable && !addressesHQPlayer {
                                Button("Preview without playing", systemImage: "music.note.list") { send(preview: true) }
                            }
                        }
                }
            }
            .padding(.trailing, 3).frame(minHeight: 50)
            .background(Color(uiColor: .secondarySystemFill), in: RoundedRectangle(cornerRadius: 24))
            .buttonStyle(.borderless).labelStyle(.iconOnly)
        }
        .frame(maxWidth: 560).padding(.horizontal, 16).padding(.vertical, 6)
        .frame(maxWidth: .infinity).background(Color("HiPhiCanvas").ignoresSafeArea(edges: .bottom))
        .onChange(of: speech.transcript) { _, words in text = words }
        .onChange(of: phase) { _, value in
            if value == .background || (value == .inactive && speech.recording) { speech.stop() }
        }
        .onDisappear { speech.stop() }
    }

    @ViewBuilder private var cues: some View {
        if session.modelAvailable {
            if session.room?.current != nil {
                Button("More like this") { session.requestMusic("More like this") }
                    .accessibilityHint(session.room?.playing == true ? "Adds similar music to the queue." : "Starts similar music now.")
            }
            Button("Surprise me") { session.requestMusic("Surprise me") }
            if session.room?.current != nil {
                Button("Not this") { session.requestMusic("Not this") }
            }
        } else {
            if session.room?.id.hasPrefix("roon:") == true {
                Button("Surprise me") { session.requestMusic("Surprise me") }
            }
            Button("Mix from history", systemImage: "shuffle") { discover("", .mix) }
        }
    }

    private func sendToHQPlayer() {
        focused = false
        askHQPlayer(term)
        if session.room?.hqpTarget != nil { text = "" }
    }

    private func send(preview: Bool = false) {
        guard !term.isEmpty, !session.busy else { return }
        if addressesHQPlayer { sendToHQPlayer(); return }
        focused = false
        if session.modelAvailable { session.requestMusic(term, preview: preview) }
        else { discover(term, .search) }
        text = ""
    }
}
