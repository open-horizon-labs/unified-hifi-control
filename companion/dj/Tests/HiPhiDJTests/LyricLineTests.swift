import XCTest
import HiPhiDJ

final class LyricLineTests: XCTestCase {
    func testRepeatsOffsetAndUntimedMetadata() {
        let lines = LyricLine.parse("[ar:Artist]\r\n[01:03.5][00:01.20] Refrain\n[00:02]Verse\n[offset:+200]\n[00:70]bad")
        XCTAssertEqual(lines.map(\.text), ["Refrain", "Verse", "Refrain"])
        XCTAssertEqual(lines.map(\.time), [1, 1.8, 63.3])
        XCTAssertTrue(LyricLine.parse("Not timed\n[ar:Artist]").isEmpty)
    }
}
