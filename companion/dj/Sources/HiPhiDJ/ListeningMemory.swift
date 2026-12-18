import Foundation

/// Credit an interval only when both observations identify the same playing item.
/// A suspended phone, a planned set and another room's queue are not evidence of a listen.
public struct ListeningMemory {
    private struct Sample {
        let track: DJTrack
        let start: Date
        var last: Date
        var index: Int?
    }
    private var samples: [String: Sample] = [:]
    private var snapshots: [String: [DJEvent]] = [:]
    public private(set) var events: [DJEvent]
    public var hasHistory: Bool { !events.isEmpty || !snapshots.isEmpty }

    public init(events: [DJEvent] = [], now: Date = Date()) {
        self.events = events.filter { $0.source == nil && $0.date.map { $0 <= now } == true }
    }

    private func recording(_ track: DJTrack) -> DJTrack {
        // Provider capabilities expire. Never store them or artwork URLs in the journal.
        DJTrack(id: "", title: track.title, artist: track.artist, album: track.album, genre: track.genre, kind: track.kind)
    }

    /// Replace the provider's view, including when access is lost. It never enters the journal.
    public mutating func hydrate(_ rows: [DJHistoryRow], roomID: String) {
        let now = Date().timeIntervalSince1970
        var snapshot: [DJEvent] = []
        for row in rows where row.roomID == roomID {
            guard !row.title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { continue }
            let track = DJTrack(id: "", title: row.title, artist: row.artist ?? "", album: row.album, genre: row.genre)
            switch row.source {
            case .aggregator:
                guard let start = row.startedAt, (0...now).contains(start) else { continue }
                snapshot.append(DJEvent(date: Date(timeIntervalSince1970: start), roomID: roomID, track: track,
                                        observedSeconds: max(0, row.observedSeconds ?? 0), source: .aggregator))
            case .pastQueue:
                snapshot.append(DJEvent(date: nil, roomID: roomID, track: track, source: .pastQueue))
            }
        }
        snapshots[roomID] = snapshot.isEmpty ? nil : snapshot
    }

    private struct Recording: Hashable {
        let title: String
        let artist: String
        let album: String
        init(_ track: DJTrack) {
            title = track.title
            artist = track.artist
            album = track.album ?? ""
        }
    }

    private func enriched(_ event: DJEvent, from other: DJEvent) -> DJEvent {
        guard event.track.genre?.isEmpty != false, let genre = other.track.genre, !genre.isEmpty else { return event }
        let track = DJTrack(id: "", title: event.track.title, artist: event.track.artist,
                            album: event.track.album, genre: genre, kind: event.track.kind)
        return DJEvent(id: event.id, date: event.date, roomID: event.roomID, track: track,
                       feedback: event.feedback, observedSeconds: event.observedSeconds, source: event.source)
    }

    /// Keep feedback and distinct replays. Concurrent observations are evidence of
    /// one interval, not two listens; never add their seconds together.
    public func context(for roomID: String) -> [DJEvent] {
        var result = events.filter { $0.roomID == roomID }
        guard let snapshot = snapshots[roomID] else { return result }
        var observations: [Recording: [Int]] = [:]
        for index in result.indices where result[index].feedback == nil {
            observations[Recording(result[index].track), default: []].append(index)
        }
        for event in snapshot {
            guard let start = event.date else { continue }
            let key = Recording(event.track)
            let end = start.addingTimeInterval(Double(event.observedSeconds))
            if let index = observations[key]?.last(where: { index in
                guard let date = result[index].date else { return false }
                return date == start || (date < end && date.addingTimeInterval(Double(result[index].observedSeconds)) > start)
            }) {
                let existing = result[index]
                result[index] = event.observedSeconds > existing.observedSeconds
                    ? enriched(event, from: existing) : enriched(existing, from: event)
            } else {
                observations[key, default: []].append(result.count)
                result.append(event)
            }
        }
        // Queue order is newest first. Never count the same undated item twice
        // or let it displace a timestamped observation of that recording.
        for event in snapshot where event.source == .pastQueue {
            let key = Recording(event.track)
            if let index = observations[key]?.last {
                result[index] = enriched(result[index], from: event)
            } else {
                observations[key] = [result.count]
                result.append(event)
            }
        }
        return result
    }

    public mutating func interrupt() { samples.removeAll(keepingCapacity: true) }

    public mutating func observe(_ rooms: [DJRoom], at date: Date = Date()) {
        samples = samples.filter { key, _ in rooms.contains { $0.id == key && $0.playing && $0.current != nil } }
        for room in rooms where room.playing {
            guard let track = room.current, !track.title.isEmpty else { samples[room.id] = nil; continue }
            guard var sample = samples[room.id], sample.track.sameRecording(as: track),
                  (0...30).contains(date.timeIntervalSince(sample.last)) else {
                samples[room.id] = Sample(track: track, start: date, last: date)
                continue
            }
            sample.last = date
            let seconds = Int(date.timeIntervalSince(sample.start))
            if seconds > 0 {
                if let index = sample.index {
                    events[index].observedSeconds = seconds
                } else {
                    sample.index = events.count
                    events.append(DJEvent(date: sample.start, roomID: room.id, track: recording(track), observedSeconds: seconds))
                }
            }
            samples[room.id] = sample
        }
    }

    public mutating func rate(_ rating: DJFeedback, track: DJTrack, roomID: String, at date: Date = Date()) {
        events.append(DJEvent(date: date, roomID: roomID, track: recording(track), feedback: rating))
    }

    public mutating func removeLike(track: DJTrack, roomID: String) {
        let key = Recording(track)
        // Samples point into events. Keep indices valid across a removal, including
        // rooms that were playing while the listener changed this favorite.
        let active = samples.compactMapValues { sample in sample.index.map { events[$0].id } }
        events.removeAll { $0.roomID == roomID && $0.feedback == .like && Recording($0.track) == key }
        for (room, id) in active {
            samples[room]?.index = events.lastIndex { $0.id == id }
        }
    }

    /// Local calendar, half-open hour range. 22..<6 includes 23:00 and 01:00, not 06:00.
    public func matching(roomID: String? = nil, day: Date? = nil, weekday: Int? = nil,
                         fromHour: Int = 0, untilHour: Int = 24, genre: String? = nil,
                         artist: String? = nil, album: String? = nil, calendar: Calendar = .current) -> [DJEvent] {
        func matches(_ value: String?, _ term: String?) -> Bool {
            guard let term, !term.isEmpty else { return true }
            return value?.localizedCaseInsensitiveContains(term) == true
        }
        func includes(_ event: DJEvent) -> Bool {
            if let date = event.date {
                if let day, !calendar.isDate(date, inSameDayAs: day) { return false }
                if let weekday, calendar.component(.weekday, from: date) != weekday { return false }
                if fromHour != 0 || untilHour != 24 {
                    let hour = calendar.component(.hour, from: date)
                    if fromHour < untilHour ? (hour < fromHour || hour >= untilHour) : (hour < fromHour && hour >= untilHour) { return false }
                }
            } else if day != nil || weekday != nil || fromHour != 0 || untilHour != 24 {
                return false
            }
            return matches(event.track.genre, genre) && matches(event.track.artist, artist) && matches(event.track.album, album)
        }
        if let roomID { return context(for: roomID).filter(includes) }
        var result = events.filter { snapshots[$0.roomID] == nil && includes($0) }
        for room in snapshots.keys {
            result.append(contentsOf: context(for: room).lazy.filter(includes))
        }
        return result
    }
}
