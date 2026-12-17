@testable import ElvoraCore
import XCTest

final class ArcaneEngineGraphicsTests: XCTestCase {
    func testDecodesTheEnginesRealDeviceReport() throws {
        let json = """
        {"available":true,"backend":"metal","presenter":true,"device":"Apple M3","headless":false,
         "low_power":false,"max_buffer_length":4294967296,"recommended_max_working_set_size":5726633984,
         "removable":false,"unified_memory":true}
        """
        let info = try JSONDecoder().decode(ArcaneEngine.GraphicsInfo.self, from: Data(json.utf8))
        XCTAssertTrue(info.available)
        XCTAssertEqual(info.backend, "metal")
        XCTAssertEqual(info.presenter, true)
        XCTAssertEqual(info.device, "Apple M3")
        XCTAssertEqual(info.unifiedMemory, true)
        XCTAssertEqual(info.maxBufferLength, 4_294_967_296)
        XCTAssertEqual(info.recommendedMaxWorkingSetSize, 5_726_633_984)
    }

    func testDecodesMetalUnavailabilityWithoutInventingADevice() throws {
        let json = #"{"available":false,"backend":"metal","error":"no system default device"}"#
        let info = try JSONDecoder().decode(ArcaneEngine.GraphicsInfo.self, from: Data(json.utf8))
        XCTAssertFalse(info.available)
        XCTAssertNil(info.device)
        XCTAssertEqual(info.error, "no system default device")
    }

    func testAnUnreadableEngineReportBecomesAnExplicitUnavailableRow() {
        let info = ArcaneEngine.GraphicsInfo.unavailable("ARCANE returned no readable Metal report")
        XCTAssertFalse(info.available)
        XCTAssertNil(info.device)
        XCTAssertEqual(info.error, "ARCANE returned no readable Metal report")
    }
}
