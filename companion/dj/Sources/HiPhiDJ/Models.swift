import Foundation

public struct DJRoom: Identifiable, Equatable, Codable, Sendable {
    public let id: String
    public let name: String
    public let provider: String
    public let playing: Bool
    public let current: DJTrack?
    public let volume: Double?
    public let volumeScale: String?
    public let volumeMin: Double?
    public let volumeMax: Double?
    public let volumeStep: Double?
    public let outputID: String?
    public let seekPosition: Double?
    public let canSeek: Bool
    public let canReadQueue: Bool
    public let canSearch: Bool
    public let canQueue: Bool
    public let canSkip: Bool
    /// Direct HQPlayer zone ID for this room. A display name never establishes a pairing.
    public let hqpTarget: String?

    public init(id: String, name: String, provider: String, playing: Bool, current: DJTrack?,
                volume: Double?, volumeScale: String? = nil, volumeMin: Double? = nil,
                volumeMax: Double? = nil, volumeStep: Double? = nil, outputID: String? = nil,
                seekPosition: Double? = nil, canSeek: Bool = false, canReadQueue: Bool = false,
                canSearch: Bool, canQueue: Bool, canSkip: Bool = true, hqpTarget: String? = nil) {
        self.id = id
        self.name = name
        self.provider = provider
        self.playing = playing
        self.current = current
        self.volume = volume
        self.volumeScale = volumeScale
        self.volumeMin = volumeMin
        self.volumeMax = volumeMax
        self.volumeStep = volumeStep
        self.outputID = outputID
        self.seekPosition = seekPosition
        self.canSeek = canSeek
        self.canReadQueue = canReadQueue
        self.canSearch = canSearch
        self.canQueue = canQueue
        self.canSkip = canSkip
        self.hqpTarget = hqpTarget
    }
}

public struct DJTrack: Identifiable, Equatable, Codable, Sendable {
    public let id: String
    public let title: String
    public let artist: String
    public let album: String?
    public let genre: String?
    public let artwork: URL?
    public let artworkKey: String?
    public let duration: Double?
    public let composer: String?
    public let format: String?
    public let sampleRate: Int?
    public let bitDepth: Int?
    public let bitrate: Int?
    public let trackNumber: Int?
    public let discNumber: Int?
    public let kind: String?

    public func sameRecording(as other: DJTrack) -> Bool {
        id == other.id && artist == other.artist && title == other.title && album == other.album
    }

    public init(id: String, title: String, artist: String, album: String? = nil,
                genre: String? = nil, artwork: URL? = nil, artworkKey: String? = nil,
                duration: Double? = nil, composer: String? = nil, format: String? = nil,
                sampleRate: Int? = nil, bitDepth: Int? = nil, bitrate: Int? = nil,
                trackNumber: Int? = nil, discNumber: Int? = nil, kind: String? = nil) {
        self.id = id
        self.title = title
        self.artist = artist
        self.album = album
        self.genre = genre
        self.artwork = artwork
        self.artworkKey = artworkKey
        self.duration = duration
        self.composer = composer
        self.format = format
        self.sampleRate = sampleRate
        self.bitDepth = bitDepth
        self.bitrate = bitrate
        self.trackNumber = trackNumber
        self.discNumber = discNumber
        self.kind = kind
    }
}

public enum DJAction: String, Sendable { case play, pause, next, previous }
public enum DJFeedback: String, Codable, Sendable { case like, dislike, skip }

public enum DJHistorySource: String, Codable, Sendable { case aggregator, pastQueue }

/// Metadata only, never a play target. `startedAt` is in Unix seconds.
public struct DJHistoryRow: Decodable, Sendable {
    let roomID: String
    let source: DJHistorySource
    let title: String
    let artist: String?
    let album: String?
    let genre: String?
    let startedAt: TimeInterval?
    let observedSeconds: Int?
}

public struct DJEvent: Identifiable, Equatable, Codable, Sendable {
    public let id: UUID
    /// Past queue items have no timestamp and aren't proof of a listen.
    public let date: Date?
    /// Absent for the local journal, including entries saved by older builds.
    public let source: DJHistorySource?
    public let roomID: String
    public let track: DJTrack
    public let feedback: DJFeedback?
    public var observedSeconds: Int

    public init(id: UUID = UUID(), date: Date?, roomID: String, track: DJTrack,
                feedback: DJFeedback? = nil, observedSeconds: Int = 0, source: DJHistorySource? = nil) {
        self.id = id
        self.date = date
        self.source = source
        self.roomID = roomID
        self.track = track
        self.feedback = feedback
        self.observedSeconds = observedSeconds
    }
}

public struct DJError: LocalizedError, Sendable {
    public let errorDescription: String?
    private(set) var unconfirmedWrite = false

    public init(_ message: String) { errorDescription = message }

    /// The player may have acted even though its reply didn't confirm the write.
    /// Keep that distinct from a refusal before dispatch.
    @MainActor public init(_ message: String, playerReply: String, unconfirmedWrite: Bool = false) {
        errorDescription = message
        self.unconfirmedWrite = unconfirmedWrite
        DJTrace.record("Player reply", playerReply)
    }
}

@MainActor public protocol DJPlayer: AnyObject {
    func rooms() async throws -> [DJRoom]
    func search(_ query: String, in room: DJRoom) async throws -> [DJTrack]
    func play(_ track: DJTrack, in room: DJRoom, enqueue: Bool, matching: DJLineup?) async throws
    func control(_ action: DJAction, in room: DJRoom) async throws
}
