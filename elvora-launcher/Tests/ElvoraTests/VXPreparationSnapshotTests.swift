@testable import Elvora
import ElvoraCore
import XCTest

/// The performance panel may use live preparation data only for the cache it belongs to. These
/// cases pin the four decisions that used to be split between the cache row and the warm/prebuild
/// rows: a complete live state, a stale identity, a stale warm fingerprint, and a partial state.
final class VXPreparationSnapshotTests: XCTestCase {
    private let key = String(repeating: "a", count: 32)

    private func manifest(identity: String = "cache") throws -> VXManifest {
        try VXManifest(titleID: "PPSA00001", build: "01.000", identity: identity,
                   mode: "checkout", sourceRunToken: "run-1", keys: [key])
    }

    private func warm(for manifest: VXManifest, fingerprint: String? = nil) -> VXWarmResult {
        VXWarmResult(manifestFingerprint: fingerprint ?? manifest.fingerprint,
                     runtimeFingerprint: "runtime-a", requestedKeys: 1)
    }

    func testCompleteLivePreparationIsUsedOnlyForItsCacheIdentity() throws {
        let manifest = try manifest()
        let state = VXPreparationState(gameID: "g", phase: .idle, message: nil,
                                       manifest: manifest, result: warm(for: manifest))

        let live = VXPreparationSnapshot.validatedLive(state, cacheIdentity: "cache",
                                                       cacheTitleID: "PPSA00001")

        XCTAssertEqual(live?.manifest?.fingerprint, manifest.fingerprint)
        XCTAssertEqual(live?.result?.runtimeFingerprint, "runtime-a")
    }

    func testALiveManifestFromAnotherIdentityIsRejected() throws {
        let state = VXPreparationState(gameID: "g", phase: .idle, message: nil,
                                       manifest: try manifest(identity: "old-cache"),
                                       result: nil)

        XCTAssertNil(VXPreparationSnapshot.validatedLive(state, cacheIdentity: "cache",
                                                         cacheTitleID: "PPSA00001"))
        XCTAssertNil(VXPreparationSnapshot.validatedLive(state, cacheIdentity: nil,
                                                         cacheTitleID: nil))
    }

    func testAWarmFromAnotherManifestFingerprintIsDroppedForStoreFallback() throws {
        let manifest = try manifest()
        let state = VXPreparationState(gameID: "g", phase: .idle, message: nil,
                                       manifest: manifest,
                                       result: warm(for: manifest, fingerprint: "other"))

        let live = VXPreparationSnapshot.validatedLive(state, cacheIdentity: "cache",
                                                       cacheTitleID: "PPSA00001")

        XCTAssertEqual(live?.manifest?.fingerprint, manifest.fingerprint)
        XCTAssertNil(live?.result)
    }

    func testAPartialLivePreparationKeepsItsManifestAndPhaseButNeedsStoreFallback() throws {
        let manifest = try manifest()
        let state = VXPreparationState(gameID: "g", phase: .warming, message: "warming",
                                       manifest: manifest, result: nil)

        let live = VXPreparationSnapshot.validatedLive(state, cacheIdentity: "cache",
                                                       cacheTitleID: "PPSA00001")

        XCTAssertEqual(live?.manifest?.fingerprint, manifest.fingerprint)
        XCTAssertEqual(live?.phase, .warming)
        XCTAssertNil(live?.result)
        XCTAssertNil(live?.prebuild)
    }
}
