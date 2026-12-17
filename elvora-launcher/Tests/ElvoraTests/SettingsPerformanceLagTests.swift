import XCTest
import ElvoraCore
@testable import Elvora

/// Building the Settings sidebar must not build the Performance lab. When the category is
/// selected or searched, its stores are decoded once off the main actor into one snapshot; the
/// body only renders that value. The cache measurement stays separately off-main.
@MainActor
final class SettingsPerformanceLagTests: XCTestCase {
    func testSettingsDoesNotBuildThePerformanceLabUntilItIsSelected() async throws {
        let model = try LauncherFixture.model()
        model.performanceLabSnapshotLoader = { .empty }
        model.open(.settings)

        let initial = model.panelCategories()
        let index = try XCTUnwrap(initial.firstIndex { $0.id == "performance" })
        XCTAssertTrue(initial[index].rows.isEmpty,
                      "the Performance lab must stay unbuilt while another category is shown")

        model.panelCategory = index
        _ = model.panelCategories()
        _ = try await readySnapshot(model)
        let selected = model.panelCategories()
        XCTAssertEqual(selected[index].id, "performance")
        XCTAssertTrue(selected[index].rows.contains { $0.id == "performance-vx-cache" })
        XCTAssertEqual(selected.first?.id, initial.first?.id)
        XCTAssertEqual(selected.map(\.id), initial.map(\.id))
    }

    func testOpeningSettingsStartsNoPerformanceRead() async throws {
        let model = try LauncherFixture.model()
        let counter = LoadCounter()
        model.performanceLabSnapshotLoader = {
            await counter.bump()
            return .empty
        }

        model.open(.settings)
        _ = model.panelCategories()
        try await Task.sleep(for: .milliseconds(100))

        let loads = await counter.value
        XCTAssertEqual(loads, 0, "opening Settings must not start the Performance store read")
        XCTAssertNil(model.performanceLabSnapshot)
    }

    func testSearchBuildsThePerformanceLabSoItsRowsCanBeFound() async throws {
        let model = try LauncherFixture.model()
        model.performanceLabSnapshotLoader = { .empty }
        model.open(.settings)
        model.settingsQuery = "low-detail draw"
        _ = model.panelCategories()
        _ = try await readySnapshot(model)

        let found = model.panelCategories()
        let performance = try XCTUnwrap(found.first { $0.id == "performance" })
        XCTAssertTrue(performance.rows.contains { $0.id == "performance-vx-lowdetail" })
    }

    func testCategoryStepIntoLazyPerformanceKeepsItsRowsFocused() async throws {
        let model = try LauncherFixture.model()
        model.performanceLabSnapshotLoader = { .empty }
        model.open(.settings)
        let categories = model.panelCategories()
        let performance = try XCTUnwrap(categories.firstIndex { $0.id == "performance" })
        model.panelCategory = performance
        _ = model.panelCategories()
        _ = try await readySnapshot(model)
        model.panelCategory = performance - 1
        model.panelRow = 0
        model.panelInRows = true

        XCTAssertTrue(model.panelCategoryStep(1))
        XCTAssertEqual(model.panelCategory, performance)
        XCTAssertTrue(model.panelInRows, "the first focusable Performance row is selected")
        let selected = model.panelCategories()
        XCTAssertTrue(selected[performance].rows.indices.contains(model.panelRow),
                      "focus must sit on a row that belongs to the Performance lab")
    }

    /// Stepping into Performance while it loads keeps row focus, then selects the first real
    /// action when the snapshot publishes.
    func testCategoryStepWhileLoadingRestoresFocusWhenTheSnapshotArrives() async throws {
        let model = try LauncherFixture.model()
        let gate = SnapshotGate()
        model.performanceLabSnapshotLoader = {
            await gate.wait()
            return .empty
        }
        model.open(.settings)
        let categories = model.panelCategories()
        let performance = try XCTUnwrap(categories.firstIndex { $0.id == "performance" })
        model.panelCategory = performance - 1
        model.panelRow = 0
        model.panelInRows = true

        XCTAssertTrue(model.panelCategoryStep(1))
        XCTAssertEqual(model.panelCategory, performance)
        XCTAssertTrue(model.panelInRows, "Back still returns to the category list while loading")
        XCTAssertTrue(model.pendingPerformanceFocus)

        await gate.release()
        _ = try await readySnapshot(model)
        XCTAssertFalse(model.pendingPerformanceFocus)
        XCTAssertTrue(model.panelInRows)
        let rows = model.panelCategories()[performance].rows
        XCTAssertTrue(rows.indices.contains(model.panelRow))
        XCTAssertTrue(rows[model.panelRow].focusable,
                      "focus moves to the first real row when the snapshot publishes")
    }

