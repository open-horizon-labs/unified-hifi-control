import HiPhiDJ
import SwiftUI

@MainActor
struct StandaloneView: View {
    enum Screen: String { case dj = "DJ", controls = "Controls" }
    @ObservedObject var session: DJSession
    let screen: Screen
    @State private var showingLAN = false
    @State private var query = ""
    @State private var selection: SelectionMode?
    @FocusState private var editing: Bool
    @FocusState private var composing: Bool
    private var listening: Bool { screen == .dj && session.room != nil }

    var body: some View {
        NavigationStack {
            Form {
                if let connection = session.roonConnection, connection.state == .authorizing,
                   let server = connection.server, let name = connection.extension {
                    Section {
                        Label("Authorize in Roon", systemImage: "person.badge.key.fill")
                            .font(.headline)
                        Text("In Roon, connect to **\(server)**. Open **Settings → Extensions** and select **Enable** beside **\(name)**.")
                        Button("Request approval again") {
                            Task { await session.requestRoonApprovalAgain() }
                        }
                        .disabled(session.busy)
                    } footer: {
                        Text("Not listed? Keep DJ open and check Roon on another device. Rooms appear here after approval.")
                    }
                }
                if let room = session.room {
                    if screen == .controls {
                        ListeningDeck(session: session, room: room, find: nil).id(room.id)
                        if session.settings.devices && room.id != "applemusic:iphone" {
                            Section {
                                NavigationLink("Amplifier") { AmplifierView(session: session) }
                            }
                        }
                    } else {
                        VStack(spacing: 8) {
                            ListeningDeck(session: session, room: room, find: discover, compact: composing).id(room.id)
                            if room.canSearch {
                                DJDirection(session: session)
                            } else {
                                Text("This player supports playback controls only. Pin another room to find music.")
                                    .font(.subheadline).foregroundStyle(.secondary)
                            }
                        }
                        .frame(maxWidth: 560).frame(maxWidth: .infinity)
                        .listRowInsets(EdgeInsets(top: 0, leading: 6, bottom: 0, trailing: 6))
                        .listRowBackground(Color.clear)
                    }
                } else {
                    chooseRoom
                    connections
                }
                if (session.busy && !session.refreshingRooms) || session.message != nil {
                    Section {
                        if session.busy && !session.refreshingRooms { ProgressView(session.activity) }
                        if let message = session.message {
                            Label(message, systemImage: "info.circle")
                        }
                    }
                }
                if let room = session.room {
                    if let notice = session.roomNotice { Text(notice).foregroundStyle(.secondary) }
                    if screen == .controls && session.rooms.count > 1 {
                        Section("Other rooms") {
                            ForEach(session.rooms) { candidate in
                                if candidate.id != room.id {
                                    Button { session.select(candidate) } label: {
                                        HStack(spacing: 12) {
                                            Image(systemName: candidate.playing ? "speaker.wave.2.fill" : "speaker")
                                            VStack(alignment: .leading, spacing: 3) {
                                                Text(candidate.name).font(.headline).foregroundStyle(.primary)
                                                Text(candidate.current.map { track in
                                                    [track.title, track.artist].filter { !$0.isEmpty }.joined(separator: " · ")
                                                } ?? candidate.provider)
                                                .font(.subheadline).foregroundStyle(.secondary).lineLimit(2)
                                            }
                                            Spacer()
                                            Image(systemName: "pin")
                                        }
                                        .frame(minHeight: 44).contentShape(Rectangle())
                                    }
                                    .disabled(session.busy)
                                    .accessibilityHint("Pin this room in DJ and Controls")
                                }
                            }
                        }
                    }
                }
                if screen == .controls {
                    Section {
                        NavigationLink { ServerControls() } label: {
                            Label("Open UHC server", systemImage: "server.rack")
                        }
                    }
                }
            }
            .contentMargins(.top, listening ? 4 : nil, for: .scrollContent)
            .scrollContentBackground(listening ? .hidden : .visible)
            .safeAreaInset(edge: .bottom, spacing: 0) {
                if listening, let room = session.room, room.canSearch {
                    DJRequestBar(session: session, discover: discover, focused: $composing).id(room.id)
                }
            }
            .scrollDismissesKeyboard(.interactively)
            .refreshable { await session.refreshRooms() }
            .navigationDestination(item: $selection) { choice in
                if let room = session.room {
                    catalog(choice, room: room)
                }
            }
            .onChange(of: session.performance.preview.isEmpty) { _, empty in
                guard screen == .dj, !empty else { return }
                session.presentPreview()
                selection = .preview
            }
            .navigationTitle(screen.rawValue)
            .navigationBarTitleDisplayMode(session.room == nil ? .large : .inline)
            .toolbar {
                if let room = session.room {
                    ToolbarItem(placement: .principal) {
                        Menu {
                            ForEach(session.rooms) { candidate in
                                Button("\(candidate.name) · \(candidate.provider)", systemImage: candidate.id == room.id ? "checkmark" : "pin") {
                                    session.select(candidate)
                                }
                            }
                        } label: {
                            HStack(spacing: 4) {
                                Label(room.name, systemImage: "pin.fill").labelStyle(.titleAndIcon)
                                Image(systemName: "chevron.down").font(.footnote)
                            }
                            .lineLimit(1)
                            .frame(minHeight: 44)
                        }
                        .disabled(session.busy)
                        .accessibilityHint("Change pinned room")
                    }
                }
                if listening, let room = session.room, room.canSearch {
                    ToolbarItemGroup(placement: .topBarLeading) {
                        if room.id.hasPrefix("roon:") {
                            Button("Library", systemImage: "books.vertical") { discover("", .library) }
                        }
                        Button("Search music", systemImage: "magnifyingglass") { discover("", .search) }
                    }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Local network settings", systemImage: "slider.horizontal.3") { showingLAN = true }
                        .disabled(session.busy)
                }
            }
            .sheet(isPresented: $showingLAN) { LANSettingsView(session: session) }
            .onChange(of: session.selectedID) { _, _ in
                query = ""
                selection = nil
            }
        }
    }

