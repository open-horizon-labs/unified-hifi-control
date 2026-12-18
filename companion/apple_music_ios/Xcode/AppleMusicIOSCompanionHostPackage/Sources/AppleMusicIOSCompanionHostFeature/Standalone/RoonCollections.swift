import HiPhiDJ
import SwiftUI

enum LibraryStatus: String, Decodable {
    case disabled, pairing, connecting, unavailable, readOnly, ready

    var reason: String? {
        switch self {
        case .disabled: "Turn on Roon library in Local network settings for lyrics, Favorites and Listen Later."
        case .pairing: "In Roon, open Settings → Extensions on this server and enable HiPhi DJ (iOS)."
        case .connecting: "Connecting to the Roon library…"
        case .unavailable: "Can’t reach the Roon library. Check your Wi-Fi and Roon Server, then refresh."
        case .readOnly, .ready: nil
        }
    }
}

struct RoonListener: Decodable, Identifiable {
    let id: String
    let name: String?
}

enum RoonShelf: String { case favorites, listenLater, played, catalog }
enum RoonMark: String { case status, add, remove, played }
struct RoonMarks: Decodable { let favorite: Bool?; let banned: Bool?; let later: String? }

struct RoonAlbums: Decodable {
    struct Item: Decodable, Identifiable {
        let id: String
        let kind: String
        let title: String
        let artist: String
        let album: String?
        let version: String?
    }
    let items: [Item]
    let next: Int?
}

@MainActor
struct RoonCollections: View {
    @ObservedObject var session: DJSession
    let room: DJRoom
    let settings: () -> Void
    @Environment(\.dynamicTypeSize) private var typeSize
    @FocusState private var searching: Bool
    @State private var profiles = [RoonListener]()
    @State private var shelf: RoonShelf
    @State private var query: String
    @State private var submitted: String
    @State private var tracksFirst = false
    @State private var rows = [RoonAlbums.Item]()
    @State private var next: Int?
    @State private var loading = false
    @State private var failure: String?
    @State private var attempt = 0
    @State private var validated: Connection?
    @State private var loaded: Selection?

    init(session: DJSession, room: DJRoom, initialQuery: String, settings: @escaping () -> Void) {
        self.session = session
        self.room = room
        self.settings = settings
        let term = initialQuery.trimmingCharacters(in: .whitespacesAndNewlines)
        _query = State(initialValue: term)
        _submitted = State(initialValue: term)
        _shelf = State(initialValue: term.isEmpty ? .favorites : .catalog)
        _tracksFirst = State(initialValue: term == room.current?.title && term != room.current?.album)
    }

    private struct Connection: Equatable {
        let server: String?
        let directID: String?
        let room: String
        let status: LibraryStatus
    }

    private struct Selection: Equatable {
        let connection: Connection
        let profile: String
        let shelf: RoonShelf
        let search: String
        let attempt: Int
    }
    private var connection: Connection {
        Connection(server: session.settings.roonServerID, directID: session.roonConnection?.activeDirectID,
                   room: room.id, status: session.libraryStatus)
    }

    private var selection: Selection {
        Selection(connection: connection, profile: session.roonListenerID, shelf: shelf, search: submitted, attempt: attempt)
    }

    private var listener: RoonListener? {
        guard validated == connection else { return nil }
        return profiles.first { $0.id == session.roonListenerID }
    }

