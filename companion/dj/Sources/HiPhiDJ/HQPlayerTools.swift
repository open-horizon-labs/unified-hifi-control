import Foundation

public enum HQPlayerControl: String, Codable, CaseIterable, Sendable {
    case play, pause, stop, next, previous, seek, mute
    case playPause = "play_pause"
    case volumeUp = "volume_up"
    case volumeDown = "volume_down"
    case volumeSet = "volume_set"
}

public enum HQPlayerAction: Equatable, Sendable {
    case set(HQPlayerSetting, String)
    case load(String)
    case control(HQPlayerControl, Double?)

    /// Render the validated values themselves, never a model's account of the change.
    public var summary: String {
        switch self {
        case .set(let setting, let choice): return "\(setting.label): \(choice)"
        case .load(let profile): return "Load “\(profile)” and restart HQPlayer"
        case .control(let control, let value):
            let amount = value.map { String($0) } ?? ""
            switch control {
            case .volumeUp: return "Raise volume by \(amount) dB"
            case .volumeDown: return "Lower volume by \(amount) dB"
            case .volumeSet: return "Set volume to \(amount) dB"
            case .seek: return "Seek to \(amount) seconds"
            case .mute: return "Mute (set volume to minimum)"
            case .playPause: return "Toggle play/pause"
            default: return control.rawValue.capitalized
            }
        }
    }
}

/// Only a trusted caller can bind the room and target. This is intentionally not Decodable.
public struct HQPlayerProposal: Equatable, Sendable {
    public let roomID: String
    public let target: String
    public let action: HQPlayerAction
    fileprivate let recording: DJTrack?
}

public enum HQPlayerTool: Equatable, Sendable, RawRepresentable, Codable {
    case status, profiles, load
    case options(HQPlayerSetting)
    case set(HQPlayerSetting)
    case control(HQPlayerControl)

    public var rawValue: String {
        switch self {
        case .status: "status"
        case .profiles: "profiles"
        case .load: "load_profile"
        case .options(let setting): "options_" + setting.rawValue
        case .set(let setting): "set_" + setting.rawValue
        case .control(let action): action.rawValue
        }
    }

    static let all: [Self] = [.status, .profiles, .load]
        + HQPlayerSetting.allCases.flatMap { [Self.options($0), Self.set($0)] }
        + HQPlayerControl.allCases.map(Self.control)

    public init?(rawValue: String) {
        guard let tool = Self.all.first(where: { $0.rawValue == rawValue }) else { return nil }
        self = tool
    }

    public var readOnly: Bool {
        switch self {
        case .status, .profiles, .options: true
        case .load, .set, .control: false
        }
    }
}

/// Each tool accepts exactly the parameter advertised by the current player.
public struct HQPlayerToolDefinition: Encodable, Sendable {
    public enum Parameter: Encodable, Sendable {
        case none
        case choice([String])
        case value(unit: String, minimum: Double, maximum: Double, step: Double?)
    }

    public let tool: HQPlayerTool
    public let parameter: Parameter
    public let readOnly: Bool
}

/// The only model input to the dispatcher. There is no room, target or connection argument.
public struct HQPlayerCall: Codable, Sendable {
    public let tool: HQPlayerTool
    public let choice: String?
    public let value: Double?

    public init(_ tool: HQPlayerTool, choice: String? = nil, value: Double? = nil) {
        self.tool = tool
        self.choice = choice
        self.value = value
    }

    private enum RoutingKey: String, CodingKey { case room, roomID, target, instance }

    public init(from decoder: Decoder) throws {
        guard try decoder.container(keyedBy: RoutingKey.self).allKeys.isEmpty else {
            throw DJError("A request can’t choose a different room or HQPlayer.")
        }
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        tool = try fields.decode(HQPlayerTool.self, forKey: .tool)
        choice = try fields.decodeIfPresent(String.self, forKey: .choice)
        value = try fields.decodeIfPresent(Double.self, forKey: .value)
    }
}

/// Allowlist what a planner may see. In particular exclude host, diagnostic text, room
/// identity and track/URL metadata. Choice lists are separate, on-demand tool results.
public struct HQPlayerReadback: Encodable, Sendable {
    public let connected: Bool
    public let activeProfile: String?
    public let pipeline: HQPlayerPipeline?
    public let configured: [String: String]?
    public let playing: Bool
    public let volumeDB: Double?
    public let muted: Bool?
    public let positionSeconds: Double?
    public let durationSeconds: Double?
}

public enum HQPlayerResult: Sendable {
    case status(HQPlayerReadback)
    case profiles([String])
    case options(HQPlayerSelection)
    case proposal(HQPlayerProposal)
}

/// A read-only tool session over a single trusted readback. No player or write closure is retained.
public struct HQPlayerTools: Sendable {
    public let roomID: String
    public let target: String
    public let snapshot: HQPlayerSnapshot
    public let profiles: [String]

    public init(roomID: String, target: String, snapshot: HQPlayerSnapshot, profiles: [String]) throws {
        let prefix = "hqplayer:"
        guard !roomID.isEmpty, target.hasPrefix(prefix), target.count > prefix.count,
              target.utf8.elementsEqual(snapshot.room.id.utf8),
              !roomID.hasPrefix(prefix) || roomID.utf8.elementsEqual(target.utf8) else {
            throw DJError("Refresh the room’s HQPlayer connection.")
        }
        self.roomID = roomID
        self.target = target
        self.snapshot = snapshot
        self.profiles = profiles
    }

