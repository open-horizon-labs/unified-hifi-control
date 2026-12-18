import XCTest
@testable import HiPhiDJ

final class VolumeBatchTests: XCTestCase {
    private func room(_ id: String = "den", volume: Double = -30, step: Double? = 0.5,
                      output: String? = nil) -> DJRoom {
        DJRoom(id: id, name: id, provider: "roon", playing: true, current: nil,
               volume: volume, volumeScale: "decibel", volumeMin: -80, volumeMax: -5, volumeStep: step,
               outputID: output, canSearch: true, canQueue: true)
    }

    @MainActor
    func testBurstProjectsNativeStepsThenSendsOneNetChange() async {
        let batch = VolumeBatch(debounce: .zero)
        let delivered = expectation(description: "one signed adjustment")
        var calls = [Int]()
        for step in [1, 1, -1, 1, 1] {
            batch.tap(step, in: room()) { id, steps in
                XCTAssertEqual(id, "den")
                calls.append(steps)
                delivered.fulfill()
            } onFailure: { XCTFail($0.localizedDescription) }
        }
        XCTAssertTrue(calls.isEmpty)
        XCTAssertEqual(batch.projectedVolume(in: room()), -28.5)
        XCTAssertEqual(batch.projectedVolume(in: room("hall")), -30)
        await fulfillment(of: [delivered], timeout: 1)
        XCTAssertEqual(calls, [3])
        XCTAssertEqual(batch.projectedVolume(in: room(volume: -29)), -29)
    }

    @MainActor
    func testProjectionUsesDeviceLimitsAndOppositeTapsCancelBeforeSending() async {
        let batch = VolumeBatch(debounce: .zero)
        let sent = expectation(description: "only the final burst is sent")
        for (count, projection) in [(100, -5.0), (-100, -30.0), (-200, -80.0), (200, -30.0)] {
            batch.tap(count, in: room()) { _, _ in XCTFail("net zero") } onFailure: { XCTFail($0.localizedDescription) }
            XCTAssertEqual(batch.projectedVolume(in: room()), projection)
        }
        batch.tap(-120, in: room(step: 0.25)) { _, steps in
            XCTAssertEqual(steps, -120)
            sent.fulfill()
        } onFailure: { XCTFail($0.localizedDescription) }
        XCTAssertEqual(batch.projectedVolume(in: room(step: 0.25)), -60)
        await fulfillment(of: [sent], timeout: 1)
    }

    @MainActor
    func testSecondBurstDoesNotJumpBackToThePreWriteLevelDuringDispatch() async {
        let batch = VolumeBatch(debounce: .zero)
        let delivered = expectation(description: "both writes finished")
        let initial = room()
        batch.tap(4, in: initial) { _, _ in
            batch.tap(2, in: initial) { _, steps in
                XCTAssertEqual(steps, 2)
                XCTAssertEqual(batch.projectedVolume(in: initial), -27)
                delivered.fulfill()
            } onFailure: { XCTFail($0.localizedDescription) }
        } onFailure: { XCTFail($0.localizedDescription) }
        await fulfillment(of: [delivered], timeout: 1)
    }

    @MainActor
    func testTapsDuringFailedWriteSendOnlyTheirOwnDeltaAndDoNotDoubleCountReadback() async {
        let batch = VolumeBatch(debounce: .zero)
        let started = expectation(description: "first write started")
        let next = expectation(description: "queued taps sent")
        var release: CheckedContinuation<Void, Never>?
        var calls = [Int]()
        var failures = [String]()
        batch.tap(3, in: room()) { _, steps in
            calls.append(steps)
            await withCheckedContinuation { release = $0; started.fulfill() }
            throw DJError("readback failed")
        } onFailure: { failures.append($0.localizedDescription) }
        await fulfillment(of: [started], timeout: 1)
        for _ in 0..<2 {
            batch.tap(-1, in: room()) { _, steps in
                XCTAssertEqual(failures, ["readback failed"])
                calls.append(steps)
                next.fulfill()
            } onFailure: { XCTFail($0.localizedDescription) }
        }
        XCTAssertEqual(batch.projectedVolume(in: room(volume: -28.5)), -29.5)
        release?.resume()
        await fulfillment(of: [next], timeout: 1)
        XCTAssertEqual(calls, [3, -2])
        XCTAssertEqual(batch.projectedVolume(in: room(volume: -31)), -31)
    }

    @MainActor
    func testSelectionAndLifecycleDiscardUnsentTapsAndIgnoreLateFailure() async {
        let batch = VolumeBatch(debounce: .zero)
        let started = expectation(description: "write to first room started")
        let next = expectation(description: "new room only")
        var release: CheckedContinuation<Void, Never>?
        var finished = false
        batch.tap(-1, in: room()) { _, _ in
            await withCheckedContinuation { release = $0; started.fulfill() }
            finished = true
            throw DJError("stale error")
        } onFailure: { XCTFail($0.localizedDescription) }
        await fulfillment(of: [started], timeout: 1)
        @MainActor func discarded(_ room: DJRoom) {
            batch.tap(1, in: room) { _, _ in XCTFail("stale write") } onFailure: { XCTFail($0.localizedDescription) }
        }
        discarded(room())
        batch.cancel()
        XCTAssertEqual(batch.projectedVolume(in: room()), -30)
        discarded(room())
        discarded(room("office"))
        discarded(room("hall", step: nil))
        discarded(room("hall", output: "amp"))
        XCTAssertEqual(batch.projectedVolume(in: room("hall", output: "other")), -30)
        batch.tap(-1, in: room("hall", output: "other")) { id, steps in
            XCTAssertTrue(finished)
            XCTAssertEqual(id, "hall")
            XCTAssertEqual(steps, -1)
            next.fulfill()
        } onFailure: { XCTFail($0.localizedDescription) }
        release?.resume()
        await fulfillment(of: [next], timeout: 1)
    }
}
