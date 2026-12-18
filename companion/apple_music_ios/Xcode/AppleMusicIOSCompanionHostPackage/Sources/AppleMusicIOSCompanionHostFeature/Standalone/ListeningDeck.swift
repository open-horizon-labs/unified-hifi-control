import HiPhiDJ
import SwiftUI

@MainActor
struct ListeningDeck: View {
    @ObservedObject var session: DJSession
    let room: DJRoom
    let find: ((String, SelectionMode) -> Void)?
    var compact = false
    @Environment(\.horizontalSizeClass) private var size
    @Environment(\.dynamicTypeSize) private var type
    @State private var panel: DeckPanel?
    @State private var cover: UIImage?
    @State private var coverKey: String?
    @State private var scrub: Double?
    @Environment(\.scenePhase) private var scenePhase

    private enum DeckPanel: String, Identifiable {
        case info, lyrics, queue
        var id: String { rawValue }
    }

    var body: some View {
        Section {
            VStack(spacing: find == nil ? 12 : 6) {
                if let track = room.current {
                    let centered = find != nil && !compact
                    let layout = centered || type.isAccessibilitySize
                        ? AnyLayout(VStackLayout(alignment: centered ? .center : .leading, spacing: 12))
                        : AnyLayout(HStackLayout(spacing: 16))
                    layout {
                        Button { panel = .info } label: {
                            artwork(track, width: centered ? (size == .regular ? 280 : 192) : (size == .regular ? 164 : 104))
                        }
                        .accessibilityLabel("Track details")
                        .accessibilityValue(cover != nil && coverKey == track.artworkKey ? "Album artwork" : "")
                        VStack(alignment: centered ? .center : .leading, spacing: 4) {
                            Text(track.title).font(.title2.bold()).tracking(-0.4).fixedSize(horizontal: false, vertical: true)
                            if centered {
                                Text([track.artist, track.album ?? ""].filter { !$0.isEmpty }.joined(separator: " · "))
                                    .foregroundStyle(Color.primary.opacity(0.72)).font(.subheadline)
                            } else {
                                if !track.artist.isEmpty { Text(track.artist).font(.body.weight(.medium)) }
                                if let album = track.album, !album.isEmpty {
                                    Text(album).foregroundStyle(Color.primary.opacity(0.72)).font(.subheadline)
                                }
                            }
                        }
                        .multilineTextAlignment(centered ? .center : .leading)
                        .frame(maxWidth: .infinity, alignment: centered ? .center : .leading)
                        .accessibilityElement(children: .combine)
                    }
                    if let duration = track.duration, duration > 0, room.seekPosition != nil {
                        progress(duration).id([track.id, track.title, track.artist, track.album ?? ""])
                    }
                } else {
                    Text(room.playing ? "Track details unavailable" : "Nothing playing")
                        .font(.headline).foregroundStyle(.secondary).padding(.top, 6)
                }
                HStack(spacing: 0) {
                    if room.current != nil {
                        favoriteButton
                            .disabled(session.favoritePending)
                            .task(id: scenePhase == .active ? session.favoriteTarget : nil) {
                                if scenePhase == .active { await session.loadFavorite() }
                            }
                    }
                    transport(.previous, "Previous", "backward.fill")
                    transport(room.playing ? .pause : .play, room.playing ? "Pause" : "Play",
                              room.playing ? "pause.circle.fill" : "play.circle.fill",
                              find == nil ? .largeTitle : .system(size: 54))
                    transport(.next, "Next", "forward.fill")
                    if room.canReadQueue {
                        Button { panel = .queue } label: { icon("Queue", "list.bullet", .body) }
                    } else if room.id == "applemusic:iphone" {
                        AirPlayRoutePicker().frame(minWidth: 44, minHeight: 44).frame(maxWidth: .infinity)
                    }
                }
                if let level = session.volumeBatch.projectedVolume(in: room),
                   let low = room.volumeMin, let high = room.volumeMax, let step = room.volumeStep,
                   high > low, step > 0 {
                    RoomVolumeBar(level: level, range: low...high, step: step, scale: room.volumeScale, setLevel: nil) {
                        session.adjust($0, in: room)
                    }.id(room.outputID)
                }
            }
            .padding(.vertical, find == nil ? 6 : 0)
            .buttonStyle(.borderless)
            .sheet(item: $panel, content: panelContent)
            if let track = room.current {
                HStack {
                    Button { panel = .info } label: {
                        Label("Info", systemImage: "info.circle").frame(minHeight: 44).contentShape(Rectangle())
                    }
                    if room.id.hasPrefix("roon:") {
                        Spacer()
                        Button { panel = .lyrics } label: {
                            Label("Lyrics", systemImage: "quote.bubble").frame(minHeight: 44).contentShape(Rectangle())
                        }
                    }
                    if let find, room.canSearch {
                        Spacer()
                        Menu { discovery(track, find: find) } label: {
                            Label("More", systemImage: "ellipsis.circle").frame(minHeight: 44)
                        }
                    }
                }
                .buttonStyle(.borderless).font(.subheadline.weight(.medium))
            }
        } header: {
            if find == nil { Text(room.playing ? "Now playing" : (room.current == nil ? "Listen" : "Paused")) }
        }
        .onChange(of: room.current) { _, _ in scrub = nil }
        .task(id: room.current?.artworkKey) { await loadCover() }
    }

