import Foundation
import XCTest
@testable import ElvoraCore

final class VXWarmTests: XCTestCase {
    private var root: URL!
    private let manager = FileManager.default

    override func setUpWithError() throws {
        root = manager.temporaryDirectory.appendingPathComponent("vx-warm-\(UUID().uuidString)", isDirectory: true)
        try manager.createDirectory(at: root, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws {
        try? manager.removeItem(at: root)
    }

    private func key(_ value: Int) -> String {
        let hex = String(value, radix: 16)
        return String(repeating: "0", count: max(0, 32 - hex.count)) + hex
    }

    private func manifest(count: Int = 200) throws -> VXManifest {
        try VXManifest(titleID: "PPSA01234", build: "01.002.000", identity: "identity",
                   mode: "optimised", sourceRunToken: "run", keys: (0..<count).map(key))
    }

    private func result(_ manifest: VXManifest, completed: Bool = true, succeeded: Bool = true,
                        bad: Int = 0, runtimeFingerprint: String? = "driver-fingerprint",
                        manifestFingerprint: String? = nil) -> VXWarmResult {
        VXWarmResult(manifestFingerprint: manifestFingerprint ?? manifest.fingerprint,
                     runtimeFingerprint: runtimeFingerprint, requestedKeys: manifest.keys.count,
                     knownKeys: manifest.keys.count, made: 12, bad: bad,
                     durationSeconds: 10, succeeded: succeeded, completed: completed)
    }

    func testPolicyCapsTheFirstWarmAndOneWorkerAfterPressure() throws {
        XCTAssertEqual(VXWarmPolicy.limit(for: try manifest(count: 2_500)), 2_000)
        XCTAssertEqual(VXWarmPolicy.limit(for: try manifest(count: 961)), 961)
        XCTAssertEqual(VXWarmPolicy.workers(memoryPressure: false), 2)
        XCTAssertEqual(VXWarmPolicy.workers(memoryPressure: true), 1)
    }

    func testWarmResultKeepsBoundedMemoryEvidenceAndDecodesOlderRecords() throws {
        let current = try manifest()
        let measured = VXWarmResult(manifestFingerprint: current.fingerprint,
                                    runtimeFingerprint: "driver-fingerprint", requestedKeys: 200,
                                    made: 200, durationSeconds: 8, succeeded: true,
                                    completed: true,
                                    peakResidentMB: 508, peakFootprintMB: 343,
                                    peakSwapUsedMB: 2_042, pressureEvents: 0, memorySamples: 12,
                                    memoryBudgetMB: 4_096, workerLimit: 2)
        let decoded = try JSONDecoder().decode(VXWarmResult.self,
                                               from: JSONEncoder().encode(measured))
        XCTAssertEqual(decoded.peakResidentMB, 508)
        XCTAssertEqual(decoded.memoryBudgetMB, 4_096)
        XCTAssertEqual(decoded.workerLimit, 2)
        XCTAssertEqual(decoded.state(for: current), .warm)

        let old = VXWarmResult(manifestFingerprint: current.fingerprint,
                               runtimeFingerprint: "driver-fingerprint", requestedKeys: 200,
                               made: 200, durationSeconds: 8, succeeded: true,
                               completed: true)
        XCTAssertNil(old.peakResidentMB)
    }

    func testPolicyRefusesATinyOrEmptyManifestWithoutWarmingEverything() throws {
        XCTAssertThrowsError(try VXWarmPolicy.validate(try manifest(count: 0))) {
            XCTAssertEqual($0 as? VXManifestError, .empty)
        }
        XCTAssertThrowsError(try VXWarmPolicy.validate(try manifest(count: 199))) {
            XCTAssertEqual($0 as? VXManifestError, .tooFewKeys(199))
        }
        XCTAssertNoThrow(try VXWarmPolicy.validate(try manifest(count: 200)))
    }

    func testStateRequiresTheExactManifestFingerprintAndACompleteCleanWarm() throws {
        let current = try manifest()
        let other = try manifest(count: 201)
        XCTAssertEqual(result(current).state(for: current), .warm)
        XCTAssertEqual(result(current, manifestFingerprint: other.fingerprint).state(for: current), .stale)
        XCTAssertEqual(result(current).state(for: nil), .cold)
        XCTAssertEqual(result(current, completed: false).state(for: current), .partial)
        XCTAssertEqual(result(current, succeeded: false).state(for: current), .partial)
        XCTAssertEqual(result(current, bad: 1).state(for: current), .partial)
        XCTAssertEqual(result(current, runtimeFingerprint: nil).state(for: current), .partial)
        XCTAssertEqual(result(current).state(for: other), .stale)
    }

    func testStoreKeepsResultsByManifestAndAttachesStartupEvidence() throws {
        let current = try manifest()
        let store = VXWarmStore(folder: root, fileManager: manager)
        try store.record(result(current))
        XCTAssertEqual(try store.load().result(for: current)?.made, 12)
        try store.attachStartup(manifest: current, timeToFirstFrameSeconds: 4.5,
                                firstFrameTimesMS: [40, 42, 44], preparedRunToken: "prepared")
        let loaded = try XCTUnwrap(try store.load().result(for: current))
        XCTAssertEqual(loaded.timeToFirstFrameSeconds, 4.5)
        XCTAssertEqual(loaded.firstFrameTimesMS, [40, 42, 44])
        XCTAssertEqual(loaded.preparedRunToken, "prepared")
        XCTAssertEqual(loaded.manifestFingerprint, current.fingerprint)
    }

    func testOlderRecordDisplaysSelectedKnownCountFromRequestedAndSkipped() throws {
        var old = result(try manifest())
        old.knownKeys = 0
        old.requestedKeys = 962
        old.skippedKeys = 191
        XCTAssertEqual(old.selectedKnownKeys, 771)
    }

    func testResultSeparatesDriverGrowthFromTheHostLibrary() throws {
        let value = result(try manifest())
        XCTAssertEqual(value.hostPipelineBuilt, false)
        XCTAssertNil(value.driverCacheGrowthBytes)
        var copied = value
        copied.driverCacheBytesBefore = 100
        copied.driverCacheBytesAfter = 160
        XCTAssertEqual(copied.driverCacheGrowthBytes, 60)
        copied.hostLibraryBytesBefore = 10
        copied.hostLibraryBytesAfter = 11
        XCTAssertTrue(copied.hostLibraryChanged)
        XCTAssertFalse(copied.hostPipelineBuilt)
    }

    func testArgumentsSelectTheManifestAndClampWorkersAndLimit() {
        let args = VXPrepareRunner.arguments(manifestURL: URL(fileURLWithPath: "/tmp/manifest one.txt"),
                                             jobs: 99, limit: 99_999)
        XCTAssertEqual(args, ["warm", "--selection", "Z:\\tmp\\manifest one.txt",
                              "--jobs", "2", "--limit", "2000"])
        XCTAssertFalse(args.contains("--used"))
        XCTAssertFalse(args.contains("translate"))
    }

    func testParserReadsTheSelectionHeaderAndSummary() throws {
        let text = """
        17:00:00 INFO victory: starting
        warm-ledger v2
        961 pipelines known, 20 made before (driver-abc), 3 bad; 941 to make, 2 processes
        selection 961 requested, 940 known, 21 skipped
        940 made in 123.5 s (4 have no host pipeline, 2 ended their process); ms each: median 1.0
        """
        let output = try XCTUnwrap(VXPrepareRunner.parseOutput(text))
        XCTAssertEqual(output.ledgerVersion, 2)
        XCTAssertEqual(output.runtimeFingerprint, "driver-abc")
        XCTAssertEqual(output.requested, 961)
        XCTAssertEqual(output.known, 940)
        XCTAssertEqual(output.skipped, 21)
        XCTAssertEqual(output.made, 940)
        XCTAssertEqual(output.bad, 3)
        XCTAssertEqual(output.refused, 4)
        XCTAssertEqual(output.crashed, 2)
        XCTAssertEqual(output.durationSeconds, 123.5)
        XCTAssertTrue(output.completed)
    }

    func testTheWarmLockRefusesASecondWriter() throws {
        let lock = root.appendingPathComponent("run.lock")
        try VXHeavyLock.acquire(lock, token: "first")
        XCTAssertThrowsError(try VXHeavyLock.acquire(lock, token: "second")) {
            guard case VXPrepareError.locked = $0 else { return XCTFail("wrong error: \($0)") }
        }
        VXHeavyLock.release(lock, token: "second")
        XCTAssertTrue(FileManager.default.fileExists(atPath: lock.path), "a different token must not release the lock")
        VXHeavyLock.release(lock, token: "first")
        XCTAssertFalse(FileManager.default.fileExists(atPath: lock.path))
    }

    func testParserKeepsTheSelectedKnownCountWhenTheHeaderComesAfterIt() throws {
        let text = """
        selection 962 requested, 771 known, 191 skipped
        60671 pipelines known, 0 made before (driver-abc), 0 bad; 771 to make, 2 processes
        771 made in 10 s (2 have no host pipeline, 0 ended their process)
        """
        let output = try XCTUnwrap(VXPrepareRunner.parseOutput(text))
        XCTAssertEqual(output.requested, 962)
        XCTAssertEqual(output.known, 771)
        XCTAssertEqual(output.skipped, 191)
        XCTAssertEqual(output.runtimeFingerprint, "driver-abc")
    }

    func testParserDoesNotClaimACompletedWarmWithoutTheSummary() {
        XCTAssertNil(VXPrepareRunner.parseOutput(
            "961 pipelines known, 20 made before (driver-abc), 3 bad; 941 to make, 2 processes"))
    }

    func testRuntimeCapabilityGateRejectsAnOlderLedger() throws {
        let text = """
        warm-ledger v2
        1 pipelines known, 0 made before (driver-abc), 0 bad; 1 to make, 1 processes
        selection 1 requested, 1 known, 0 skipped
        1 made in 1 s (0 have no host pipeline, 0 ended their process)
        """
        let current = try XCTUnwrap(VXPrepareRunner.parseOutput(text))
        XCTAssertNil(VXPrepareRunner.runtimeCapabilityFailure(current))
        var old = current
        old.ledgerVersion = nil
        XCTAssertNotNil(VXPrepareRunner.runtimeCapabilityFailure(old))
        XCTAssertNotNil(VXPrepareRunner.runtimeCapabilityFailure(nil))
    }
}