    /// Selecting the category starts the detached read but does not wait for it. The first frame
    /// has stable rows that read no store.
    func testSelectingPerformanceReturnsBeforeTheSnapshotIsReady() async throws {
        let model = try LauncherFixture.model()
        let gate = SnapshotGate()
        model.performanceLabSnapshotLoader = {
            await gate.wait()
            return .empty
        }
        model.open(.settings)
        let categories = model.panelCategories()
        let performance = try XCTUnwrap(categories.firstIndex { $0.id == "performance" })
        model.panelCategory = performance

        let loading = model.panelCategories()[performance].rows
        XCTAssertNil(model.performanceLabSnapshot)
        let tuning = try XCTUnwrap(loading.first { $0.id == "performance-vx-tuning" })
        XCTAssertTrue(try XCTUnwrap(tuning.detail).contains("Reading the persisted tuning"),
                      "the panel draws a placeholder instead of waiting for the store read")

        await gate.release()
        _ = try await readySnapshot(model)
    }

    func testRepeatedPanelBuildsReuseOneSnapshot() async throws {
        let model = try LauncherFixture.model()
        let counter = LoadCounter()
        model.performanceLabSnapshotLoader = {
            await counter.bump()
            try? await Task.sleep(for: .milliseconds(40))
            return .empty
        }
        model.open(.settings)
        let categories = model.panelCategories()
        let performance = try XCTUnwrap(categories.firstIndex { $0.id == "performance" })
        model.panelCategory = performance
        _ = model.panelCategories()
        _ = try await readySnapshot(model)

        for query in ["", "vortex", "cache", ""] {
            model.settingsQuery = query
            _ = model.panelCategories()
        }
        let loads = await counter.value
        XCTAssertEqual(loads, 1, "one snapshot serves selecting and every search keystroke")
    }

    func testANewKeyRejectsTheOlderSnapshot() async throws {
        let model = try LauncherFixture.model()
        let gate = SnapshotGate()
        let slow: @Sendable () async -> PerformanceLabSnapshot = {
            await gate.wait()
            var snapshot = PerformanceLabSnapshot.empty
            snapshot.titleID = "old"
            return snapshot
        }
        let fast: @Sendable () async -> PerformanceLabSnapshot = {
            var snapshot = PerformanceLabSnapshot.empty
            snapshot.titleID = "new"
            return snapshot
        }

        XCTAssertNil(model.cachedPerformanceLabSnapshot(load: slow))
        model.selected = 1
        XCTAssertNil(model.cachedPerformanceLabSnapshot(load: fast))
        for _ in 0..<100 where model.performanceLabSnapshot?.titleID != "new" {
            try await Task.sleep(for: .milliseconds(20))
        }
        XCTAssertEqual(model.performanceLabSnapshot?.titleID, "new")

        await gate.release()
        try await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(model.performanceLabSnapshot?.titleID, "new",
                       "the older game's late snapshot must not replace the current one")
    }

    func testInvalidationDropsAnOlderSnapshot() async throws {
        let model = try LauncherFixture.model()
        model.performanceLabSnapshotLoader = {
            try? await Task.sleep(for: .milliseconds(60))
            return .empty
        }

        XCTAssertNil(model.cachedPerformanceLabSnapshot())
        model.invalidatePerformanceLabSnapshot()
        try await Task.sleep(for: .milliseconds(200))

        XCTAssertNil(model.performanceLabSnapshot,
                     "a completion from before the invalidation must be discarded")
    }