    @ViewBuilder private var feedback: some View {
        Button("Dislike in DJ", systemImage: "hand.thumbsdown") { session.rate(.dislike, in: room) }
        Button("Mark as skipped", systemImage: "forward.end") { session.rate(.skip, in: room) }
    }

    @ViewBuilder private var favoriteButton: some View {
        switch session.favoriteStatus {
        case .local:
            Menu {
                Button("Like in DJ", systemImage: "hand.thumbsup") { session.rate(.like, in: room) }
                feedback
            } label: { icon("DJ feedback", "hand.thumbsup", .title3) }
            .accessibilityHint("Saves feedback on this device only.")
        case .loading:
            ProgressView().frame(maxWidth: .infinity, minHeight: 44).accessibilityLabel("Checking Favorites")
        case .choose(let listeners):
            Menu {
                Section("Choose a Roon profile") {
                    ForEach(listeners) { listener in
                        Button(listener.name ?? listener.id) { session.chooseRoonListener(listener.id) }
                    }
                }
                feedback
            } label: { icon("Choose a Roon profile for Favorites", "person.crop.circle", .title3) }
        case .unavailable(let reason):
            Menu {
                Section(reason) {
                    Button("Check Favorites again", systemImage: "arrow.clockwise") { session.refreshFavorite() }
                }
                feedback
            } label: { icon("Check Favorites again", "heart.slash", .title3) }
        case .ready(let item):
            if item.banned == true {
                Menu {
                    Section("Banned in Roon") { feedback }
                } label: { icon("Banned in Roon", "heart.slash", .title3) }
            } else if let target = session.favoriteTarget {
                let title = item.favorite ? "Remove from \(target.player) Favorites" : "Add to \(target.player) Favorites"
                Menu {
                    Button(title, systemImage: item.favorite ? "heart.slash" : "heart") {
                        Task { await session.toggleFavorite(item, for: target) }
                    }
                    feedback
                } label: {
                    icon(title, item.favorite ? "heart.fill" : "heart", .title3)
                } primaryAction: {
                    Task { await session.toggleFavorite(item, for: target) }
                }
                .accessibilityHint("Touch and hold for DJ feedback.")
            }
        }
    }

