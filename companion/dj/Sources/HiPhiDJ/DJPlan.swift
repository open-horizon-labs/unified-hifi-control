import Foundation

public enum DJIntent: String, Sendable {
    case play, preview, afterCurrent, append, question
}

public struct DJRecording: Equatable, Codable, Sendable {
    public let title: String
    public let artist: String

    public init(title: String, artist: String) {
        self.title = title
        self.artist = artist
    }

    init(_ track: DJTrack) { self.init(title: track.title, artist: track.artist) }
    var key: String { DJProgram.key(artist) + "\n" + DJProgram.key(title) }
}

public struct DJBrief: Equatable, Codable, Sendable {
    var direction: String
    var energy: String
    public var exclusions: [String]
    public var anchor: DJRecording?
    public var discovery: Bool
    public var summary: String {
        get { [energy, direction].filter { !$0.isEmpty }.joined(separator: " ") }
        set { direction = newValue; energy = "" }
    }

    public init(summary: String, energy: String = "", exclusions: [String] = [],
                anchor: DJRecording? = nil, discovery: Bool = false) {
        self.direction = summary
        self.energy = energy
        self.exclusions = exclusions
        self.anchor = anchor
        self.discovery = discovery
    }
}

public struct DJPlan: Equatable, Sendable {
    public let brief: DJBrief
    public let intent: DJIntent
    public let recordings: [DJRecording]
    public let continuous: Bool
    public let count: Int?
    let named: DJRecording?
    let preferences: String
    var libraryDiscovery = false

    public init(brief: DJBrief, intent: DJIntent, recordings: [DJRecording], continuous: Bool = true,
                count: Int? = nil, named: DJRecording? = nil, preferences: String = "") {
        self.brief = brief
        self.intent = intent
        self.recordings = recordings
        self.count = count
        self.continuous = continuous && count == nil && intent != .question
        self.named = named
        self.preferences = preferences
    }
}

/// A change to the current session, not a learned preference. An empty field means unchanged.
struct DJChange {
    enum Change: String { case replace, adjust, similar, surprise, reject }
    var intent: DJIntent = .play
    var change: Change = .replace
    var direction = ""
    var energy = ""
    var avoid: [String] = []
    var count: Int?
    var named: DJRecording?

    func trackCount(for text: String) -> Int? {
        // Trust an explicit numeric song count over the open-ended default. Only
        // accept a musical modifier here; durations and other quantities need interpretation.
        if let match = DJProgram.key(text).firstMatch(of: #/\b(\d+) ((?:\p{L}+ )*?)(?:songs?|tracks?|recordings?)\b/#),
           match.2.isEmpty || DJProgram.contains(direction, String(match.2)) {
            return Int(match.1)
        }
        return count
    }

    func brief(for text: String, previous: DJBrief?, current: DJTrack?) -> DJBrief {
        var brief = previous ?? DJBrief(summary: "")
        let input = DJProgram.key(text)
        var action = change
        if input.contains("more like this") { action = .similar }
        if input == "surprise me" { action = .surprise }
        if input == "not this" { action = .reject }

        // A comparison against the current style is a rejection, not a seed. Keep it
        // even if the model returned a new direction but missed the negative clause.
        var rejected = avoid
        if let match = text.firstMatch(of: #/(?i)\bthan this\s+([\w -]+?)(?:\s+(?:stuff|music))?(?:[.,;!?]|$)/#) {
            rejected.append(String(match.1))
            action = .replace
        }
        let style = direction.trimmingCharacters(in: .whitespacesAndNewlines)
        switch action {
        case .replace:
            brief = DJBrief(summary: style, exclusions: brief.exclusions)
        case .adjust:
            if !style.isEmpty && !DJProgram.contains(brief.direction, style) {
                brief.direction = [brief.direction, style].filter { !$0.isEmpty }.joined(separator: ", ")
            }
        case .similar:
            brief.anchor = current.map(DJRecording.init)
            if let current { brief.direction = "More like \(current.title) by \(current.artist)" }
            brief.discovery = false
        case .surprise:
            if brief.anchor != nil { brief.direction = "" }
            brief.anchor = nil
            brief.discovery = true
        case .reject:
            brief.anchor = nil
            if previous?.anchor != nil { brief.direction = style }
        }
        if !energy.isEmpty { brief.energy = energy }
        if brief.direction.isEmpty { brief.direction = action == .surprise ? "Surprise me" : "A fresh selection" }
        // Only an explicit request for a formerly excluded style can restore it.
        if action == .replace {
            brief.exclusions.removeAll { DJProgram.contains(text, $0) && DJProgram.contains(style, $0) }
        }
        var seen = Set(brief.exclusions.map(DJProgram.key))
        for tag in rejected where !DJProgram.key(tag).isEmpty && seen.insert(DJProgram.key(tag)).inserted {
            brief.exclusions.append(tag)
        }
        return brief
    }

    // The model may decline to play, but cannot promote an explicit read-only request.
    static func readOnlyIntent(_ text: String) -> DJIntent? {
        let input = DJProgram.key(text)
        if input.contains(#/\b(preview|show me|suggest|recommend|what (would|could|might) you play)\b/#) {
            return .preview
        }
        if input.contains(#/^(who|whose|what|where|when|why|how|which|tell me|explain)\b/#) ||
            input.contains(#/\b(don t|dont|do not|without|never) (play|change|interrupt|queue|start|skip|stop|touch)\w*\b/#) ||
            text.contains("?") {
            return .question
        }
        return nil
    }
}