    /// The production read decodes the run store, tuning and evidence archive together, and can
    /// run on a detached task without touching the main actor.
    func testTheSnapshotReadsTheStoresOffMain() async throws {
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("Elvora-performance-snapshot-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let store = PerformanceStore(folder: folder)
        let provenance = PerformanceProvenance(captureID: "fixture", engine: .vx, method: "fixture",
                                                sampleIntervalSeconds: 1, frameMetricsAvailable: true)
        let performance = PerformanceRun(
            fingerprint: PerformanceFingerprint(engine: .vx, titleID: "PPSA00001", gameBuild: "1.0",
                                                scene: "same", input: "menu", machine: "Mac14,2", os: "macOS 14"),
            profile: "checkout-default", source: .realGTAVI,
            samples: [PerformanceSample(frameTimeMS: 20)], provenance: provenance)
        try store.save(performance)
        let evidence = VXABRun(mode: "checkout", profile: "checkout-default", build: "1.0",
                               titleID: "PPSA00001", frames: 120, p50MS: 20,
                               p95MS: 25, maxMS: 30, medianGPUMS: 10, draws: 4_000)
        let tuningStore = VXTuningStore(folder: folder)
        try tuningStore.save(VXTuningState(runs: [evidence], mode: "optimised"))
        let archive = VXEvidenceArchive(folder: folder.appendingPathComponent("vx-evidence", isDirectory: true))
        try archive.record(evidence)

        let snapshot = await Task.detached(priority: .utility) {
            PerformanceLabSnapshot.read(
                titleID: "PPSA00001", hasXbox: false, cache: nil, live: nil,
                cacheApplied: nil, log: nil, performanceStore: store,
                tuningStore: tuningStore, evidenceArchive: archive)
        }.value

        XCTAssertEqual(snapshot.runs.map(\.id), [performance.id])
        XCTAssertEqual(snapshot.tuning.mode, "optimised")
        XCTAssertEqual(snapshot.tuning.runs.map(\.id), [evidence.id])
        XCTAssertEqual(snapshot.evidenceRuns.map(\.id), [evidence.id],
                       "the archive and tuning history are merged once, without duplicates")
        XCTAssertEqual(snapshot.titleID, "PPSA00001")
    }

    func testACancelledSnapshotReadDoesNoStoreWork() async throws {
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("Elvora-cancelled-snapshot-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let store = PerformanceStore(folder: folder)
        try store.save(PerformanceRun(
            fingerprint: PerformanceFingerprint(engine: .vx, titleID: "PPSA00001", gameBuild: "1.0",
                                                scene: "same", input: "menu", machine: "Mac14,2", os: "macOS 14"),
            profile: "checkout-default", source: .realGTAVI,
            samples: [PerformanceSample(frameTimeMS: 20)]))
        let token = PerformanceLabReadCancellation()
        token.cancel()

        let snapshot = await Task.detached(priority: .utility) {
            PerformanceLabSnapshot.read(
                titleID: "PPSA00001", hasXbox: false, cache: nil, live: nil,
                cacheApplied: nil, log: nil, performanceStore: store,
                isCancelled: { token.isCancelled })
        }.value

        XCTAssertTrue(snapshot.runs.isEmpty, "a cancelled read must not decode the run store")
    }

    /// The Xbox branch is the one that matters when a pipeline is ready: a complete live state
    /// supplies the manifest, warm and prebuild rows and the activity label without a store read.
    func testTheSnapshotUsesLiveXboxPreparationForItsCache() async throws {
        let (cache, folder) = try cacheState()
        defer { try? FileManager.default.removeItem(at: folder) }
        let key = String(repeating: "a", count: 32)
        let manifest = try VXManifest(titleID: cache.identity.titleID, build: "1.0",
                                  identity: cache.identity.digest, mode: "checkout",
                                  sourceRunToken: "run-1", keys: [key])
        let warm = VXWarmResult(manifestFingerprint: manifest.fingerprint,
                                runtimeFingerprint: "runtime-a", requestedKeys: 1,
                                made: 1, succeeded: true, completed: true)
        let prebuild = VXPrebuildResult(manifestFingerprint: manifest.fingerprint,
                                        mode: manifest.mode, titleID: manifest.titleID,
                                        cacheIdentity: manifest.identity,
                                        packRoot: "/game/shaders.rpf", packBytes: 1_024,
                                        selectedKeys: 1, matchedKeys: 1, successfulKeys: 1,
                                        logPath: "/tmp/prebuild.log", succeeded: true)
        let live = VXPreparationState(gameID: "g", phase: .warming,
                                      manifest: manifest, result: warm, prebuild: prebuild)

        let snapshot = await Task.detached(priority: .utility) {
            PerformanceLabSnapshot.read(
                titleID: cache.identity.titleID, hasXbox: true, cache: cache, live: live,
                cacheApplied: true, log: nil,
                performanceStore: PerformanceStore(folder: folder),
                tuningStore: VXTuningStore(folder: folder),
                evidenceArchive: VXEvidenceArchive(folder: folder.appendingPathComponent("vx-evidence")))
        }.value

        XCTAssertEqual(snapshot.preparation?.manifest?.fingerprint, manifest.fingerprint)
        XCTAssertEqual(snapshot.preparation?.warm?.runtimeFingerprint, "runtime-a")
        XCTAssertEqual(snapshot.preparation?.prebuild?.id, prebuild.id)
        XCTAssertTrue(snapshot.activity.warming)
        XCTAssertEqual(snapshot.cache?.identity.digest, cache.identity.digest)
        XCTAssertEqual(snapshot.cacheApplied, true)
    }

    /// A fresh launch has no live preparation state. The snapshot must read the stored manifest,
    /// warm and prebuild for the cache instead, without reading them on the main actor.
    func testTheSnapshotFallsBackToStoredXboxPreparation() async throws {
        let (cache, folder) = try cacheState()
        defer { try? FileManager.default.removeItem(at: folder) }
        let key = String(repeating: "b", count: 32)
        let manifest = try VXManifest(titleID: cache.identity.titleID, build: "1.0",
                                  identity: cache.identity.digest, mode: "checkout",
                                  sourceRunToken: "run-2", keys: [key])
        let manifestStore = VXManifestStore(root: folder.appendingPathComponent("manifests"))
        try manifestStore.save(manifest)
        let warm = VXWarmResult(manifestFingerprint: manifest.fingerprint,
                                runtimeFingerprint: "runtime-b", requestedKeys: 1,
                                made: 1, succeeded: true, completed: true)
        let warmStore = VXWarmStore(folder: folder)
        try warmStore.record(warm)
        let prebuild = VXPrebuildResult(manifestFingerprint: manifest.fingerprint,
                                        mode: manifest.mode, titleID: manifest.titleID,
                                        cacheIdentity: manifest.identity,
                                        packRoot: "/game/shaders.rpf", packBytes: 1_024,
                                        selectedKeys: 1, matchedKeys: 1, successfulKeys: 1,
                                        logPath: "/tmp/prebuild.log", succeeded: true,
                                        completed: true)
        let prebuildStore = VXPrebuildStore(folder: folder)
        try prebuildStore.record(prebuild)

        let snapshot = await Task.detached(priority: .utility) {
            PerformanceLabSnapshot.read(
                titleID: cache.identity.titleID, hasXbox: true, cache: cache, live: nil,
                cacheApplied: true, log: nil,
                performanceStore: PerformanceStore(folder: folder),
                tuningStore: VXTuningStore(folder: folder),
                evidenceArchive: VXEvidenceArchive(folder: folder.appendingPathComponent("vx-evidence")),
                manifestStore: manifestStore, warmStore: warmStore, prebuildStore: prebuildStore)
        }.value

        XCTAssertEqual(snapshot.preparation?.manifest?.fingerprint, manifest.fingerprint)
        XCTAssertEqual(snapshot.preparation?.warm?.runtimeFingerprint, "runtime-b")
        XCTAssertEqual(snapshot.preparation?.prebuild?.id, prebuild.id)
        XCTAssertFalse(snapshot.activity.recording)
        XCTAssertFalse(snapshot.activity.warming)
    }

    func testCacheMeasurementIsPendingThenPublishedOnceForDuplicateRequests() async throws {
        let model = try LauncherFixture.model()
        let (cache, folder) = try cacheState()
        defer { try? FileManager.default.removeItem(at: folder) }
        let counter = LoadCounter()
        let measure: @Sendable () async -> VXCacheReport = {
            await counter.bump()
            try? await Task.sleep(for: .milliseconds(60))
            return VXCacheReport(bytes: 123, files: 4)
        }

        XCTAssertNil(model.cachedVXCacheReport(for: cache, log: nil, preparation: nil, measure: measure))
        XCTAssertNil(model.cachedVXCacheReport(for: cache, log: nil, preparation: nil, measure: measure))
        try await Task.sleep(for: .milliseconds(250))

        let loads = await counter.value
        XCTAssertEqual(loads, 1, "the same key must coalesce while its measurement is pending")
        XCTAssertEqual(model.vxCacheReport?.bytes, 123)
        XCTAssertEqual(model.vxCacheReport?.files, 4)
    }

    func testTheProductionLoaderMeasuresATemporaryCacheOffMain() async throws {
        let model = try LauncherFixture.model()
        let (cache, folder) = try cacheState()
        defer { try? FileManager.default.removeItem(at: folder) }
        let cacheFolder = cache.layout.cacheURL
        let shaders = cacheFolder.appendingPathComponent("shaders", isDirectory: true)
        try FileManager.default.createDirectory(at: shaders, withIntermediateDirectories: true)
        try Data(repeating: 0, count: 4_096).write(to: shaders.appendingPathComponent("compiled.bin"))

        XCTAssertNil(model.cachedVXCacheReport(for: cache, log: nil, preparation: nil))
        for _ in 0..<100 where model.vxCacheReport == nil {
            try await Task.sleep(for: .milliseconds(20))
        }

        XCTAssertEqual(model.vxCacheReport?.files, 1)
        XCTAssertGreaterThan(model.vxCacheReport?.shadersBytes ?? 0, 0)
    }

    func testInvalidationDropsAPendingCacheMeasurement() async throws {
        let model = try LauncherFixture.model()
        let (cache, folder) = try cacheState()
        defer { try? FileManager.default.removeItem(at: folder) }
        let measure: @Sendable () async -> VXCacheReport = {
            try? await Task.sleep(for: .milliseconds(60))
            return VXCacheReport(bytes: 999, files: 9)
        }

        XCTAssertNil(model.cachedVXCacheReport(for: cache, log: nil, preparation: nil, measure: measure))
        model.invalidateVXCacheReport()
        try await Task.sleep(for: .milliseconds(200))

        XCTAssertNil(model.vxCacheReport, "a completion from before the invalidation must be discarded")
    }

    func testANewCacheKeyRejectsTheOlderCompletion() async throws {
        let model = try LauncherFixture.model()
        let (first, firstFolder) = try cacheState()
        let (second, secondFolder) = try cacheState()
        defer {
            try? FileManager.default.removeItem(at: firstFolder)
            try? FileManager.default.removeItem(at: secondFolder)
        }
        let slow: @Sendable () async -> VXCacheReport = {
            try? await Task.sleep(for: .milliseconds(120))
            return VXCacheReport(bytes: 111, files: 1)
        }
        let fast: @Sendable () async -> VXCacheReport = {
            try? await Task.sleep(for: .milliseconds(10))
            return VXCacheReport(bytes: 222, files: 2)
        }

        XCTAssertNil(model.cachedVXCacheReport(for: first, log: nil, preparation: nil, measure: slow))
        XCTAssertNil(model.cachedVXCacheReport(for: second, log: nil, preparation: nil, measure: fast))
        try await Task.sleep(for: .milliseconds(300))

        XCTAssertEqual(model.vxCacheReport?.bytes, 222,
                       "the older identity's late completion must not replace the current report")
    }

    private func readySnapshot(_ model: AppModel) async throws -> PerformanceLabSnapshot {
        for _ in 0..<100 {
            if let snapshot = model.performanceLabSnapshot { return snapshot }
            try await Task.sleep(for: .milliseconds(20))
        }
        return try XCTUnwrap(model.performanceLabSnapshot, "the Performance snapshot never arrived")
    }

    private func cacheState() throws -> (VXCacheState, URL) {
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("Elvora-cache-report-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let game = folder.appendingPathComponent("game.exe")
        let runtime = folder.appendingPathComponent("victory.exe")
        let profile = folder.appendingPathComponent("profile.json")
        try Data("game".utf8).write(to: game)
        try Data("runtime".utf8).write(to: runtime)
        try Data("profile".utf8).write(to: profile)
        let cache = try VXCacheState.make(titleID: "PPSA00001", build: "1.0",
                                           source: game, runtime: runtime,
                                           runtimeHash: String(repeating: "a", count: 64),
                                           host: "Mac14,2", d3dMetalVersion: "1.0",
                                           profile: profile, home: folder,
                                           driverCacheURL: folder.appendingPathComponent("driver", isDirectory: true))
        return (cache, folder)
    }
}

private actor LoadCounter {
    private(set) var value = 0

    func bump() {
        value += 1
    }
}

private actor SnapshotGate {
    private var waiting: CheckedContinuation<Void, Never>?
    private var open = false

    func wait() async {
        guard !open else { return }
        await withCheckedContinuation { waiting = $0 }
    }

    func release() {
        open = true
        waiting?.resume()
        waiting = nil
    }
}