    private func panelContent(_ item: DeckPanel) -> some View {
        NavigationStack {
            Group {
                if item == .queue {
                    QueueView(session: session, id: room.id)
                } else if let track = room.current {
                    RecordView(session: session, roomID: room.id, track: track, showLyrics: item == .lyrics) {
                        artwork(track, width: size == .regular ? 300 : 220)
                            .onTapGesture { if cover == nil { Task { await loadCover() } } }
                    }.id([track.id, track.title, track.artist, track.album ?? "", track.artworkKey ?? ""])
                }
            }
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { panel = nil } } }
        }
    }

    @ViewBuilder private func discovery(_ track: DJTrack, find: @escaping (String, SelectionMode) -> Void) -> some View {
        if !track.artist.isEmpty {
            Button("Search for \(track.artist)", systemImage: "magnifyingglass") { find(track.artist, .search) }
            Button("Mix from this artist", systemImage: "shuffle") { find(track.artist, .mix) }
        }
        if let album = track.album, !album.isEmpty {
            Button("Find this album", systemImage: "opticaldisc") { find(album, .search) }
        }
        if room.id.hasPrefix("roon:") {
            Button("Favorites and Listen Later", systemImage: "heart") { find("", .library) }
            Button("Find this track in Roon", systemImage: "music.note") { find(track.title, .library) }
        }
    }

    private func loadCover() async {
        guard let key = room.current?.artworkKey else { cover = nil; coverKey = nil; return }
        let bytes = try? await session.lan.artwork(key, in: room)
        guard !Task.isCancelled, session.room?.current?.artworkKey == key else { return }
        cover = bytes.flatMap { UIImage(data: $0) }
        coverKey = key
    }

    private func artwork(_ track: DJTrack, width: CGFloat) -> some View {
        ZStack {
            Color(uiColor: .secondarySystemFill)
            Image(systemName: "music.note").font(.title).foregroundStyle(.secondary)
            if let url = track.artwork {
                AsyncImage(url: url) { phase in
                    if let image = phase.image { image.resizable().scaledToFill() }
                }
            } else if let cover, coverKey == track.artworkKey {
                Image(uiImage: cover).resizable().scaledToFill().accessibilityLabel("Album artwork")
            }
        }
        .frame(width: width, height: width).clipShape(.rect(cornerRadius: 8))
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(cover != nil && coverKey == track.artworkKey ? "Album artwork" : "Record")
    }

    private func progress(_ duration: Double) -> some View {
        TimelineView(.periodic(from: .now, by: 1)) { clock in
            let position = min(duration, max(0, room.position(at: clock.date, since: session.positionDate)))
            VStack(spacing: 2) {
                if room.canSeek {
                    Slider(value: Binding(get: { scrub ?? position }, set: { scrub = $0 }), in: 0...duration) { active in
                        if !active, let value = scrub {
                            scrub = nil
                            Task { await session.seek(value, in: room) }
                        }
                    }.accessibilityLabel("Track position")
                } else {
                    ProgressView(value: position, total: duration).accessibilityLabel("Track position")
                }
                HStack { Text(songTime(scrub ?? position)); Spacer(); Text(songTime(duration)) }
                    .font(.caption.monospacedDigit()).foregroundStyle(Color.primary.opacity(0.72))
            }
        }
    }

    private func icon(_ name: String, _ symbol: String, _ font: Font) -> some View {
        Label(name, systemImage: symbol).labelStyle(.iconOnly).font(font)
            .frame(maxWidth: .infinity, minHeight: 44).contentShape(Rectangle())
    }

    private func transport(_ action: DJAction, _ name: String, _ symbol: String, _ font: Font = .title2) -> some View {
        Button { Task { await session.control(action) } } label: { icon(name, symbol, font) }
            .disabled(session.transportPending || (!room.canSkip && (action == .previous || action == .next)))
    }
}

struct RoomVolumeBar: View {
    let level: Double
    let range: ClosedRange<Double>
    let step: Double
    let scale: String?
    let setLevel: ((Double) -> Void)?
    let adjust: (Int) -> Void
    @State private var target: Double?

    var body: some View {
        let unit = scale == "decibel" ? " dB" : (scale == "percentage" ? "%" : "")
        let value = (target ?? level).formatted(.number.precision(.fractionLength(0...2))) + unit
        return HStack(spacing: 6) {
            changeVolume(-1)
            Slider(value: Binding(get: { target ?? level }, set: { target = $0 }), in: range, step: step) { active in
                if !active, let destination = target {
                    if let setLevel { setLevel(destination) }
                    else { adjust(Int(((destination - level) / step).rounded())) }
                    target = nil
                }
            }
            .accessibilityLabel("Volume").accessibilityValue(value)
            .accessibilityAdjustableAction { direction in adjust(direction == .increment ? 1 : -1) }
            changeVolume(1)
            Text(value).font(.subheadline.monospacedDigit()).fixedSize().accessibilityHidden(true)
        }
    }

