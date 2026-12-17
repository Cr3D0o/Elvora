import XCTest
@testable import ElvoraCore

final class VXMemoryTelemetryTests: XCTestCase {
    private var evidenceContext: VXRunContext {
        let samples = (0..<6).map { _ in
            VXFrameSample(frameTimeMS: 100, preparingMS: 1, gpuMS: 50, drawsPerFrame: 4_800)
        }
        return VXRunContext(
            scene: .gameplay,
            cacheApplied: true,
            cache: VXCacheEvidence(state: .warm, bytes: 1, files: 1),
            manifest: VXManifestEvidence(fingerprint: "manifest-test", build: "1",
                                         identity: "cache-test", mode: "test", keys: 1,
                                         truncated: false,
                                         recordedAt: Date(timeIntervalSince1970: 1_800_000_000)),
            versions: VXRunVersions(cacheIdentity: "cache-test"),
            frameSummary: try! VXFrameLog.summarize(samples, warmupFrames: VXFrameLog.defaultWarmupFrames))
    }
    func testTreeParseSumsOnlyDescendantsAndFootprint() {
        let output = """
        100 1 5.0 204800
        101 100 10.0 102400
        102 2 1.0 999999
        """
        let snapshot = VXMemoryTelemetry.parse(output, rootPID: 100) { pid in
            switch pid {
            case 100: return 250
            case 101: return 120
            default: return 1
            }
        }
        XCTAssertEqual(snapshot?.residentMB, 300)
        XCTAssertEqual(snapshot?.footprintMB, 370)
        XCTAssertEqual(snapshot?.cpuPercent, 15)
        XCTAssertEqual(snapshot?.processCount, 2)
        // The overlay finds the Wine window only among the runtime's own tree.
        XCTAssertEqual(snapshot?.processIdentifiers, [100, 101])
    }

    func testParseRejectsMissingRootAndInvalidRows() {
        XCTAssertNil(VXMemoryTelemetry.parse("101 100 1.0 10", rootPID: 100))
        XCTAssertNil(VXMemoryTelemetry.parse("", rootPID: 100))
        XCTAssertNil(VXMemoryTelemetry.parse("not a process table", rootPID: 1))
    }

    func testSamplerTracksPeaksPressureTransitionsAndBudget() {
        var sampler = VXMemorySampler(budgetMB: 400)
        sampler.observe(VXMemorySnapshot(residentMB: 200, footprintMB: 250, cpuPercent: 10,
                                         processCount: 2, swapUsedMB: 100, pressureLevel: 1))
        sampler.observe(VXMemorySnapshot(residentMB: 300, footprintMB: 350, cpuPercent: 20,
                                         processCount: 2, swapUsedMB: 500, pressureLevel: 2))
        sampler.observe(VXMemorySnapshot(residentMB: 250, footprintMB: 350, cpuPercent: 20,
                                         processCount: 2, swapUsedMB: 600, pressureLevel: 4))
        XCTAssertEqual(sampler.sampleCount, 3)
        XCTAssertEqual(sampler.peakResidentMB, 300)
        XCTAssertEqual(sampler.peakFootprintMB, 350)
        XCTAssertEqual(sampler.peakSystemSwapUsedMB, 600)
        XCTAssertEqual(sampler.pressureEvents, 1)
        XCTAssertEqual(sampler.highestPressureLevel, 4)
        XCTAssertFalse(sampler.overBudget)
        sampler.observe(VXMemorySnapshot(residentMB: 401, footprintMB: 401, cpuPercent: 0,
                                         processCount: 1, swapUsedMB: 0, pressureLevel: 1))
        XCTAssertTrue(sampler.overBudget)
    }

    func testBudgetAndPressureUseTheLargerFootprint() {
        var sampler = VXMemorySampler(budgetMB: 300)
        sampler.observe(VXMemorySnapshot(residentMB: 280, footprintMB: 305, cpuPercent: 0,
                                         processCount: 1, swapUsedMB: nil, pressureLevel: 1))
        XCTAssertTrue(sampler.overBudget)
        XCTAssertNotNil(VXMemoryControl.shouldStop(sampler, pressureLevel: 1,
                                                   initialPressureLevel: 1))
    }

    func testPressureTransitionStopsButStartingUnderPressureDoesNot() {
        var sampler = VXMemorySampler(budgetMB: 4_096)
        sampler.observe(VXMemorySnapshot(residentMB: 100, footprintMB: 100, cpuPercent: 0,
                                         processCount: 1, swapUsedMB: 0, pressureLevel: 1))
        XCTAssertNil(VXMemoryControl.shouldStop(sampler, pressureLevel: 1,
                                                initialPressureLevel: 1))
        XCTAssertNotNil(VXMemoryControl.shouldStop(sampler, pressureLevel: 2,
                                                   initialPressureLevel: 1))
        XCTAssertNil(VXMemoryControl.shouldStop(sampler, pressureLevel: 2,
                                                initialPressureLevel: 2))
        XCTAssertNotNil(VXMemoryControl.shouldStop(sampler, pressureLevel: 4,
                                                   initialPressureLevel: 2))
    }