    private var term: String { query.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        Section {
            if let reason = session.libraryStatus.reason {
                if session.libraryStatus == .connecting { ProgressView(reason) } else { Text(reason) }
                Button("Local network settings", action: settings)
                if session.libraryStatus != .disabled {
                    Button("Refresh connection") { Task { await session.refreshRooms() } }
                }
            } else {
                if validated == connection {
                    if profiles.count == 1, let listener {
                        LabeledContent("Roon profile", value: listener.name ?? listener.id)
                    } else {
                        Picker("Roon profile", selection: Binding(
                            get: { session.roonListenerID },
                            set: { session.chooseRoonListener($0) }
                        )) {
                            if listener == nil { Text("Choose a profile").tag("") }
                            ForEach(profiles) { Text($0.name ?? $0.id).tag($0.id) }
                        }
                        .pickerStyle(.menu)
                        .disabled(session.busy)
                        if listener == nil {
                            Text("Each profile has its own Favorites and Listen Later.").foregroundStyle(.secondary)
                        }
                    }
                }
                if let listener {
                    if typeSize.isAccessibilitySize {
                        shelfPicker.pickerStyle(.menu)
                    } else {
                        shelfPicker.pickerStyle(.segmented)
                    }
                    if shelf == .listenLater || shelf == .played {
                        Toggle("Show played albums only", isOn: Binding(
                            get: { shelf == .played },
                            set: { shelf = $0 ? .played : .listenLater }
                        ))
                    }
                    if let current = room.current {
                        if let album = current.album, !album.isEmpty {
                            Button("Find current album", systemImage: "square.stack") { search(album) }
                                .accessibilityValue(album)
                        }
                        if !current.title.isEmpty {
                            Button("Find current track", systemImage: "music.note") { search(current.title, tracksFirst: true) }
                                .accessibilityValue(current.title)
                        }
                    }
                    if shelf == .catalog {
                        TextField("Album, artist or track", text: $query)
                            .focused($searching).submitLabel(.search).onSubmit { search(term) }
                        Button("Search Roon", systemImage: "magnifyingglass") { search(term) }
                            .disabled(term.isEmpty)
                    } else if shelf == .favorites {
                        Text("Favorite albums").font(.headline).accessibilityAddTraits(.isHeader)
                    }
                    if showingResults, loaded == selection {
                        ForEach(rows) { record in
                            NavigationLink {
                                LibraryItem(session: session, room: room, server: connection.server, listener: listener, record: record) {
                                    if shelf != .catalog { attempt += 1 }
                                }
                            } label: {
                                CatalogLabel(record: record)
                            }
                            .accessibilityHint("Open playback and library actions")
                        }
                    }
                }
                if listener != nil && !showingResults {
                    Text("Search by album, artist or track title.").foregroundStyle(.secondary)
                } else if loading {
                    ProgressView(validated == connection ? "Reading Roon…" : "Loading Roon profiles…")
                } else if let failure {
                    Text(failure)
                    Button("Try again") {
                        if next != nil { loadMore() }
                        else { validated = nil; attempt += 1 }
                    }
                } else if loaded == selection {
                    if next != nil {
                        Button("Load more", action: loadMore)
                    } else if rows.isEmpty {
                        Text(emptyMessage).foregroundStyle(.secondary)
                    }
                }
            }
        } header: {
            Text("Roon library")
        } footer: {
            if session.libraryStatus == .readOnly { Text("Favorites and Listen Later are read-only.") }
        }
        .task(id: selection) {
            let key = selection
            guard loaded != key else { return }
            loaded = nil
            rows.removeAll()
            next = nil
            failure = nil
            loading = false
            guard session.libraryStatus.reason == nil else { validated = nil; return }
            await load(offset: 0, for: key)
        }
    }

    private var shelfPicker: some View {
        Picker("Roon collection", selection: Binding(
            get: { shelf == .played ? RoonShelf.listenLater : shelf },
            set: { shelf = $0 }
        )) {
            Text("Favorites").tag(RoonShelf.favorites)
            Text("Listen Later").tag(RoonShelf.listenLater)
            Text("Search").tag(RoonShelf.catalog)
        }
    }

    private var showingResults: Bool {
        shelf != .catalog || (!submitted.isEmpty && term == submitted)
    }

    private var emptyMessage: String {
        switch shelf {
        case .favorites: "No favorite albums yet. Use Search to add one."
        case .listenLater: "No albums waiting. Use Search to add one."
        case .played: "No albums marked as played."
        case .catalog: "No matches for “\(submitted)”. Try another title or artist."
        }
    }

