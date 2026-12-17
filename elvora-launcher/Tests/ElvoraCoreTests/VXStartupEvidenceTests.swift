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
        let evidence = try XCTUnwrap(try VXStartupEvidence.read(log: log, logCreatedAt: created))
        XCTAssertEqual(evidence.timeToFirstFrameSeconds, 8.145, accuracy: 0.0001)
        XCTAssertEqual(evidence.firstFrameTimesMS.count, 2)
        XCTAssertEqual(evidence.firstFrameTimesMS[0], 8_145, accuracy: 0.1)
        XCTAssertEqual(evidence.firstFrameTimesMS[1], 8_312, accuracy: 0.1)
    }

    func testPipelineAheadSummaryParsesTheLastLineWithAnsiAndArbitraryOrder() throws {
        let log = root.appendingPathComponent("run.log")
        let text = """
        2026-12-05T23:39:50.000000Z  INFO victory_gpu::host: starting
        \u{001B}[2m2026-12-05T23:39:58.145000Z\u{001B}[0m  INFO victory_gpu::queue: frame presented frame=1
        \u{001B}[2m2026-12-05T23:40:01.000000Z\u{001B}[0m  INFO victory_gpu::pipeline::make: pipeline ahead summary pending=4 queue_limit=2048 started=12 completed=8 failed=1 reused=5 skipped=2 paused=0 admitted=14 first_use_cold=7 first_use_cold_ms=123.5 ahead_ready=9 ahead_waits=2 ahead_wait_ms=45.25
        \u{001B}[2m2026-12-05T23:40:02.000000Z\u{001B}[0m  INFO victory_gpu::pipeline::make: pipeline ahead summary pending=0 queue_limit=2048 started_when_set=20 completed=17 failed=2 reused=9 skipped=3 paused=1 admitted=24 first_use_cold=4 first_use_wait_ms=99.5 ahead_first_use_ready=15 ahead_first_use_waits=1 ahead_first_use_wait_ms=8.5
        """
        try text.write(to: log, atomically: true, encoding: .utf8)
        let created = try XCTUnwrap(ISO8601DateFormatter().date(from: "2026-12-05T23:39:50Z"))
        let evidence = try XCTUnwrap(try VXStartupEvidence.read(log: log, logCreatedAt: created))
        let ahead = try XCTUnwrap(evidence.pipelineAhead)
        XCTAssertEqual(ahead.started, 20)
        XCTAssertEqual(ahead.completed, 17)
        XCTAssertEqual(ahead.failed, 2)
        XCTAssertEqual(ahead.reused, 9)
        XCTAssertEqual(ahead.skipped, 3)
        XCTAssertEqual(ahead.paused, 1)
        XCTAssertEqual(ahead.pending, 0)
        XCTAssertEqual(ahead.queueLimit, 2_048)
        XCTAssertEqual(ahead.firstUseCold, 4)
        XCTAssertEqual(ahead.firstUseWaitMS, 99.5)
        XCTAssertEqual(ahead.aheadReadyFirstUse, 15)
        XCTAssertEqual(ahead.aheadWaitMS, 8.5)
    }

    func testPipelineAheadSummaryToleratesMissingAndMalformedValues() throws {
        let log = root.appendingPathComponent("run.log")
        let text = """
        2026-12-05T23:39:58.145000Z  INFO victory_gpu::queue: frame presented frame=1
        2026-12-05T23:40:01.000000Z  INFO victory_gpu::pipeline::make: pipeline ahead summary started=nope completed=3 queue_limit=abc
        """
        try text.write(to: log, atomically: true, encoding: .utf8)
        let created = try XCTUnwrap(ISO8601DateFormatter().date(from: "2026-12-05T23:39:50Z"))
        let ahead = try XCTUnwrap(try VXStartupEvidence.read(log: log, logCreatedAt: created)?.pipelineAhead)
        XCTAssertEqual(ahead.started, 0)
        XCTAssertEqual(ahead.completed, 3)
        XCTAssertEqual(ahead.queueLimit, 0)
        XCTAssertEqual(ahead.reused, 0)
    }

    func testAnOlderLogWithoutAPipelineAheadSummaryStillHasStartupEvidence() throws {
        let log = root.appendingPathComponent("run.log")
        try """
        2026-12-05T23:39:50.000000Z  INFO victory_gpu::host: starting
        2026-12-05T23:39:58.145000Z  INFO victory_gpu::queue: frame presented frame=1
        """.write(to: log, atomically: true, encoding: .utf8)
        let created = try XCTUnwrap(ISO8601DateFormatter().date(from: "2026-12-05T23:39:50Z"))
        let evidence = try XCTUnwrap(try VXStartupEvidence.read(log: log, logCreatedAt: created))
        XCTAssertNil(evidence.pipelineAhead)
    }

    func testAnUntimestampedLogDoesNotInventAStartupTime() throws {
        let log = root.appendingPathComponent("run.log")
        try "frame presented (since the last line: draws) frame=1\n"
            .write(to: log, atomically: true, encoding: .utf8)
        XCTAssertNil(try VXStartupEvidence.read(log: log, logCreatedAt: Date()))
    }

    func testTheManifestStoreCanFindTheNewestValidManifestForDisplay() throws {
        let store = VXManifestStore(root: root)
        let first = try VXManifest(titleID: "TITLE", build: "1", identity: "id", mode: "checkout",
                               sourceRunToken: "one", recordedAt: Date(timeIntervalSince1970: 100),
                               keys: [String(repeating: "a", count: 32)])
        let second = try VXManifest(titleID: "TITLE", build: "1", identity: "id", mode: "optimised",
                                sourceRunToken: "two", recordedAt: Date(timeIntervalSince1970: 200),
                                keys: [String(repeating: "b", count: 32)])
        try store.save(first)
        try store.save(second)
        XCTAssertEqual(store.loadLatest(titleID: "TITLE", identity: "id"), second)
        XCTAssertEqual(store.all(titleID: "TITLE", identity: "id"), [second, first])
    }
}