    func testPressureCapsWarmWorkersAndDefaultBudgetIsExplicit() {
        XCTAssertEqual(VXMemoryControl.warmWorkers(pressureLevel: 1), 2)
        XCTAssertEqual(VXMemoryControl.warmWorkers(pressureLevel: 2), 1)
        XCTAssertEqual(VXMemoryControl.warmWorkers(pressureLevel: 4), 1)
        XCTAssertEqual(VXWarmPolicy.workers(pressureLevel: 2), 1)
        XCTAssertEqual(VXWarmPolicy.maximumWarmResidentMB, 4_096)
        XCTAssertEqual(VXWarmPolicy.memoryLimitMB(requested: 8_192,
                                                  physicalMemoryBytes: UInt64(8) << 30), 4_096)
        XCTAssertEqual(VXWarmPolicy.memoryLimitMB(requested: 512,
                                                  physicalMemoryBytes: UInt64(8) << 30), 512)
    }

    func testSingleLeverEvaluatorAcceptsOneMemoryWin() {
        let baseline = (0..<3).map { _ -> VXABRun in
            VXABRun(mode: "checkout", profile: "checkout-default", build: "1", titleID: "gta",
                    durationSeconds: 600, frames: 120, p50MS: 100, p95MS: 120, maxMS: 200,
                    medianGPUMS: 10, draws: 100, peakResidentMB: 1_000, pressureEvents: 2,
                    context: evidenceContext)
        }
        let candidate = (0..<3).map { _ -> VXABRun in
            VXABRun(mode: "optimised", profile: "16gb", build: "1", titleID: "gta",
                    durationSeconds: 600, frames: 120, p50MS: 99, p95MS: 119, maxMS: 198,
                    medianGPUMS: 10, draws: 100, lever: "idle-release",
                    leverSwitches: ["VICTORY_IDLE_RELEASE_S=30"],
                    peakResidentMB: 900, pressureEvents: 0, context: evidenceContext)
        }
        let evaluation = VXSingleLeverAB.evaluate(baseline: baseline, candidate: candidate)
        XCTAssertEqual(evaluation.verdict, .candidateFaster)
        XCTAssertGreaterThan(evaluation.peakRSSDeltaPercent ?? 0, 9)
        XCTAssertEqual(evaluation.pressureDelta, 2)
    }

    func testSingleLeverEvaluatorRejectsPressureIncreaseAndMultiSwitchCandidate() {
        let baseline = [VXABRun(mode: "checkout", profile: "checkout-default", build: "1",
                                titleID: "gta", durationSeconds: 600, frames: 120,
                                p50MS: 100, p95MS: 120, maxMS: 200, medianGPUMS: 10,
                                draws: 100, peakResidentMB: 1_000, pressureEvents: 2,
                                context: evidenceContext)]
        let worsePressure = [VXABRun(mode: "optimised", profile: "16gb", build: "1",
                                     titleID: "gta", durationSeconds: 600, frames: 120,
                                     p50MS: 99, p95MS: 119, maxMS: 198, medianGPUMS: 10,
                                     draws: 100, lever: "idle-release",
                                     leverSwitches: ["VICTORY_IDLE_RELEASE_S=30"],
                                     peakResidentMB: 900, pressureEvents: 3,
                                     context: evidenceContext)]
        let pressureEvaluation = VXSingleLeverAB.evaluate(baseline: baseline,
                                                          candidate: worsePressure)
        XCTAssertEqual(pressureEvaluation.verdict, .invalid)
        XCTAssertTrue(pressureEvaluation.reasons.contains { $0.contains("pressure increased") })

        var twoSwitches = worsePressure
        twoSwitches[0].pressureEvents = 0
        twoSwitches[0].leverSwitches = ["VICTORY_IDLE_RELEASE_S=30", "VICTORY_WRITTEN_CACHE=1"]
        let switchEvaluation = VXSingleLeverAB.evaluate(baseline: baseline,
                                                        candidate: twoSwitches)
        XCTAssertEqual(switchEvaluation.verdict, .invalid)
        XCTAssertTrue(switchEvaluation.reasons.contains { $0.contains("single environment switch") })

        var mismatchedValue = [worsePressure[0], worsePressure[0]]
        mismatchedValue[0].pressureEvents = 0
        mismatchedValue[1].pressureEvents = 0
        mismatchedValue[1].leverSwitches = ["VICTORY_IDLE_RELEASE_S=45"]
        let valueEvaluation = VXSingleLeverAB.evaluate(baseline: baseline, candidate: mismatchedValue)
        XCTAssertEqual(valueEvaluation.verdict, .invalid)
        XCTAssertTrue(valueEvaluation.reasons.contains { $0.contains("same single environment switch") })
    }

