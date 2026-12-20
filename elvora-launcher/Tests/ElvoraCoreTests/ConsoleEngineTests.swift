import ElvoraCore
import XCTest

final class ConsoleEngineTests: XCTestCase {
    func testPlayStationDumpsBelongToArcane() {
        XCTAssertEqual(ConsoleEngine.forExecutable(.elf), .arcane)
        XCTAssertEqual(ConsoleEngine.forExecutable(.container), .arcane)
        XCTAssertEqual(ConsoleEngine.forExecutable(.unreadable), .arcane)
    }

    func testXboxImagesUseTheNativeArcaneLauncher() {
        XCTAssertEqual(ConsoleEngine.forExecutable(.xbox), .arcane)
    }

    func testTheNamesAreTheAbbreviationStyleUsedByTheOtherSystems() {
        XCTAssertEqual(ConsoleEngine.arcane.name, "ARCANE")
        XCTAssertEqual(ConsoleEngine.vx.name, "VORTEX")
        XCTAssertEqual(ConsoleEngine.arcane.platform, "PlayStation")
        XCTAssertEqual(ConsoleEngine.vx.platform, "Xbox")
        XCTAssertEqual(Set(ConsoleEngine.allCases.map(\.name)), Set(["ARCANE", "VORTEX"]))
        XCTAssertEqual(ConsoleEngine.vx.expansion, "Virtualized Orchestration Runtime for Translated EXecution")
        XCTAssertEqual(ConsoleEngine.arcane.expansion, "Advanced Runtime for Compatibility And Native Execution")
    }
}
