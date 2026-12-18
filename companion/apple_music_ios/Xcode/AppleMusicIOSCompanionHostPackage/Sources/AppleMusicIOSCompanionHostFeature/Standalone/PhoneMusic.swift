import AppleMusicIOSCompanion
import Foundation
import HiPhiDJ
@preconcurrency import MusicKit

/// The Music app owns playback and its queue, including when this app is suspended.
@MainActor
final class PhoneMusic: DJSetPlayer {
    private static let roomID = "applemusic:iphone"
    private var player: SystemMusicPlayer { .shared }
    private var enabled: Bool
    private let authorization: @MainActor () -> MusicAuthorization.Status

    init(enabled: Bool, authorization: @escaping @MainActor () -> MusicAuthorization.Status = { AppleMusicAuthorization.status }) {
        self.enabled = enabled
        self.authorization = authorization
    }

    // Keep the exact MusicKit objects offered to the listener across DJ searches.
    // A title, a model suggestion or a now-playing observation isn't a play request.
    private var songs: [String: Song] = [:]
    func clearPreview() { songs.removeAll() }

    private var authorized: Bool { enabled && authorization() == .authorized }

    func enable() async throws {
        if authorization() == .notDetermined {
            await AppleMusicAuthorization.request()
        }
        try Task.checkCancellation()
        try requireAuthorization()
        enabled = true
    }

    func disable() {
        enabled = false
        clearPreview()
    }

    func rooms() async throws -> [DJRoom] {
        guard authorized else {
            songs.removeAll()
            return []
        }
        let current: DJTrack?
        if let entry = player.queue.currentEntry {
            if case let .song(song) = entry.item {
                current = track(for: song)
            } else {
                current = DJTrack(id: "", title: entry.title, artist: entry.subtitle ?? "",
                                  album: nil, genre: nil, artwork: nil)
            }
        } else {
            current = nil
        }
        return [DJRoom(id: Self.roomID, name: "This device", provider: "Apple Music",
                       playing: player.state.playbackStatus == .playing, current: current,
                       volume: nil, seekPosition: player.playbackTime.isFinite ? player.playbackTime : nil,
                       canSeek: current?.duration != nil, canSearch: true, canQueue: true)]
    }

    func upcoming(in room: DJRoom) async throws -> [DJTrack]? {
        try requireRoom(room)
        // Only ApplicationMusicPlayer exposes entries. The system queue belongs to Music.
        return nil
    }

    func search(_ query: String, in room: DJRoom) async throws -> [DJTrack] {
        try requireRoom(room)
        let term = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !term.isEmpty else { return [] }
        let request = MusicCatalogSearchRequest(term: term, types: [Song.self])
        var page: MusicItemCollection<Song>? = try await request.response().songs
        var tracks: [DJTrack] = []
        var seen = Set<String>()
        while let rows = page {
            try requireRoom(room)
            for song in rows {
                let result = track(for: song)
                guard seen.insert(result.id).inserted else { continue }
                songs[result.id] = song
                tracks.append(result)
            }
            page = rows.hasNextBatch ? try await rows.nextBatch() : nil
        }
        return tracks
    }

    func play(_ track: DJTrack, in room: DJRoom, enqueue: Bool, matching: DJLineup?) async throws {
        try requireRoom(room)
        guard let song = songs[track.id] else {
            throw DJError("Search Apple Music again to select this song.")
        }
        guard song.playParameters != nil else {
            throw DJError("Apple Music can’t play this song. Check your subscription or choose another song.")
        }
        if enqueue {
            // Appending preserves both the listener's queue and the order of a set.
            try await player.queue.insert(song, position: .tail)
        } else {
            player.queue = MusicKit.MusicPlayer.Queue(for: [song], startingAt: song)
            try await player.play()
        }
    }

    func control(_ action: DJAction, in room: DJRoom) async throws {
        try requireRoom(room)
        switch action {
        case .play: try await player.play()
        case .pause: player.pause()
        case .next: try await player.skipToNextEntry()
        case .previous: try await player.skipToPreviousEntry()
        }
    }

    func seek(_ seconds: Double, in room: DJRoom) throws {
        try requireRoom(room)
        guard let current = player.queue.currentEntry, case let .song(song) = current.item,
              room.current?.id == track(for: song).id else { throw DJError("The track changed.") }
        player.playbackTime = seconds
    }

    private func track(for song: Song) -> DJTrack {
        DJTrack(id: "applemusic:song:\(song.id.rawValue)", title: song.title,
                artist: song.artistName, album: song.albumTitle, genre: song.genreNames.first,
                artwork: song.artwork?.url(width: 900, height: 900), duration: song.duration,
                composer: song.composerName, trackNumber: song.trackNumber, discNumber: song.discNumber)
    }

    private func requireRoom(_ room: DJRoom) throws {
        try Task.checkCancellation()
        guard room.id == Self.roomID else { throw DJError("Pin “This device” to use Apple Music.") }
        guard enabled else { throw DJError("Enable Apple Music in Settings → Music on this device.") }
        try requireAuthorization()
    }

    private func requireAuthorization() throws {
        switch authorization() {
        case .authorized: return
        case .denied: throw DJError("In Settings, allow HiPhi DJ to access Media & Apple Music.")
        case .restricted: throw DJError("Apple Music access is restricted on this device.")
        case .notDetermined: throw DJError("Enable Apple Music in Settings → Music on this device.")
        @unknown default: throw DJError("Apple Music access is unavailable.")
        }
    }
}