    private func search(_ text: String, tracksFirst: Bool = false) {
        let value = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !value.isEmpty else { return }
        searching = false
        shelf = .catalog
        query = value
        submitted = value
        self.tracksFirst = tracksFirst
        attempt += 1
    }

    private func loadMore() {
        guard let next else { return }
        let key = selection
        Task { await load(offset: next, for: key) }
    }

    private func load(offset: Int, for key: Selection) async {
        guard !loading, selection == key, room.id == session.room?.id else { return }
        loading = true
        failure = nil
        defer { if selection == key { loading = false } }
        do {
            if validated != key.connection {
                let result = try await session.lan.listeners(in: room)
                guard selection == key, !Task.isCancelled, session.room?.id == room.id else { return }
                guard !result.isEmpty else {
                    session.chooseRoonListener("")
                    throw DJError("No profiles found. Check your profiles in Roon.")
                }
                profiles = result
                validated = key.connection
                if !result.contains(where: { $0.id == key.profile }) {
                    // A direct connection must not switch listeners just by opening Library.
                    let automatic = key.connection.directID == nil && result.count == 1
                    session.chooseRoonListener(automatic ? result[0].id : "")
                    return
                }
            }
            guard listener != nil else { return }
            let page: RoonAlbums
            if key.shelf == .catalog {
                guard !key.search.isEmpty else { return }
                page = try await session.lan.catalog(in: room, profile: key.profile, query: key.search)
            } else {
                page = try await session.lan.albums(in: room, profile: key.profile, shelf: key.shelf, offset: offset)
            }
            guard selection == key, !Task.isCancelled, session.room?.id == room.id else { return }
            if offset == 0 {
                rows = page.items
                if key.shelf == .catalog && tracksFirst {
                    rows.sort { $0.kind == "track" && $1.kind != "track" }
                }
            } else { rows += page.items }
            next = page.next
            loaded = key
        } catch { if selection == key && !Task.isCancelled { failure = error.localizedDescription } }
    }
}

private struct CatalogLabel: View {
    let record: RoonAlbums.Item
    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(record.title).font(.headline).foregroundStyle(.primary)
            if !record.artist.isEmpty { Text(record.artist) }
            Text([record.kind.capitalized, record.album, record.version].compactMap { $0 }.joined(separator: " · "))
                .font(.subheadline).foregroundStyle(.secondary)
        }.foregroundStyle(Color.primary)
    }
}

@MainActor
private struct LibraryItem: View {
    @ObservedObject var session: DJSession
    let room: DJRoom
    let server: String?
    let listener: RoonListener
    let record: RoonAlbums.Item
    let onChange: () -> Void
    @State private var changed = false
    @Environment(\.dismiss) private var dismiss
    @State private var favorite: Bool?
    @State private var banned = false
    @State private var later: String?
    @State private var loading = true
    @State private var writing = false
    @State private var notice: String?
    @State private var alert: String?
    private var isCurrent: Bool {
        session.room?.id == room.id && session.settings.roonServerID == server && session.roonListenerID == listener.id
    }
    private var writable: Bool { !loading && isCurrent && session.libraryStatus == .ready }
    private var canPlay: Bool {
        writable || (!loading && isCurrent && session.libraryStatus == .readOnly &&
                     session.roonConnection?.directOption?.status == .ready)
    }

