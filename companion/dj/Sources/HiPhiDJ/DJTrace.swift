import Foundation
import Observation

/// Owned by one DJ turn. Nothing is written to the device log, disk, or a server.
@MainActor @Observable
public final class DJTrace {
    public struct Entry: Identifiable {
        public let id: Int
        public let elapsed: TimeInterval
        public let stage: String
        public let detail: String
    }

    @TaskLocal static var current: DJTrace?
    private let started = ContinuousClock.now
    public private(set) var entries = [Entry]()

    static func record(_ stage: String, _ detail: @autoclosure () -> String) {
        guard let trace = current, !Task.isCancelled else { return }
        let duration = trace.started.duration(to: .now).components
        let elapsed = Double(duration.seconds) + Double(duration.attoseconds) / 1e18
        trace.entries.append(Entry(id: trace.entries.count, elapsed: elapsed, stage: stage, detail: detail()))
    }

    public var report: String {
        entries.map { String(format: "%.2fs  %@\n%@", $0.elapsed, $0.stage, $0.detail) }.joined(separator: "\n\n")
    }
}
