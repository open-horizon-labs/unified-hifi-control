import Observation

/// Keep taps responsive while the previous adjustment is awaiting its player readback.
@MainActor @Observable
public final class VolumeBatch {
    private let debounce: Duration
    private var roomID: String?
    private var outputID: String?
    private var pending = 0
    private var projectedBase: Double?
    @ObservationIgnored private var waiting: Task<Void, Never>?
    @ObservationIgnored private var sending: Task<Void, Never>?

    public init(debounce: Duration = .milliseconds(180)) {
        self.debounce = debounce
    }

    public func projectedVolume(in room: DJRoom) -> Double? {
        guard room.id == roomID, room.outputID == outputID,
              pending != 0 || projectedBase != nil, let level = Level(room) else { return room.volume }
        // A room refresh can already include the in-flight adjustment. Never add it twice.
        return level.project(pending, from: projectedBase)
    }

    public func tap(_ steps: Int, in room: DJRoom,
                    send: @escaping @MainActor (String, Int) async throws -> Void,
                    onFailure: @escaping @MainActor (Error) -> Void) {
        if room.id != roomID || room.outputID != outputID { cancel() }
        guard let level = Level(room) else { cancel(); return }
        let id = room.id
        roomID = id
        outputID = room.outputID
        pending += steps
        waiting?.cancel()
        guard pending != 0 else {
            waiting = nil
            if sending == nil { projectedBase = nil }
            return
        }

        waiting = Task { [weak self, debounce] in
            do { try await Task.sleep(for: debounce) } catch { return }
            await self?.sending?.value
            guard !Task.isCancelled, let self else { return }

            // Move this task out of the debounce slot before yielding to the transport. Later
            // taps can replace their own timer, but cannot cancel or replay this write.
            self.sending = self.waiting
            self.waiting = nil
            let count = self.pending
            self.pending = 0
            self.projectedBase = level.project(count, from: self.projectedBase)
            do { try await send(id, count) } catch {
                self.projectedBase = nil
                if !Task.isCancelled { onFailure(error) }
            }
            // A queued tap may have captured the room before this write was acknowledged.
            // Carry a successful projection into that burst only, never into a later gesture.
            if self.pending == 0 { self.projectedBase = nil }
            self.sending = nil
        }
    }

    public func cancel() {
        waiting?.cancel()
        waiting = nil
        // The bridge may already have dispatched. Keep the serialization barrier until it ends.
        sending?.cancel()
        projectedBase = nil
        pending = 0
        roomID = nil
        outputID = nil
    }

    private struct Level {
        let value: Double
        let bounds: ClosedRange<Double>
        let step: Double

        init?(_ room: DJRoom) {
            guard let value = room.volume, value.isFinite,
                  let low = room.volumeMin, low.isFinite,
                  let high = room.volumeMax, high.isFinite, low < high,
                  let step = room.volumeStep, step.isFinite, step > 0 else { return nil }
            self.value = value
            self.bounds = low...high
            self.step = step
        }

        func project(_ steps: Int, from base: Double? = nil) -> Double {
            min(bounds.upperBound, max(bounds.lowerBound, (base ?? value) + Double(steps) * step))
        }
    }
}