    func testSingleLeverEvaluatorRejectsBundleAndFrameRegression() {
        let baseline = [VXABRun(mode: "checkout", profile: "checkout-default", build: "1",
                                titleID: "gta", frames: 120, p50MS: 100, p95MS: 120,
                                maxMS: 200, medianGPUMS: 10, draws: 100,
                                peakResidentMB: 1_000, pressureEvents: 2,
                                context: evidenceContext)]
        let bundle = [VXABRun(mode: "optimised", profile: "16gb", build: "1", titleID: "gta",
                              frames: 120, p50MS: 99, p95MS: 119, maxMS: 198,
                              medianGPUMS: 10, draws: 100,
                              peakResidentMB: 800, pressureEvents: 0, context: evidenceContext)]
        let bundleEvaluation = VXSingleLeverAB.evaluate(baseline: baseline, candidate: bundle)
        XCTAssertEqual(bundleEvaluation.verdict, .invalid)
        XCTAssertTrue(bundleEvaluation.reasons.contains { $0.contains("exactly one lever") })

        let slower = (0..<3).map { _ -> VXABRun in
            VXABRun(mode: "optimised", profile: "16gb", build: "1", titleID: "gta",
                    frames: 120, p50MS: 110, p95MS: 130, maxMS: 210,
                    medianGPUMS: 10, draws: 100, lever: "idle-release",
                    leverSwitches: ["VICTORY_IDLE_RELEASE_S=30"],
                    peakResidentMB: 900, pressureEvents: 0, context: evidenceContext)
        }
        let regression = VXSingleLeverAB.evaluate(baseline: baseline, candidate: slower)
        XCTAssertEqual(regression.verdict, .invalid)
        XCTAssertTrue(regression.reasons.contains { $0.contains("regressed") })
    }

    func testSelectedLeverProducesExactlyItsSwitchAndForcesCandidateTuning() {
        let state = VXTuningState(selectedLever: .writtenCache)
        let tuning = VXTuning.automatic(memoryGB: 8, state: state)
        XCTAssertEqual(tuning.lever, .writtenCache)
        XCTAssertEqual(tuning.environment["VICTORY_WRITTEN_CACHE"], "1")
        XCTAssertNil(tuning.environment["VICTORY_TEXTURE_HEAP_MB"])
        XCTAssertNil(tuning.environment["VICTORY_SHADER_ARENA_420MIB"])
        XCTAssertTrue(tuning.summary.contains("single lever"))
    }

    func testWarmLogPruningIsBoundedAndLeavesRunLogsAlone() throws {
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("elvora-warm-logs-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let old = folder.appendingPathComponent("warm-old.log")
        let new = folder.appendingPathComponent("warm-new.log")
        let run = folder.appendingPathComponent("run-keep.log")
        for url in [old, new, run] {
            XCTAssertTrue(FileManager.default.createFile(atPath: url.path, contents: Data("x".utf8)))
        }
        let ancient = Date(timeIntervalSince1970: 1)
        try FileManager.default.setAttributes([.modificationDate: ancient], ofItemAtPath: old.path)
        XCTAssertEqual(VXSessionHygiene.pruneWarmLogs(in: folder, now: Date()), 1)
        XCTAssertFalse(FileManager.default.fileExists(atPath: old.path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: new.path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: run.path))
    }

    func testCacheRetentionIsAReportedCeilingNotAnEviction() {
        let over = VXCacheReport(bytes: VXCacheRetention.identityBudgetBytes + 1, files: 3)
        XCTAssertTrue(over.isOverRetentionBudget)
        XCTAssertTrue(over.detail.contains("RETENTION BUDGET EXCEEDED"))
        let under = VXCacheReport(bytes: VXCacheRetention.identityBudgetBytes, files: 3)
        XCTAssertFalse(under.isOverRetentionBudget)
    }

    func testEveryLeverHasAtLeastOneDocumentedSwitch() {
        for lever in VXMemoryLever.allCases {
            let tuning = lever.tuning(state: .none)
            XCTAssertEqual(tuning.lever, lever)
            XCTAssertFalse(tuning.environment.isEmpty, "\(lever.rawValue) applied no switch")
        }
    }
}