    public var catalog: [HQPlayerToolDefinition] {
        HQPlayerTool.all.compactMap { tool in
            parameter(for: tool).map { HQPlayerToolDefinition(tool: tool, parameter: $0, readOnly: tool.readOnly) }
        }
    }

    public var readback: HQPlayerReadback {
        let status = snapshot.status, room = snapshot.room
        let configured = status.options.map { options in
            Dictionary(uniqueKeysWithValues: HQPlayerSetting.allCases.map { ($0.rawValue, options[$0].current) })
        }
        return HQPlayerReadback(connected: status.connected, activeProfile: status.activeProfile,
                                pipeline: status.pipeline, configured: configured, playing: room.playing,
                                volumeDB: room.volume, muted: snapshot.muted, positionSeconds: room.seekPosition,
                                durationSeconds: room.current?.duration)
    }

    func parameter(for tool: HQPlayerTool) -> HQPlayerToolDefinition.Parameter? {
        guard tool.readOnly || snapshot.status.connected else { return nil }
        let room = snapshot.room
        switch tool {
        case .status, .profiles: return .some(.none)
        case .options: return snapshot.status.options == nil ? nil : .some(.none)
        case .load: return profiles.isEmpty ? nil : .choice(profiles)
        case .set(let setting):
            guard let choices = snapshot.status.options?[setting].choices, !choices.isEmpty else { return nil }
            return .choice(choices)
        case .control(.next): return snapshot.canNext ? .some(.none) : nil
        case .control(.previous): return snapshot.canPrevious ? .some(.none) : nil
        case .control(.play), .control(.pause), .control(.playPause), .control(.stop): return .some(.none)
        case .control(.seek):
            guard room.canSeek, let duration = room.current?.duration, duration.isFinite, duration > 0 else { return nil }
            return .value(unit: "seconds", minimum: 0, maximum: duration, step: nil)
        case .control(.volumeUp), .control(.volumeDown), .control(.volumeSet), .control(.mute):
            guard let level = room.volume, let low = room.volumeMin, let high = room.volumeMax,
                  let step = room.volumeStep, step.isFinite, step > 0, low.isFinite, high.isFinite,
                  low < high, level >= low, level <= high else { return nil }
            if tool == .control(.mute) { return .some(.none) }
            if tool == .control(.volumeSet) { return .value(unit: "dB", minimum: low, maximum: high, step: step) }
            let limit = tool == .control(.volumeUp) ? high - level : level - low
            guard limit >= step else { return nil }
            return .value(unit: "dB delta", minimum: step, maximum: limit, step: step)
        }
    }

    public func dispatch(_ call: HQPlayerCall) throws -> HQPlayerResult {
        let invalid = DJError("Check the HQPlayer action and its value.")
        switch call.tool {
        case .status, .profiles, .options:
            guard call.choice == nil, call.value == nil else { throw invalid }
            if case .options(let setting) = call.tool {
                guard let options = snapshot.status.options else { throw DJError("HQPlayer settings aren’t available.") }
                return .options(options[setting])
            }
            return call.tool == .status ? .status(readback) : .profiles(profiles)
        case .set(let setting):
            guard let choice = call.choice, call.value == nil else { throw invalid }
            return .proposal(try propose(.set(setting, choice)))
        case .load:
            guard let choice = call.choice, call.value == nil else { throw invalid }
            return .proposal(try propose(.load(choice)))
        case .control(let control):
            guard call.choice == nil else { throw invalid }
            return .proposal(try propose(.control(control, call.value)))
        }
    }

    public func propose(_ action: HQPlayerAction) throws -> HQPlayerProposal {
        guard snapshot.status.connected else { throw DJError("HQPlayer isn’t connected.") }
        switch action {
        case .set(let setting, let choice):
            // Wire names are byte-exact; Swift String equality folds Unicode equivalents.
            guard case .choice(let choices) = parameter(for: .set(setting)),
                  choices.contains(where: { $0.utf8.elementsEqual(choice.utf8) }) else {
                throw DJError("Choose an available value for \(setting.label).")
            }
        case .load(let profile):
            guard profiles.contains(where: { $0.utf8.elementsEqual(profile.utf8) }) else {
                throw DJError("Choose a listed HQPlayer profile.")
            }
        case .control(let control, let value):
            guard let parameter = parameter(for: .control(control)) else { throw DJError("That control isn’t available.") }
            switch (parameter, value) {
            case (.none, nil): break
            case (.value(let unit, let low, let high, _), let number?):
                guard number.isFinite, number >= low, number <= high else {
                    throw DJError("Choose a value between \(low) and \(high) \(unit).")
                }
            default: throw DJError("Check the value for this HQPlayer control.")
            }
        }
        let recording: DJTrack?
        if case .control(.seek, _) = action { recording = snapshot.room.current }
        else { recording = nil }
        return HQPlayerProposal(roomID: roomID, target: target, action: action, recording: recording)
    }

    /// Recheck against fresh tools when the listener confirms, not just when planning.
    public func validate(_ proposal: HQPlayerProposal) throws -> HQPlayerAction {
        guard proposal.roomID.utf8.elementsEqual(roomID.utf8), proposal.target.utf8.elementsEqual(target.utf8) else {
            throw DJError("The room or paired HQPlayer changed. Make a new request.")
        }
        if case .control(.seek, _) = proposal.action {
            guard let recording = proposal.recording, let current = snapshot.room.current,
                  recording.sameRecording(as: current), recording.artworkKey == current.artworkKey,
                  recording.duration == current.duration else {
                throw DJError("The recording changed. Choose a position in the new track.")
            }
        }
        return try propose(proposal.action).action
    }
}