    var body: some View {
        Form {
            Section {
                CatalogLabel(record: record)
                LabeledContent("Roon profile", value: listener.name ?? listener.id)
            }
            if !isCurrent {
                Text("The room or profile changed. Reopen this item in Library.")
            } else if let reason = session.libraryStatus.reason {
                Text(reason)
            } else {
                if session.libraryStatus == .readOnly && session.roonConnection?.directOption?.status != .ready {
                    Text("Reconnect to play music or edit this library.")
                } else {
                    Section("Play in \(room.name)") {
                        Button("Play now", systemImage: "play.fill") { Task { await play(false) } }
                        Button("Add to queue", systemImage: "text.append") { Task { await play(true) } }
                    }.disabled(!canPlay)
                }
                if let notice { Text(notice) }
                if let alert { Text(alert).foregroundStyle(.red) }
                if loading { ProgressView(writing ? "Waiting for Roon…" : "Checking Roon…") }
                if let favorite {
                    Section("Roon Favorites") {
                        if banned { Text("Banned in Roon. Changing its Favorites status can lift the ban.") }
                        if session.libraryStatus == .readOnly {
                            Text(favorite ? "In Favorites" : "Not in Favorites")
                        } else if favorite {
                            action("Remove from Favorites", .favorites, .remove, "heart.slash")
                        } else {
                            action("Add to Favorites", .favorites, .add, "heart")
                        }
                    }.disabled(!writable)
                }
                if let later {
                    Section("Listen Later") {
                        if session.libraryStatus == .readOnly {
                            Text(later == "played" ? "Played" : (later == "pending" ? "Pending" : "Not in Listen Later"))
                        } else if later == "removed" {
                            action("Add to Listen Later", .listenLater, .add, "bookmark")
                        } else {
                            if later == "played" {
                                action("Mark unplayed", .listenLater, .add, "bookmark")
                            } else {
                                action("Mark played", .listenLater, .played, "checkmark")
                            }
                            action("Remove from Listen Later", .listenLater, .remove, "bookmark.slash")
                        }
                    }.disabled(!writable)
                }
                Button("Refresh from Roon") { Task { await refresh() } }.disabled(loading)
            }
        }
        .hiPhiSurface()
        .navigationTitle(record.kind == "album" ? "Album" : "Track")
        .navigationBarTitleDisplayMode(.inline)
        .navigationBarBackButtonHidden(writing)
        .onChange(of: isCurrent, initial: true) { _, current in
            if !current { dismiss() }
        }
        .task(id: session.libraryStatus) { await refresh() }
        .onDisappear { if changed { onChange() } }
    }

    private func action(_ title: String, _ shelf: RoonShelf, _ change: RoonMark, _ symbol: String) -> some View {
        Button(title, systemImage: symbol) {
            Task {
                guard writable else { return }
                loading = true
                writing = true
                defer { loading = false; writing = false }
                alert = nil
                notice = nil
                do {
                    defer { if shelf == .favorites { session.refreshFavorite() } }
                    try await update(shelf, change)
                    changed = true
                    if shelf == .favorites { notice = favorite == true ? "Saved to Favorites." : "Removed from Favorites." }
                    else { notice = later == "played" ? "Marked played." : (later == "pending" ? "Saved to Listen Later." : "Removed from Listen Later.") }
                } catch {
                    if shelf == .favorites { favorite = nil } else { later = nil }
                    alert = error.localizedDescription
                }
            }
        }
    }

    private func play(_ enqueue: Bool) async {
        guard canPlay else { return }
        loading = true
        writing = true
        defer { loading = false; writing = false }
        alert = nil
        notice = nil
        do {
            session.endSet()
            try await session.lan.sendSelection(in: room, profile: listener.id, item: record.id, enqueue: enqueue, matching: nil)
            notice = enqueue ? "Queued in \(room.name)." : "Playing in \(room.name)."
            await session.sampleRooms()
        } catch { alert = error.localizedDescription }
    }

    private func refresh() async {
        guard isCurrent, session.libraryStatus.reason == nil, !writing else { return }
        loading = true
        defer { if !Task.isCancelled { loading = false } }
        notice = nil
        alert = nil
        favorite = nil
        later = nil
        for shelf in (record.kind == "album" ? [RoonShelf.favorites, .listenLater] : [.favorites]) {
            guard isCurrent, !Task.isCancelled else { return }
            do { try await update(shelf, .status) }
            catch { if !Task.isCancelled { alert = error.localizedDescription } }
        }
    }

    private func update(_ shelf: RoonShelf, _ action: RoonMark) async throws {
        let result = try await session.lan.mark(in: room, profile: listener.id, item: record.id, shelf: shelf, action: action)
        try Task.checkCancellation()
        if shelf == .favorites { favorite = result.favorite; banned = result.banned == true }
        else { later = result.later }
    }
}
