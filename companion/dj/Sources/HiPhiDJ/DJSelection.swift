import Foundation

/// The director only sees the request and session. This second stage uses room
/// observations to ground suggestions, never to decide what the listener meant.
struct DJSelection {
    let brief: DJBrief
    let room: DJRoom
    let history: [DJEvent]

    private func excluded(_ value: String) -> Bool {
        brief.exclusions.contains { DJProgram.contains(value, $0) }
    }

    func excluded(_ track: DJTrack) -> Bool {
        guard !brief.exclusions.isEmpty else { return false }
        if let genre = track.genre {
            if excluded(genre) { return true }
            for tag in genre.split(whereSeparator: { "/,;".contains($0) }) {
                let words = DJProgram.key(String(tag)).split(separator: " ")
                if words.count > 1 && excluded(String(words.compactMap(\.first))) { return true }
            }
        }
        return excluded(track.artist) || excluded(track.album ?? "") || excluded(track.title)
    }

    private var inspiration: [[String]] {
        let direction = Set(DJProgram.key(brief.direction).split(separator: " "))
        let events = DJProgram.observations(room: room, history: history)
        // A later passive play is not a change of vote.
        var votes = [String: DJFeedback]()
        for event in events.reversed() where event.feedback != nil {
            votes[DJRecording(event.track).key] = event.feedback
        }
        var artists = Set<String>()
        var rows = [[String]]()
        for event in events {
            let artist = event.track.artist
            let genre = event.track.genre ?? ""
            guard !artist.isEmpty, DJProgram.contains(brief.direction, artist) ||
                    !direction.isDisjoint(with: DJProgram.key(genre).split(separator: " ")) else { continue }
            let vote = votes[DJRecording(event.track).key]
            guard vote != .dislike, vote != .skip, !excluded(event.track),
                  artists.insert(DJProgram.key(artist)).inserted else { continue }
            rows.append([vote == .like ? "liked" : "heard", artist, genre])
        }
        return rows
    }

    var musicRows: [[String]] {
        var rows = [["direction", brief.summary]]
        if let cue = brief.cue { rows += cue.rows }
        if !brief.exclusions.isEmpty { rows.append(["avoid"] + brief.exclusions) }
        if let anchor = brief.anchor { rows.append(["anchor", anchor.artist, anchor.title]) }
        if brief.discovery { rows.append(["discovery", "Choose unfamiliar artists"]) }
        return rows
    }

    func prompt(preferences: String, excluding: [DJTrack], includeMemory: Bool = true) throws -> String {
        var rows = musicRows
        if includeMemory {
            if !preferences.isEmpty && !excluded(preferences) { rows.append(["preferences", preferences]) }
            rows += inspiration
            for track in excluding { rows.append(["used", track.artist, track.title]) }
        }
        return String(decoding: try JSONEncoder().encode(rows), as: UTF8.self)
    }

    /// Existing metadata still matters when the provider returns an untagged hit.
    /// Only the listener naming a track can bypass normal repeat avoidance.
    func allows(_ recording: DJRecording, named: DJRecording?) -> Bool {
        let key = recording.key
        let requested = named?.key == key
        guard !DJProgram.key(recording.artist).isEmpty, !DJProgram.key(recording.title).isEmpty,
              !excluded(recording.artist), !excluded(recording.title) else { return false }
        if let current = room.current, DJRecording(current).key == key, !requested || excluded(current) { return false }
        var lastVote: DJEvent?
        var newest: DJEvent?
        for event in history where event.roomID == room.id {
            let listened = event.source != .pastQueue && (event.observedSeconds > 0 || event.feedback != nil)
            if listened, let date = event.date, newest?.date.map({ date > $0 }) ?? true { newest = event }
            guard DJRecording(event.track).key == key else { continue }
            if excluded(event.track) { return false }
            if listened && !requested {
                if brief.discovery { return false }
                if event.feedback != nil, let date = event.date, lastVote?.date.map({ date > $0 }) ?? true {
                    lastVote = event
                }
            }
        }
        if !requested, let latest = newest, DJRecording(latest.track).key == key { return false }
        return lastVote?.feedback != .dislike && lastVote?.feedback != .skip
    }

    func rejection(_ track: DJTrack, recording: DJRecording) -> String? {
        guard DJProgram.playable(track) else { return "Not a playable track" }
        guard DJProgram.key(track.title) == DJProgram.key(recording.title) else { return "Different title" }
        guard track.credits(recording.artist) else { return "Different artist" }
        guard !excluded(track) else { return "Excluded by request" }
        // A release can identify a different performance even with a bare title.
        return wrongEdition(track.album ?? "", requested: recording.title) ? "Different edition" : nil
    }

    func wrongEdition(_ value: String, requested: String) -> Bool {
        let edition = #/\b(live|karaoke|remix|remixes|tribute|covers|instrumental|remastered|remaster|acoustic|demo)\b/#
        return DJProgram.key(value).matches(of: edition).contains { !DJProgram.contains(requested, String($0.1)) }
    }
}
