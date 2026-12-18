/// `room` is the direct player, not the source zone whose audio it processes.
public struct HQPlayerSnapshot: Codable, Equatable, Sendable {
    public let status: HQPlayerStatus
    public let room: DJRoom
    public let muted: Bool?
    public let canNext: Bool
    public let canPrevious: Bool
}

public struct HQPlayerStatus: Codable, Equatable, Sendable {
    public let connected: Bool
    public let host: String?
    public let activeProfile: String?
    public let pipeline: HQPlayerPipeline?
    public let options: HQPlayerOptions?
    public let optionsUnavailableReason: String?

    enum CodingKeys: String, CodingKey {
        case connected, host, pipeline, options
        case activeProfile = "active_profile"
        case optionsUnavailableReason = "options_unavailable_reason"
    }
}

/// What is actually running, which can differ from the configured selections.
public struct HQPlayerPipeline: Codable, Equatable, Sendable {
    public let state: String
    public let mode: String
    public let filter: String
    public let shaper: String
    public let rate: Int
}

public enum HQPlayerSetting: String, CaseIterable, Codable, Sendable {
    case mode, samplerate, filter1x, filterNx, shaper
    case junkFilter = "junk_filter"
    case matrixProfile = "matrix_profile"
    case convolution
    case adaptiveVolume = "adaptive_volume"
    case repeatMode = "repeat"
    case random

    public var label: String {
        switch self {
        case .mode: "Mode"
        case .samplerate: "Sample rate"
        case .filter1x: "1× filter"
        case .filterNx: "N× filter"
        case .shaper: "Shaper / dither"
        case .junkFilter: "Junk filter"
        case .matrixProfile: "Matrix profile"
        case .convolution: "Convolution"
        case .adaptiveVolume: "Adaptive volume"
        case .repeatMode: "Repeat"
        case .random: "Shuffle"
        }
    }
}

public struct HQPlayerSelection: Codable, Equatable, Sendable {
    public let current: String
    public let choices: [String]

    fileprivate static func toggle(_ value: Bool) -> Self {
        Self(current: String(value), choices: ["false", "true"])
    }
}

public struct HQPlayerOptions: Codable, Equatable, Sendable {
    public let mode: HQPlayerSelection
    public let samplerate: HQPlayerSelection
    public let filter1x: HQPlayerSelection
    public let filterNx: HQPlayerSelection
    public let shaper: HQPlayerSelection
    public let junkFilter: HQPlayerSelection
    public let matrixProfile: HQPlayerSelection
    public let convolution: Bool
    public let adaptiveVolume: Bool
    public let repeatMode: String
    public let random: Bool

    enum CodingKeys: String, CodingKey {
        case mode, samplerate, filter1x, filterNx, shaper, convolution, random
        case junkFilter = "junk_filter"
        case matrixProfile = "matrix_profile"
        case adaptiveVolume = "adaptive_volume"
        case repeatMode = "repeat"
    }

    public subscript(setting: HQPlayerSetting) -> HQPlayerSelection {
        switch setting {
        case .mode: mode
        case .samplerate: samplerate
        case .filter1x: filter1x
        case .filterNx: filterNx
        case .shaper: shaper
        case .junkFilter: junkFilter
        case .matrixProfile: matrixProfile
        case .convolution: .toggle(convolution)
        case .adaptiveVolume: .toggle(adaptiveVolume)
        case .repeatMode: HQPlayerSelection(current: repeatMode, choices: ["off", "one", "all"])
        case .random: .toggle(random)
        }
    }
}
