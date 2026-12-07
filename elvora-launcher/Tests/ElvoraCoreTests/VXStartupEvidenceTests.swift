import Foundation
import XCTest
@testable import ElvoraCore

final class VXStartupEvidenceTests: XCTestCase {
    private var root: URL!

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-startup-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(at: root)
    }

    func testFirstFrameUsesTheRuntimeTimestampAndLogCreationTime() throws {
        let log = root.appendingPathComponent("run.log")
        try """
        2026-12-05T23:39:50.000000Z  INFO victory_gpu::host: starting
        \u{001B}[2m2026-12-05T23:39:58.145000Z\u{001B}[0m  INFO victory_gpu::queue: frame presented frame=1
        2026-12-05T23:39:58.312000Z  INFO victory_gpu::queue: frame presented frame=2
        """.write(to: log, atomically: true, encoding: .utf8)
        let created = try XCTUnwrap(ISO8601DateFormatter().date(from: "2026-12-05T23:39:50Z"))
        let evidence = try XCTUnwrap(VXStartupEvidence.read(log: log, logCreatedAt: created))
        XCTAssertEqual(evidence.timeToFirstFrameSeconds, 8.145, accuracy: 0.0001)
        XCTAssertEqual(evidence.firstFrameTimesMS.count, 2)
        XCTAssertEqual(evidence.firstFrameTimesMS[0], 8_145, accuracy: 0.1)
        XCTAssertEqual(evidence.firstFrameTimesMS[1], 8_312, accuracy: 0.1)
    }

    func testAnUntimestampedLogDoesNotInventAStartupTime() throws {
        let log = root.appendingPathComponent("run.log")
        try "frame presented (since the last line: draws) frame=1\n"
            .write(to: log, atomically: true, encoding: .utf8)
        XCTAssertNil(VXStartupEvidence.read(log: log, logCreatedAt: Date()))
    }

    func testTheManifestStoreCanFindTheNewestValidManifestForDisplay() throws {
        let store = VXManifestStore(root: root)
        let first = VXManifest(titleID: "TITLE", build: "1", identity: "id", mode: "checkout",
                               sourceRunToken: "one", recordedAt: Date(timeIntervalSince1970: 100),
                               keys: [String(repeating: "a", count: 32)])
        let second = VXManifest(titleID: "TITLE", build: "1", identity: "id", mode: "optimised",
                                sourceRunToken: "two", recordedAt: Date(timeIntervalSince1970: 200),
                                keys: [String(repeating: "b", count: 32)])
        try store.save(first)
        try store.save(second)
        XCTAssertEqual(store.loadLatest(titleID: "TITLE", identity: "id"), second)
        XCTAssertEqual(store.all(titleID: "TITLE", identity: "id"), [second, first])
    }
}
