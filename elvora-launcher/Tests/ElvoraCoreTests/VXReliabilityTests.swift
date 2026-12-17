import Foundation
import XCTest
@testable import ElvoraCore

final class VXReliabilityTests: XCTestCase {
    private var root: URL!
    private let manager = FileManager.default

    override func setUpWithError() throws {
        root = manager.temporaryDirectory.appendingPathComponent("vx-reliability-\(UUID().uuidString)",
                                                                  isDirectory: true)
        try manager.createDirectory(at: root, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws {
        try? manager.removeItem(at: root)
    }

    private func key(_ value: Int) -> String {
        let hex = String(value, radix: 16)
        return String(repeating: "0", count: max(0, 32 - hex.count)) + hex
    }

    private func identity(digest: String = String(repeating: "a", count: 64)) -> VXCacheIdentity {
        VXCacheIdentity(titleID: "TITLE", build: "1", gameBytes: 1, gameHash: "game",
                        runtimeHash: "runtime", host: "host", d3dMetalVersion: "3.0",
                        profileHash: "profile", executableName: "victory.exe",
                        driverIdentity: String(repeating: "b", count: 64), digest: digest)
    }

    private func cache(_ identity: VXCacheIdentity? = nil) -> VXCacheState {
        let identity = identity ?? self.identity()
        let layout = VXCacheLayout(home: root, titleID: identity.titleID, identity: identity,
                                   driverCacheURL: root.appendingPathComponent("driver"))
        return VXCacheState(identity: identity, layout: layout)
    }

    private func manifest(cache: VXCacheState, count: Int = 200, version: Int = VXManifest.schemaVersion,
                          identity: String? = nil, mode: String = "optimised",
                          build: String = "1") throws -> VXManifest {
        try VXManifest(version: version, titleID: cache.identity.titleID, build: build,
                   identity: identity ?? cache.identity.digest, mode: mode,
                   sourceRunToken: "run", keys: (0..<count).map(key))
    }

    func testLedgerScopesCurrentEntriesAndPreservesLegacyEvidence() throws {
        let pipelines = root.appendingPathComponent("pipelines", isDirectory: true)
        try manager.createDirectory(at: pipelines, withIntermediateDirectories: true)
        let fingerprint = "0123456789abcdef"
        try """
        otherfingerprint \(key(2))
        \(fingerprint) \(key(3)) crashed
        \(key(4)) legacy-failure
        \(fingerprint) malformed
        """.write(to: pipelines.appendingPathComponent("warm-bad.txt"), atomically: true, encoding: .utf8)
        try """
        \(fingerprint) \(key(1))
        otherfingerprint \(key(2))
        """.write(to: pipelines.appendingPathComponent("warm-done.txt"), atomically: true, encoding: .utf8)

        let ledger = VXWarmLedger.read(cache: root, fingerprint: fingerprint)
        XCTAssertEqual(ledger.currentDone, 1)
        XCTAssertEqual(ledger.currentBad, 1)
        XCTAssertEqual(ledger.foreign, 3)
        XCTAssertEqual(ledger.malformed, 1)
        XCTAssertEqual(ledger.badKeys, Set([key(3)]))
        XCTAssertFalse(ledger.unreadable)
    }

    func testCacheReportUsesScopedCountsAndNeverCallsACorruptLedgerWarm() throws {
        let state = cache()
        let pipelines = state.layout.cacheURL.appendingPathComponent("pipelines", isDirectory: true)
        try manager.createDirectory(at: pipelines, withIntermediateDirectories: true)
        let fingerprint = "0123456789abcdef"
        try "\(fingerprint) \(key(1))\nold \(key(2))\n"
            .write(to: pipelines.appendingPathComponent("warm-done.txt"), atomically: true, encoding: .utf8)
        try "\(fingerprint) \(key(3)) hung\nlegacy \(key(4)) old\n"
            .write(to: pipelines.appendingPathComponent("warm-bad.txt"), atomically: true, encoding: .utf8)

        let partial = VXCache.report(cache: state.layout.cacheURL, runtimeFingerprint: fingerprint)
        XCTAssertEqual(partial.warmCurrentDoneCount, 1)
        XCTAssertEqual(partial.warmCurrentBadCount, 1)
        XCTAssertEqual(partial.warmForeignCount, 2)
        XCTAssertEqual(partial.cacheState, .partial)

        try "\(fingerprint) \(key(1))\nold \(key(2))\n"
            .write(to: pipelines.appendingPathComponent("warm-done.txt"), atomically: true, encoding: .utf8)
        try "old \(key(4)) old\n"
            .write(to: pipelines.appendingPathComponent("warm-bad.txt"), atomically: true, encoding: .utf8)
        let warm = VXCache.report(cache: state.layout.cacheURL, runtimeFingerprint: fingerprint)
        XCTAssertEqual(warm.warmCurrentBadCount, 0)
        XCTAssertEqual(warm.cacheState, .warm)

        // A directory where a ledger file belongs makes it unreadable, not empty.
        try manager.removeItem(at: pipelines.appendingPathComponent("warm-done.txt"))
        try manager.createDirectory(at: pipelines.appendingPathComponent("warm-done.txt"),
                                  withIntermediateDirectories: false)
        let corrupt = VXCache.report(cache: state.layout.cacheURL, runtimeFingerprint: fingerprint)
        XCTAssertTrue(corrupt.warmLedgerUnreadable)
        XCTAssertEqual(corrupt.cacheState, .stale)
    }

    func testSymlinkedLedgerIsUnreadable() throws {
        let pipelines = root.appendingPathComponent("pipelines", isDirectory: true)
        try manager.createDirectory(at: pipelines, withIntermediateDirectories: true)
        let real = root.appendingPathComponent("real-done.txt")
        try "fp \(key(1))\n".write(to: real, atomically: true, encoding: .utf8)
        try manager.createSymbolicLink(at: pipelines.appendingPathComponent("warm-done.txt"),
                                       withDestinationURL: real)
        let ledger = VXWarmLedger.read(cache: root, fingerprint: "fp")
        XCTAssertTrue(ledger.unreadable)
        XCTAssertEqual(ledger.currentDone, 0)
    }

    func testCorruptAndFutureWarmStoresAreRejected() throws {
        let store = VXWarmStore(folder: root, fileManager: manager)
        try Data("not json".utf8).write(to: store.file)
        XCTAssertThrowsError(try store.load()) { error in
            guard case VXWarmStoreError.corrupt = error else { return XCTFail("wrong error: \(error)") }
        }

        try JSONEncoder().encode(VXWarmRecords(version: 999)).write(to: store.file)
        XCTAssertThrowsError(try store.load()) { error in
            guard case VXWarmStoreError.unsupportedVersion(999) = error else {
                return XCTFail("wrong error: \(error)")
            }
        }
    }

    func testScopedBadCountCannotBecomeAWarmState() throws {
        let cache = cache()
        let manifest = try manifest(cache: cache)
        let result = VXWarmResult(manifestFingerprint: manifest.fingerprint,
                                  runtimeFingerprint: "runtime", requestedKeys: 200,
                                  made: 200, bad: 0, durationSeconds: 1,
                                  succeeded: true, completed: true,
                                  currentFingerprintBad: 1)
        XCTAssertEqual(result.state(for: manifest), .partial)
        var verified = result
        verified.currentFingerprintBad = 0
        verified.ledgerVerified = false
        XCTAssertEqual(verified.state(for: manifest), .partial)
    }

    func testWarmPolicyRejectsFutureIdentityModeBuildAndTextMismatch() throws {
        let cache = cache()
        let manifestURL = root.appendingPathComponent("selection.txt")
        let valid = try manifest(cache: cache)
        try valid.text.write(to: manifestURL, atomically: true, encoding: .utf8)
        XCTAssertNoThrow(try VXWarmPolicy.validate(valid, cache: cache,
                                                   manifestURL: manifestURL, mode: "optimised"))

        let future = try manifest(cache: cache, version: 2)
        try future.text.write(to: manifestURL, atomically: true, encoding: .utf8)
        XCTAssertThrowsError(try VXWarmPolicy.validate(future, cache: cache,
                                                       manifestURL: manifestURL, mode: "optimised")) {
            XCTAssertEqual($0 as? VXManifestError, .unsupportedVersion(2))
        }

        let wrongIdentity = try manifest(cache: cache, identity: String(repeating: "b", count: 64))
        try wrongIdentity.text.write(to: manifestURL, atomically: true, encoding: .utf8)
        XCTAssertThrowsError(try VXWarmPolicy.validate(wrongIdentity, cache: cache,
                                                       manifestURL: manifestURL, mode: "optimised")) {
            XCTAssertEqual($0 as? VXPrebuildError, .manifestIdentityMismatch)
        }

        try valid.text.write(to: manifestURL, atomically: true, encoding: .utf8)
        XCTAssertThrowsError(try VXWarmPolicy.validate(valid, cache: cache,
                                                       manifestURL: manifestURL, mode: "checkout")) {
            guard case VXPrebuildError.manifestModeMismatch = $0 else {
                return XCTFail("wrong error: \($0)")
            }
        }

        let wrongBuild = try manifest(cache: cache, build: "2")
        try wrongBuild.text.write(to: manifestURL, atomically: true, encoding: .utf8)
        XCTAssertThrowsError(try VXWarmPolicy.validate(wrongBuild, cache: cache,
                                                       manifestURL: manifestURL, mode: "optimised")) {
            guard case VXPrebuildError.manifestBuildMismatch = $0 else {
                return XCTFail("wrong error: \($0)")
            }
        }

        try "different\n".write(to: manifestURL, atomically: true, encoding: .utf8)
        XCTAssertThrowsError(try VXWarmPolicy.validate(valid, cache: cache,
                                                       manifestURL: manifestURL, mode: "optimised")) {
            XCTAssertEqual($0 as? VXManifestError, .textMismatch)
        }
    }

    func testWarmPolicyAllowsATruncatedFirstPassManifest() throws {
        let cache = cache()
        let manifestURL = root.appendingPathComponent("selection.txt")
        let truncated = try manifest(cache: cache, count: VXManifest.firstPassLimit + 1)
        XCTAssertTrue(truncated.truncated)
        XCTAssertEqual(truncated.keys.count, VXManifest.firstPassLimit)
        try truncated.text.write(to: manifestURL, atomically: true, encoding: .utf8)
        XCTAssertNoThrow(try VXWarmPolicy.validate(truncated, cache: cache,
                                                   manifestURL: manifestURL, mode: "optimised"))
    }

    func testUnlaunchedProcessStatusIsSafeToRead() {
        XCTAssertEqual(VXPrepareRunner.exitStatus(Process(), launched: false), -1)
    }

    func testOversizedLedgerIsUnreadableAndNotTreatedAsEmpty() throws {
        let pipelines = root.appendingPathComponent("pipelines", isDirectory: true)
        try manager.createDirectory(at: pipelines, withIntermediateDirectories: true)
        let ledgerURL = pipelines.appendingPathComponent("warm-done.txt")
        manager.createFile(atPath: ledgerURL.path, contents: nil)
        let handle = try FileHandle(forWritingTo: ledgerURL)
        try handle.truncate(atOffset: UInt64(VXWarmLedger.maximumBytes + 1))
        try handle.close()
        let ledger = VXWarmLedger.read(cache: root, fingerprint: "0123456789abcdef")
        XCTAssertTrue(ledger.unreadable)
        XCTAssertEqual(ledger.currentDone, 0)
    }

    func testManifestStoreRejectsFutureSchema() throws {
        let store = VXManifestStore(root: root, fileManager: manager)
        let value = try manifest(cache: cache())
        try store.save(value)
        let json = store.jsonURL(titleID: value.titleID, identity: value.identity, mode: value.mode)
        var text = try String(contentsOf: json, encoding: .utf8)
        text = text.replacingOccurrences(of: "\"version\" : 1", with: "\"version\" : 2")
        try Data(text.utf8).write(to: json)
        XCTAssertThrowsError(try store.load(titleID: value.titleID, identity: value.identity,
                                            mode: value.mode)) {
            XCTAssertEqual($0 as? VXManifestError, .unsupportedVersion(2))
        }
    }

    func testLockNamesTheHeavyJobAndReleasesOnlyItsOwner() throws {
        let lock = root.appendingPathComponent("victory-run.lock")
        try VXRunLock.acquire(lock, token: "token", kind: "warm")
        XCTAssertEqual(VXRunLock.info(lock)?.token, "token")
        XCTAssertEqual(VXRunLock.kind(lock), "warm")
        VXRunLock.releaseIfOwned(lock, pid: getpid() + 1, token: "token")
        XCTAssertTrue(manager.fileExists(atPath: lock.path))
        VXRunLock.releaseIfOwned(lock, pid: getpid(), token: "token")
        XCTAssertFalse(manager.fileExists(atPath: lock.path))
    }

    func testCorruptPrebuildHistoryIsRejectedInsteadOfBecomingEmpty() throws {
        let store = VXPrebuildStore(folder: root, fileManager: manager)
        try Data("not json".utf8).write(to: store.file)
        XCTAssertThrowsError(try store.loadThrowing()) {
            guard case VXPrebuildStoreError.corrupt = $0 else {
                return XCTFail("wrong error: \($0)")
            }
        }
        try JSONEncoder().encode(VXPrebuildRecords(version: 999)).write(to: store.file)
        XCTAssertThrowsError(try store.loadThrowing()) {
            guard case VXPrebuildStoreError.unsupportedVersion(999) = $0 else {
                return XCTFail("wrong error: \($0)")
            }
        }
    }

    func testManifestTextIsRepairedFromAuthoritativeJSONAfterAnInterruptedSave() throws {
        let store = VXManifestStore(root: root, fileManager: manager)
        let value = try manifest(cache: cache())
        try store.save(value)
        let textURL = store.textURL(titleID: value.titleID, identity: value.identity,
                                    mode: value.mode)
        try "truncated selection\n".write(to: textURL, atomically: true, encoding: .utf8)

        let repaired = try XCTUnwrap(store.loadDetailed(titleID: value.titleID,
                                                        identity: value.identity,
                                                        mode: value.mode))
        XCTAssertTrue(repaired.repairedText)
        XCTAssertEqual(repaired.manifest, value)
        XCTAssertEqual(try String(contentsOf: textURL, encoding: .utf8), value.text)

        // A corrupt JSON sidecar is refused; the text sidecar cannot replace it.
        let jsonURL = store.jsonURL(titleID: value.titleID, identity: value.identity, mode: value.mode)
        try Data("not json".utf8).write(to: jsonURL)
        XCTAssertThrowsError(try store.loadDetailed(titleID: value.titleID,
                                                    identity: value.identity,
                                                    mode: value.mode))
    }
}
