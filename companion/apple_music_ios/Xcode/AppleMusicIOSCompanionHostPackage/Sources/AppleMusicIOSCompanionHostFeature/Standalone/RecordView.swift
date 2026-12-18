import HiPhiDJ
import SwiftUI

struct PlayingDetails: Decodable {
    struct Credit: Decodable { let name: String }
    struct Lyrics: Decodable {
        let author: String?
        let publisher: String?
        let text: String?
        let lrc: String?
    }
    let track: DJTrack
    let lyrics: Lyrics?
    let lyricsUnavailable: String?
    let hasRoonDetails: Bool
    let credits: [Credit]
    let genres: [String]
    let year: Int?
    let label: String?
}

@MainActor
struct RecordView<Cover: View>: View {
    @ObservedObject var session: DJSession
    let roomID: String
    let track: DJTrack
    let showLyrics: Bool
    @ViewBuilder var cover: () -> Cover
    @State private var details: PlayingDetails?
    @State private var failure: String?
    @State private var timed: [LyricLine] = []
    @State private var refreshing = false
    @State private var question = ""
    @State private var answer = ""
    @State private var asking = false
    @State private var inquiry: Task<Void, Never>?
    @State private var reload = 0
    @State private var selection: Tab?
    @State private var showingLAN = false
    private enum Tab { case info, lyrics, question }
    private var tab: Tab { selection ?? (showLyrics ? .lyrics : .info) }
    private var isRoon: Bool { roomID.hasPrefix("roon:") }
    private var active: Bool {
        guard session.selectedID == roomID, let current = session.room?.current else { return false }
        return current.sameRecording(as: track) && current.artworkKey == track.artworkKey && current.duration == track.duration
    }