    private func changeVolume(_ delta: Int) -> some View {
        Button { adjust(delta) } label: {
            Label(delta > 0 ? "Volume up" : "Volume down", systemImage: delta > 0 ? "plus" : "minus")
                .labelStyle(.iconOnly).font(.headline).frame(width: 44, height: 44).contentShape(Rectangle())
        }
        .buttonRepeatBehavior(.enabled)
    }
}

extension DJRoom {
    func position(at date: Date, since sample: Date) -> Double {
        (seekPosition ?? 0) + (playing ? max(0, date.timeIntervalSince(sample)) : 0)
    }
}

func songTime(_ seconds: Double) -> String {
    Duration.seconds(seconds).formatted(.time(pattern: .minuteSecond))
}

struct QueuePage: Decodable {
    struct Item: Decodable {
        let title: String
        let artist: String?
        let album: String?
        let duration: Double?
    }
    let items: [Item]
    let next: Int?
    let partial: Bool
}

@MainActor
private struct QueueView: View {
    @ObservedObject var session: DJSession
    let id: String
    @State private var tracks = [QueuePage.Item]()
    @State private var next: Int?
    @State private var partial = false
    @State private var errorText: String?
    @State private var loading = false

    var body: some View {
        List {
            ForEach(tracks.indices, id: \.self) { i in
                let song = tracks[i]
                HStack {
                    Text("\(i + 1)").foregroundStyle(.secondary).monospacedDigit()
                    VStack(alignment: .leading) {
                        Text(song.title).font(.headline)
                        Text([song.artist, song.album].compactMap { $0 }.joined(separator: " · ")).foregroundStyle(.secondary)
                    }
                    Spacer()
                    if let seconds = song.duration { Text(songTime(seconds)).font(.caption.monospacedDigit()) }
                }
            }
            if loading { ProgressView("Reading queue…") }
            else if let errorText {
                Text(errorText)
                Button("Try again") { Task { await load(0) } }
            } else if let next { Button("Load more") { Task { await load(next) } } }
            else if tracks.isEmpty { Text("Nothing queued.") }
            else if partial { Text("The player shared only part of the queue.").foregroundStyle(.secondary) }
        }
        .hiPhiSurface()
        .navigationTitle(session.room.map { "Queue · \($0.name)" } ?? "Queue")
        .navigationBarTitleDisplayMode(.inline)
        .task { await load(0) }.refreshable { await load(0) }
    }

    private func load(_ offset: Int) async {
        guard !loading, let room = session.room, room.id == id else { return }
        loading = true
        defer { loading = false }
        do {
            let page = try await session.lan.queue(in: room, offset: offset)
            guard !Task.isCancelled, session.selectedID == id else { return }
            if offset == 0 { tracks = page.items } else { tracks += page.items }
            next = page.next
            partial = page.partial
            errorText = nil
        } catch { errorText = error.localizedDescription }
    }
}

@MainActor
struct TasteView: View {
    @ObservedObject var session: DJSession
    @Environment(\.dismiss) private var dismiss
    @State private var text = ""
    var body: some View {
        Form {
            Section {
                TextField("Artists you like, styles to skip…", text: $text, axis: .vertical).lineLimit(5...)
            } footer: {
                Text(session.modelAvailable
                     ? "The DJ uses these preferences unless you ask for something else."
                     : "The DJ uses these preferences when a language model is available. They don’t affect Mix or Search.")
                Text("To remove them, clear the text and tap Save.")
            }
        }
        .hiPhiSurface()
        .navigationTitle("Listening preferences").navigationBarTitleDisplayMode(.inline)
        .onAppear { text = session.preferences }
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                Button("Save") { session.preferences = text.trimmingCharacters(in: .whitespacesAndNewlines); dismiss() }
            }
        }
    }
}