    private func discover(_ query: String, _ choice: SelectionMode) {
        self.query = query
        session.clearProposals()
        selection = choice
        if choice != .library && !query.isEmpty { submit(choice) }
    }

    private var chooseRoom: some View {
        Section {
            if session.selectedID != nil {
                Label("Pinned room unavailable", systemImage: "pin.slash")
                Text("Reconnect your player or pin another room.").foregroundStyle(.secondary)
            } else if session.rooms.isEmpty && !session.lanEnabled && !session.settings.roon {
                Text("Connect your players over Wi-Fi, then pin a room to use it in DJ and Controls.")
            }
            ForEach(session.rooms) { room in
                Button { session.select(room) } label: {
                    Label("\(room.name) · \(room.provider)", systemImage: "pin")
                }
            }
            if session.roonConnection?.state != .authorizing &&
                (session.lanEnabled || session.appleAuthorized || session.settings.roon || session.settings.hasOtherPlayers) {
                Button {
                    Task { await session.refreshRooms() }
                } label: {
                    if session.refreshingRooms {
                        ProgressView("Refreshing rooms…")
                    } else {
                        Label("Refresh rooms", systemImage: "arrow.clockwise")
                    }
                }
            }
        } header: {
            if !session.rooms.isEmpty {
                Text("Pin a room")
            } else if session.roonConnection?.state != .authorizing {
                Text("Where do you want to listen?")
            }
        }
        .disabled(session.busy)
    }

    private var connections: some View {
        Section {
            Button(session.lanEnabled ? "Local network settings" : "Connect local players", systemImage: "network") {
                showingLAN = true
            }
        } footer: {
            if let notice = session.roomNotice {
                Text(notice)
            } else if let issue = session.lan.roonIssue, session.message == nil && !session.refreshingRooms {
                Text(issue)
            } else if session.roonConnection?.state == .connecting && !session.refreshingRooms {
                Text("Connecting to Roon Server…")
            } else if session.roonConnection?.state == .connected {
                Text("Roon is authorized. No rooms yet? Check Settings → Audio in Roon.")
            } else if !session.lanEnabled && session.rooms.isEmpty {
                Text("Roon, Lyrion, Music Assistant, HQPlayer, OpenHome and UPnP work without a separate UHC server.")
            }
        }
        .disabled(session.busy)
    }

    private func catalog(_ mode: SelectionMode, room: DJRoom) -> some View {
        Form {
            if mode == .library {
                RoonCollections(session: session, room: room, initialQuery: query) { showingLAN = true }
                    .id(room.id)
            } else if mode != .preview {
                Section {
                    TextField(mode == .mix ? "Artists or titles (optional)" : "Song, artist or album", text: $query)
                        .accessibilityLabel(mode == .mix ? "Mix from" : "Search catalog")
                        .focused($editing).submitLabel(.search).onSubmit { submit(mode) }
                    Button(mode == .mix ? "Preview mix" : "Search") { submit(mode) }
                        .disabled(session.busy || (mode != .mix && query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty))
                    if mode == .search {
                        Button("Mix from listening history", systemImage: "shuffle") { discover("", .mix) }
                    }
                } footer: {
                    if mode == .mix {
                        Text("Separate artists or titles with semicolons. Leave blank to use this room’s listening history.")
                    }
                }
            }
            if session.busy { ProgressView(session.activity) }
            if let message = session.message { Text(message) }
            if mode != .library, !session.proposals.isEmpty { preview(room) }
        }
        .navigationTitle(mode == .library ? "Library" : mode == .search ? "Search" : mode == .mix ? "Mix" : "Preview")
        .navigationBarTitleDisplayMode(.inline)
        .scrollDismissesKeyboard(.interactively)
    }

    private func submit(_ mode: SelectionMode) {
        let term = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard (!term.isEmpty || mode == .mix), !session.busy else { return }
        editing = false
        Task { await session.search(term, mode: mode) }
    }

