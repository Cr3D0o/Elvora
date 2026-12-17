@testable import Elvora
import Combine
import ElvoraCore
import XCTest

@MainActor
final class ControllerRefreshTests: XCTestCase {
    /// The 20-second refresh recomputes the diagnosis every time, but only a different one may
    /// invalidate the app. The same findings must not publish twice.
    func testFindingsPublishOnlyWhenTheDiagnosisChanges() {
        let controllers = Controllers()
        var changes = 0
        let sink = controllers.objectWillChange.sink { _ in changes += 1 }

        controllers.updateFindings([.steamRunning])
        XCTAssertEqual(changes, 1)

        controllers.updateFindings([.steamRunning])
        XCTAssertEqual(changes, 1, "an unchanged finding must not redraw the launcher")

        controllers.updateFindings([.steamRunning, .dualShock3])
        XCTAssertEqual(changes, 2)

        sink.cancel()
    }
}