    var body: some View {
        VStack(spacing: 12) {
            if isRoon || session.modelAvailable || tab == .question {
                Picker("Track details", selection: Binding(get: { tab }, set: { selection = $0 })) {
                    Text("Info").tag(Tab.info)
                    if isRoon { Text("Lyrics").tag(Tab.lyrics) }
                    if session.modelAvailable || tab == .question { Text("Ask").tag(Tab.question) }
                }
                .pickerStyle(.segmented).padding(.horizontal)
            }
            if !active {
                ContentUnavailableView("The track changed", systemImage: "music.note", description: Text("Tap Done to see what’s playing."))
            } else if tab == .lyrics, !timed.isEmpty, let room = session.room, room.seekPosition != nil {
                SyncedLyrics(room: room, sample: session.positionDate, lines: timed, attribution: attribution)
            } else {
                ScrollView {
                    VStack(alignment: .leading, spacing: 20) {
                        if tab == .info { cover().frame(maxWidth: .infinity) }
                        TrackView(track: track)
                        if refreshing { ProgressView("Reading track details…") }
                        if let failure {
                            Text(failure).foregroundStyle(.secondary)
                            Button("Try again") { reload += 1 }
                        }
                        switch tab {
                        case .info:
                            if !facts.isEmpty {
                                Divider()
                                ForEach(facts.indices, id: \.self) { index in
                                    LabeledContent(facts[index].0, value: facts[index].1)
                                }
                            }
                            if let names = details?.credits.map(\.name), !names.isEmpty {
                                Divider()
                                Text("Credits").font(.headline)
                                Text(names.joined(separator: ", ")).textSelection(.enabled)
                            }
                            if isRoon && !refreshing && failure == nil && details?.hasRoonDetails == false {
                                recovery
                            }
                        case .lyrics:
                            if let lyrics = details?.lyrics, let text = lyrics.text ?? lyrics.lrc {
                                Text(text).font(.title3).lineSpacing(7).textSelection(.enabled)
                                Text(attribution).foregroundStyle(.secondary).font(.footnote)
                            } else if !refreshing, failure == nil {
                                recovery
                            }
                        case .question:
                            TextField("Ask about this track", text: $question, axis: .vertical)
                                .textFieldStyle(.roundedBorder)
                            Button("Ask", systemImage: "bubble.left") { inquiry = Task { await ask() } }
                                .disabled(asking || question.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                            if asking { ProgressView("Thinking…") }
                            if !answer.isEmpty { Text(answer).textSelection(.enabled) }
                            Text("\(session.modelName) can make mistakes. Asking won’t change playback.")
                                .font(.footnote).foregroundStyle(.secondary)
                        }
                    }.frame(maxWidth: .infinity, alignment: .leading).padding()
                }
            }
        }
        .hiPhiSurface()
        .navigationBarTitleDisplayMode(.inline).navigationTitle("Track details")
        .sheet(isPresented: $showingLAN) { LANSettingsView(session: session) }
        // Leaving the page or picking another model stops a question still running on the device.
        .onDisappear { inquiry?.cancel() }
        .onChange(of: session.modelRevision) { _, _ in inquiry?.cancel() }
        .task(id: Fetch(track: track, status: session.libraryStatus, reload: reload)) {
            details = nil
            failure = nil
            timed = []
            guard let room = session.room, room.id == roomID, isRoon else { return }
            refreshing = true
            defer { if !Task.isCancelled { refreshing = false } }
            do {
                let result = try await session.lan.details(in: room)
                guard !Task.isCancelled, active else { return }
                guard let result, result.track.sameRecording(as: track), result.track.artworkKey == track.artworkKey else {
                    failure = "Track details aren’t ready yet. Try again in a moment."
                    return
                }
                details = result
                timed = LyricLine.parse(result.lyrics?.lrc ?? "")
            } catch { if !Task.isCancelled { failure = error.localizedDescription } }
        }
    }

    private struct Fetch: Equatable { let track: DJTrack; let status: LibraryStatus; let reload: Int }
    private var attribution: String {
        [details?.lyrics?.author, details?.lyrics?.publisher].compactMap { $0 }.joined(separator: " · ")
    }
    @ViewBuilder private var recovery: some View {
        if let reason = session.libraryStatus.reason {
            if session.libraryStatus == .connecting {
                ProgressView(reason)
            } else {
                Text(reason).foregroundStyle(.secondary)
                Button("Local network settings") { showingLAN = true }
            }
        } else if let details {
            Text(details.lyricsUnavailable ?? "No lyrics for this track.").foregroundStyle(.secondary)
            Button(tab == .lyrics ? "Refresh lyrics" : "Refresh details") { reload += 1 }
        }
    }
    private var facts: [(String, String)] {
        let song = details?.track ?? track
        var fields = [(String, String)]()
        if let year = details?.year, year > 0 { fields.append(("Released", String(year))) }
        if let label = details?.label, !label.isEmpty { fields.append(("Label", label)) }
        if let names = details?.genres, !names.isEmpty { fields.append(("Genre", names.joined(separator: ", "))) }
        else if let genre = song.genre { fields.append(("Genre", genre)) }
        if let composer = song.composer { fields.append(("Composer", composer)) }
        if let number = song.discNumber { fields.append(("Disc", String(number))) }
        if let number = song.trackNumber { fields.append(("Track", String(number))) }
        if let duration = song.duration { fields.append(("Duration", songTime(duration))) }
        if let format = song.format { fields.append(("Format", format)) }
        if let rate = song.sampleRate { fields.append(("Sample rate", "\(rate) Hz")) }
        if let bits = song.bitDepth { fields.append(("Bit depth", "\(bits) bit")) }
        if let bitrate = song.bitrate { fields.append(("Bit rate", "\(bitrate) kbps")) }
        return fields
    }

    private func ask() async {
        guard !asking else { return }
        asking = true
        defer { asking = false }
        let recording = track
        let context = facts.map { "\($0.0): \($0.1)" } + (details?.credits.map { "Credit: \($0.name)" } ?? [])
        do {
            let reply = try await session.dj.ask(question, about: recording, facts: context)
            if !Task.isCancelled { answer = reply }
        } catch {
            if !Task.isCancelled { answer = error.localizedDescription }
        }
    }
}

private struct SyncedLyrics: View {
    let room: DJRoom
    let sample: Date
    let lines: [LyricLine]
    let attribution: String
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var follow = true

    var body: some View {
        ScrollViewReader { reader in
            TimelineView(.periodic(from: .now, by: 0.5)) { clock in
                let seconds = room.position(at: clock.date, since: sample)
                let current = lines.lastIndex { $0.time <= seconds }
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 16) {
                        ForEach(lines.indices, id: \.self) { index in
                            Text(lines[index].text)
                                .font(.title2.weight(index == current ? .bold : .regular))
                                .foregroundStyle(index == current ? Color.accentColor : Color.secondary)
                                .frame(maxWidth: .infinity, alignment: .leading).id(index)
                        }
                        Text(attribution).font(.footnote).foregroundStyle(.secondary)
                    }.padding()
                }
                .simultaneousGesture(DragGesture().onChanged { _ in follow = false })
                .onChange(of: current, initial: true) { _, index in
                    guard follow, let index else { return }
                    withAnimation(reduceMotion ? nil : .easeOut(duration: 0.25)) { reader.scrollTo(index, anchor: .center) }
                }
                .safeAreaInset(edge: .bottom) {
                    if !follow { Button("Follow lyrics") {
                        follow = true
                        if let current { reader.scrollTo(current, anchor: .center) }
                    }.buttonStyle(.borderedProminent).foregroundStyle(Color("HiPhiCanvas")) }
                }
            }
        }
    }
}