    private func preview(_ room: DJRoom) -> some View {
        let tracks = session.proposals
        return Section {
            if room.canQueue && tracks.count > 1 {
                Button("Play set", systemImage: "play.fill") { Task { await session.play(tracks, enqueue: false) } }
                Button("Append set to queue", systemImage: "text.append") { Task { await session.play(tracks, enqueue: true) } }
            }
            ForEach(tracks.indices, id: \.self) { index in
                let track = tracks[index]
                HStack {
                    TrackView(track: track)
                    Spacer()
                    Menu {
                        Button("Play now", systemImage: "play.fill") { Task { await session.play([track], enqueue: false) } }
                        Button("Remove from preview", systemImage: "minus.circle") { session.remove(track) }
                        if room.canQueue {
                            Button("Append to queue", systemImage: "text.append") { Task { await session.play([track], enqueue: true) } }
                        }
                    } label: {
                        Image(systemName: "ellipsis.circle").font(.title2).frame(minWidth: 44, minHeight: 44)
                    }
                    .accessibilityLabel("Playback options for \(track.title) by \(track.artist)")
                }
            }
            Button("Clear preview", action: session.clearProposals)
        } header: {
            Text("Preview for \(room.name) · \(tracks.count)")
        } footer: {
            if !room.canQueue { Text("This room plays one selection at a time. Choose a track’s playback options to play it.") }
        }
        .disabled(session.busy)
    }
}

struct TrackView: View {
    let track: DJTrack

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(track.title).font(.headline)
            Text(track.artist).foregroundStyle(.secondary)
            if let album = track.album, !album.isEmpty, album != track.title {
                Text(album).font(.subheadline).foregroundStyle(.secondary)
            }
        }
        .fixedSize(horizontal: false, vertical: true)
        .accessibilityElement(children: .combine)
    }
}

@MainActor
struct MemoryView: View {
    @ObservedObject var session: DJSession
    @State private var confirming = false
    @State private var pinnedOnly = false
    @State private var weekday = 0
    @State private var fromHour = 0
    @State private var untilHour = 24
    @State private var genre = ""
    @State private var artist = ""
    @State private var album = ""
    @State private var byDay = false
    @State private var day = Date()

    private var filtered: [DJEvent] {
        session.memory.matching(roomID: pinnedOnly ? session.selectedID : nil,
            day: byDay ? day : nil, weekday: weekday == 0 ? nil : weekday,
            fromHour: fromHour, untilHour: untilHour, genre: genre, artist: artist, album: album)
    }

    var body: some View {
        List {
            Section {
                if !session.memory.hasHistory {
                    Text("No listening history yet. Play music in a connected room while Hi-Fi Control is open.")
                } else {
                    Text("Your observations and feedback stay on this device. Player history is read from the room.").foregroundStyle(.secondary)
                }
            }
            if session.memory.hasHistory {
                DisclosureGroup("Filter listening") {
                    if session.selectedID != nil { Toggle("Pinned room only", isOn: $pinnedOnly) }
                    Toggle("Choose a date", isOn: $byDay)
                    if byDay { DatePicker("Date", selection: $day, displayedComponents: .date) }
                    Picker("Weekday", selection: $weekday) {
                        Text("Any").tag(0)
                        ForEach(1...7, id: \.self) { i in Text(Calendar.current.weekdaySymbols[i - 1]).tag(i) }
                    }
                    Picker("From", selection: $fromHour) {
                        ForEach(0..<24, id: \.self) { Text("\($0):00").tag($0) }
                    }
                    Picker("Until", selection: $untilHour) {
                        ForEach(1...24, id: \.self) { Text("\($0):00").tag($0) }
                    }
                    TextField("Artist", text: $artist)
                    TextField("Album", text: $album)
                    TextField("Genre", text: $genre)
                }
            }
            let results = filtered
            if results.isEmpty && session.memory.hasHistory {
                Text("No listening matches these filters.").foregroundStyle(.secondary)
            }
            ForEach(results.reversed()) { event in
                VStack(alignment: .leading, spacing: 6) {
                    TrackView(track: event.track)
                    if let room = session.rooms.first(where: { $0.id == event.roomID }) {
                        Text(room.name).font(.subheadline)
                    }
                    if let date = event.date {
                        Text(date, format: .dateTime.month().day().hour().minute())
                            .font(.footnote).foregroundStyle(.secondary)
                    }
                    if let feedback = event.feedback {
                        switch feedback {
                        case .like: Label("Liked", systemImage: "hand.thumbsup.fill")
                        case .dislike: Label("Disliked", systemImage: "hand.thumbsdown.fill")
                        case .skip: Label("Skipped", systemImage: "forward.end.fill")
                        }
                    } else if event.source == .pastQueue {
                        Text("Past queue · listening time unknown").font(.footnote)
                    } else {
                        Text("\(event.observedSeconds) seconds observed").font(.footnote)
                    }
                }
            }
            if session.memory.hasHistory {
                Section {
                    Button("Clear listening memory", role: .destructive) { confirming = true }
                        .disabled(session.busy)
                }
            }
        }
        .navigationTitle("Listening memory")
        .navigationBarTitleDisplayMode(.inline)
        .alert("Clear this device’s history and feedback?", isPresented: $confirming) {
            Button("Clear", role: .destructive, action: session.forgetHistory)
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("This won’t erase history from your players. It can reappear when you reconnect.")
        }
    }
}
