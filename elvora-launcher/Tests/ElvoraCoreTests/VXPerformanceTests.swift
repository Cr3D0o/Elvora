import Foundation
import XCTest
@testable import ElvoraCore

final class VXPerformanceTests: XCTestCase {
    // MARK: Tuning

    func testThe8GBLadderSetsTheDocumentedMemorySwitches() {
        let tuning = VXTuning.automatic(memoryGB: 8)
        XCTAssertEqual(tuning.environment["VICTORY_TEXTURE_HEAP_MB"], "16")
        XCTAssertEqual(tuning.environment["VICTORY_TEXTURE_HEAP_SPARE"], "0")
        XCTAssertEqual(tuning.environment["VICTORY_IDLE_RELEASE_S"], "30")
        XCTAssertEqual(tuning.environment["VICTORY_SHADER_ARENA_420MIB"], "1")
        XCTAssertEqual(tuning.environment["VICTORY_WRITTEN_CACHE"], "1")
        // Rank 5 is opt-in: the default bundle must not turn it on.
        XCTAssertNil(tuning.environment["VICTORY_PIPELINE_AHEAD"])
        XCTAssertNil(tuning.environment["VICTORY_RENDER_SCALE"])
        XCTAssertNil(tuning.environment["VICTORY_LEAVE_OUT"])
        XCTAssertTrue(tuning.summary.contains("16 MB texture heaps"))
        XCTAssertTrue(tuning.summary.contains("30 s idle release"))
    }

    func testPipelineAheadIsOnlyAddedWhenTheUserEnabledIt() {
        let off = VXTuning.automatic(memoryGB: 8, state: VXTuningState(mode: "optimised"))
        XCTAssertNil(off.environment["VICTORY_PIPELINE_AHEAD"])
        XCTAssertFalse(off.pipelineAhead)

        let on = VXTuning.automatic(memoryGB: 8,
                                    state: VXTuningState(mode: "optimised", pipelineAheadEnabled: true))
        XCTAssertEqual(on.environment["VICTORY_PIPELINE_AHEAD"], "1")
        XCTAssertTrue(on.summary.contains("pipelines start when set"))

        // The opt-in is not an 8 GB-only lever: a larger Mac may select the same experiment.
        let larger = VXTuning.automatic(memoryGB: 16,
                                        state: VXTuningState(mode: "optimised", pipelineAheadEnabled: true))
        XCTAssertEqual(larger.environment["VICTORY_PIPELINE_AHEAD"], "1")
    }

    func testALargerMacKeepsItsMeasuredSetAndOnlyAddsWhatWasPersisted() {
        XCTAssertTrue(VXTuning.automatic(memoryGB: 16).environment.isEmpty)
        let state = VXTuningState(renderScale: 0.75, ramLow: 0.2, ramFree: 0.26)
        let tuning = VXTuning.automatic(memoryGB: 16, state: state)
        XCTAssertEqual(tuning.environment, ["VICTORY_RENDER_SCALE": "0.75",
                                            "VICTORY_RAM_LOW": "0.2",
                                            "VICTORY_RAM_FREE": "0.26"])
    }

    func testLowDetailUsesTheMeasuredDrawSetAndARenderScale() {
        let tuning = VXTuning.automatic(memoryGB: 8, lowDetail: true)
        XCTAssertEqual(tuning.environment["VICTORY_LEAVE_OUT"], VXTuning.lowDetailDraws)
        XCTAssertEqual(tuning.environment["VICTORY_RENDER_SCALE"], "0.5")
        XCTAssertEqual(tuning.environment["VICTORY_UPSCALER"], "6")
        XCTAssertTrue(tuning.summary.contains("low-detail draws"))
    }

    func testScaleAndShareTextNeverUseACommaDecimal() {
        XCTAssertEqual(VXTuning.scaleText(0.5), "0.5")
        XCTAssertEqual(VXTuning.scaleText(0.75), "0.75")
        XCTAssertEqual(VXTuning.scaleText(2.0 / 3.0), "0.667")
        XCTAssertEqual(VXTuning.scaleText(1), "1.0")
        let tuning = VXTuning(renderScale: 0.5, ramLow: 0.2, ramFree: 0.26)
        XCTAssertEqual(tuning.environment["VICTORY_RAM_LOW"], "0.2")
        XCTAssertEqual(tuning.environment["VICTORY_RAM_FREE"], "0.26")
    }

    // MARK: Pipeline ahead

    /// A minimal library with the runtime's VPL2 seal, so the gate's integrity check can pass.
    private func sealedLibrary(_ payload: Data) -> Data {
        var hash: UInt64 = 0xcbf2_9ce4_8422_2325
        for byte in payload { hash = (hash ^ UInt64(byte)) &* 0x100_0000_01b3 }
        var data = Data("VPL2".utf8)
        data.append(contentsOf: [0, 0, 0, 0])
        for shift in stride(from: 0, through: 56, by: 8) {
            data.append(UInt8((hash >> UInt64(shift)) & 0xff))
        }
        data.append(payload)
        return data
    }

    private func aheadInputs() throws -> (VXManifest, VXWarmResult, VXCacheReport) {
        let key = String(repeating: "a", count: 32)
        let manifest = try VXManifest(titleID: "TITLE", build: "1", identity: "identity",
                                  mode: "optimised", sourceRunToken: "run", keys: [key])
        let warm = VXWarmResult(manifestFingerprint: manifest.fingerprint,
                                runtimeFingerprint: "runtime",
                                requestedKeys: 1, made: 1, durationSeconds: 1,
                                hostLibraryBytesAfter: 100, succeeded: true, completed: true)
        let report = VXCacheReport(bytes: 100, files: 2, pipelinesBytes: 100,
                                   libraryBytes: 100, prebuilt: true, libraryMapped: true)
        return (manifest, warm, report)
    }

    func testPipelineAheadNeedsEveryPositivePreparedCacheSignal() throws {
        let (manifest, warm, report) = try aheadInputs()
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("ahead-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: root) }
        let pipelines = root.appendingPathComponent("pipelines", isDirectory: true)
        try FileManager.default.createDirectory(at: pipelines, withIntermediateDirectories: true)
        try "tag\n\(manifest.keys[0])\n".write(to: pipelines.appendingPathComponent("prebuilt-pipelines.txt"),
                                                atomically: true, encoding: .utf8)
        try sealedLibrary(Data("library".utf8)).write(to: pipelines.appendingPathComponent("host-pipelines.bin"))
        let enabled = VXPipelineAheadPolicy.decide(requested: true, cacheApplied: true,
                                                   manifest: manifest, warm: warm,
                                                   cacheReport: report, mode: "optimised",
                                                   cacheURL: root)
        XCTAssertTrue(enabled.enabled)
        XCTAssertEqual(enabled.environment["VICTORY_PIPELINE_AHEAD_MAX"], "2048")
        XCTAssertTrue(enabled.environment["VICTORY_PIPELINE_AHEAD_PAUSE_FILE"]?.hasPrefix("Z:") == true)
        XCTAssertEqual(enabled.pauseFile?.lastPathComponent, VXPipelineAheadPolicy.pauseFileName)

        XCTAssertEqual(VXPipelineAheadPolicy.decide(requested: false, cacheApplied: true,
                                                    manifest: manifest, warm: warm,
                                                    cacheReport: report, mode: "optimised",
                                                    cacheURL: root).status, .notRequested)
        XCTAssertFalse(VXPipelineAheadPolicy.decide(requested: true, cacheApplied: false,
                                                    manifest: manifest, warm: warm,
                                                    cacheReport: report, mode: "optimised",
                                                    cacheURL: root).enabled)
        XCTAssertFalse(VXPipelineAheadPolicy.decide(requested: true, cacheApplied: true,
                                                    manifest: nil, warm: warm,
                                                    cacheReport: report, mode: "optimised",
                                                    cacheURL: root).enabled)
        XCTAssertFalse(VXPipelineAheadPolicy.decide(requested: true, cacheApplied: true,
                                                    manifest: manifest, warm: warm,
                                                    cacheReport: report, mode: "checkout",
                                                    cacheURL: root).enabled)
        XCTAssertFalse(VXPipelineAheadPolicy.decide(requested: true, cacheApplied: true,
                                                    manifest: manifest, warm: nil,
                                                    cacheReport: report, mode: "optimised",
                                                    cacheURL: root).enabled)
        var partial = warm
        partial.completed = false
        XCTAssertFalse(VXPipelineAheadPolicy.decide(requested: true, cacheApplied: true,
                                                    manifest: manifest, warm: partial,
                                                    cacheReport: report, mode: "optimised",
                                                    cacheURL: root).enabled)
        var partialPrebuild = report
        partialPrebuild.prebuildPartial = true
        let partialDecision = VXPipelineAheadPolicy.decide(requested: true, cacheApplied: true,
                                                           manifest: manifest, warm: warm,
                                                           cacheReport: partialPrebuild, mode: "optimised",
                                                           cacheURL: root)
        XCTAssertFalse(partialDecision.enabled)
        XCTAssertTrue(partialDecision.reason.contains("partial"), partialDecision.reason)
        var noPrebuild = report
        noPrebuild.prebuilt = false
        XCTAssertFalse(VXPipelineAheadPolicy.decide(requested: true, cacheApplied: true,
                                                    manifest: manifest, warm: warm,
                                                    cacheReport: noPrebuild, mode: "optimised",
                                                    cacheURL: root).enabled)
        var stale = report
        stale.libraryBytes = 0
        XCTAssertFalse(VXPipelineAheadPolicy.decide(requested: true, cacheApplied: true,
                                                    manifest: manifest, warm: warm,
                                                    cacheReport: stale, mode: "optimised",
                                                    cacheURL: root).enabled)
        XCTAssertFalse(VXPipelineAheadPolicy.decide(requested: true, cacheApplied: true,
                                                    manifest: manifest, warm: warm,
                                                    cacheReport: report, mode: "optimised",
                                                    cacheURL: root, libraryMapped: false).enabled)
        XCTAssertFalse(VXPipelineAheadPolicy.decide(requested: true, cacheApplied: true,
                                                    manifest: manifest, warm: warm,
                                                    cacheReport: report, mode: "optimised",
                                                    cacheURL: nil).enabled)
        let empty = FileManager.default.temporaryDirectory.appendingPathComponent("ahead-empty-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: empty) }
        let emptyPipelines = empty.appendingPathComponent("pipelines", isDirectory: true)
        try FileManager.default.createDirectory(at: emptyPipelines, withIntermediateDirectories: true)
        try Data().write(to: emptyPipelines.appendingPathComponent("prebuilt-pipelines.txt"))
        try sealedLibrary(Data("library".utf8)).write(to: emptyPipelines.appendingPathComponent("host-pipelines.bin"))
        XCTAssertFalse(VXPipelineAheadPolicy.decide(requested: true, cacheApplied: true,
                                                    manifest: manifest, warm: warm,
                                                    cacheReport: report, mode: "optimised",
                                                    cacheURL: empty).enabled)
        let unsealed = FileManager.default.temporaryDirectory.appendingPathComponent("ahead-unsealed-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: unsealed) }
        let unsealedPipelines = unsealed.appendingPathComponent("pipelines", isDirectory: true)
        try FileManager.default.createDirectory(at: unsealedPipelines, withIntermediateDirectories: true)
        try "tag\n\(manifest.keys[0])\n".write(to: unsealedPipelines.appendingPathComponent("prebuilt-pipelines.txt"),
                                                atomically: true, encoding: .utf8)
        try Data([1]).write(to: unsealedPipelines.appendingPathComponent("host-pipelines.bin"))
        XCTAssertFalse(VXPipelineAheadPolicy.decide(requested: true, cacheApplied: true,
                                                    manifest: manifest, warm: warm,
                                                    cacheReport: report, mode: "optimised",
                                                    cacheURL: unsealed).enabled)
    }

    func testPipelineAheadPauseFileIsAtomicAndStaysInTheCache() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("ahead-pause-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: root) }
        try VXPipelineAheadPolicy.setPaused(true, cacheURL: root)
        XCTAssertTrue(VXPipelineAheadPolicy.isPaused(cacheURL: root))
        XCTAssertEqual(try Data(contentsOf: VXPipelineAheadPolicy.pauseFile(in: root)).count, 0)
        try VXPipelineAheadPolicy.setPaused(false, cacheURL: root)
        XCTAssertFalse(VXPipelineAheadPolicy.isPaused(cacheURL: root))
        XCTAssertEqual(VXPipelineAheadPolicy.windowsPath(root.appendingPathComponent("cache/ahead.pause")),
                       VXPipelineAheadPolicy.windowsPath(root) + "\\cache\\ahead.pause")
    }

    // MARK: A/B protocol

    private func run(_ mode: String, p50: Double, draws: Int = 4_800,
                     frames: Int = 120, build: String = "1.0.2.1", titleID: String? = nil,
                     duration: Double? = 600,
                     at seconds: TimeInterval = 0) -> VXABRun {
        let samples = (0..<6).map { _ in
            VXFrameSample(frameTimeMS: p50, preparingMS: 1, gpuMS: p50 * 0.6,
                          drawsPerFrame: draws)
        }
        let summary = try! VXFrameLog.summarize(samples, warmupFrames: VXFrameLog.defaultWarmupFrames)
        return VXABRun(mode: mode, profile: mode == "checkout" ? "checkout-default" : "16gb",
                       build: build, titleID: titleID,
                       startedAt: Date(timeIntervalSince1970: 1_800_000_000 + seconds),
                       durationSeconds: duration, frames: frames, rawFrameWindows: frames,
                       p50MS: p50, p95MS: p50 * 1.1,
                       maxMS: p50 * 1.3, medianGPUMS: p50 * 0.6, draws: draws,
                       cacheIdentity: "cache-test",
                       context: VXRunContext(scene: .gameplay, cacheApplied: true,
                                             cache: VXCacheEvidence(state: .warm, bytes: 1, files: 1,
                                                                    capturedAt: Date(timeIntervalSince1970: 1_800_000_000)),
                                             manifest: VXManifestEvidence(fingerprint: "manifest-test",
                                                                         build: build, identity: "cache-test",
                                                                         mode: "test", keys: 1, truncated: false,
                                                                         recordedAt: Date(timeIntervalSince1970: 1_800_000_000)),
                                             frameSummary: summary))
    }

    private func runs(_ mode: String, _ values: [Double], draws: Int = 4_800,
                      build: String = "1.0.2.1", titleID: String? = nil,
                      at start: TimeInterval = 0) -> [VXABRun] {
        values.enumerated().map {
            run(mode, p50: $0.element, draws: draws, build: build, titleID: titleID,
                at: start + Double($0.offset))
        }
    }

    /// The protocol's alternation: A B A B, so no block of one side can stand in for the change.
    private func alternating(_ baseline: [Double], _ candidate: [Double],
                             candidateMode: String = "optimised", candidateDraws: Int = 4_800,
                             build: String = "1.0.2.1", titleID: String? = "gta",
                             at start: TimeInterval = 0) -> [VXABRun] {
        var out: [VXABRun] = []
        for index in 0..<max(baseline.count, candidate.count) {
            if index < baseline.count {
                out.append(run("checkout", p50: baseline[index], build: build, titleID: titleID,
                               at: start + Double(index * 2)))
            }
            if index < candidate.count {
                out.append(run(candidateMode, p50: candidate[index], draws: candidateDraws,
                               build: build, titleID: titleID, at: start + Double(index * 2 + 1)))
            }
        }
        return out
    }

    func testTheProtocolNeedsFiveRunsASide() {
        let evidence = runs("checkout", [330, 332, 334]) + runs("optimised", [290, 292, 294])
        let evaluation = VXABPolicy.evaluate(runs: evidence)
        XCTAssertEqual(evaluation.verdict, .needMoreRuns)
        XCTAssertEqual(evaluation.baselineRuns, 3)
        XCTAssertEqual(evaluation.candidateRuns, 3)
        XCTAssertTrue(evaluation.summary.contains("5 ten-minute runs"))
    }

    func testASeparatedFasterCandidateIsDecided() {
        let evidence = alternating([330, 332, 334, 336, 338], [290, 292, 294, 296, 298])
        let evaluation = VXABPolicy.evaluate(runs: evidence)
        XCTAssertEqual(evaluation.verdict, .candidateFaster)
        XCTAssertLessThan(evaluation.p50DeltaPercent, 0)
        XCTAssertLessThan(evaluation.intervalHighPercent, 0)
        XCTAssertTrue(evaluation.summary.contains("optimised is faster"))
    }

    func testOverlappingSidesAreNoMeasuredDifference() {
        let evidence = alternating([330, 332, 334, 336, 338], [331, 333, 335, 337, 339])
        XCTAssertEqual(VXABPolicy.evaluate(runs: evidence).verdict, .noMeasuredDifference)
    }

    func testAFivePlusFiveBlockIsInvalid() {
        let evidence = runs("checkout", [330, 332, 334, 336, 338])
            + runs("optimised", [290, 292, 294, 296, 298], at: 100)
        let evaluation = VXABPolicy.evaluate(runs: evidence)
        XCTAssertEqual(evaluation.verdict, .invalid)
        XCTAssertTrue(evaluation.reasons.contains { $0.contains("not alternated") })
    }

    func testADrawMismatchInvalidatesTheComparison() {
        let evidence = alternating([330, 332, 334, 336, 338],
                                   [290, 292, 294, 296, 298], candidateDraws: 2_600)
        let evaluation = VXABPolicy.evaluate(runs: evidence)
        XCTAssertEqual(evaluation.verdict, .invalid)
        XCTAssertTrue(evaluation.reasons.contains { $0.contains("draw counts differ") })
    }

    func testTheLowDetailSideGetsTheWiderDrawTolerance() {
        let evidence = alternating([330, 332, 334, 336, 338], [290, 292, 294, 296, 298],
                                   candidateMode: "optimised-lowdetail", candidateDraws: 3_800)
        XCTAssertEqual(VXABPolicy.evaluate(runs: evidence).verdict, .candidateFaster)
    }

    func testARunWithoutAWallClockLengthIsNotEvidence() {
        var evidence = alternating([330, 332, 334, 336, 338], [290, 292, 294, 296, 298])
        evidence[0] = run("checkout", p50: 330, titleID: "gta", duration: nil, at: 0)
        let evaluation = VXABPolicy.evaluate(runs: evidence)
        XCTAssertEqual(evaluation.verdict, .invalid)
        XCTAssertTrue(evaluation.reasons.contains { $0.contains("shorter than 10 minutes") })
    }

    func testAShortWallClockRunIsNotEvidence() {
        var evidence = alternating([330, 332, 334, 336, 338], [290, 292, 294, 296, 298])
        evidence[0] = run("checkout", p50: 330, titleID: "gta", duration: 300, at: 0)
        let evaluation = VXABPolicy.evaluate(runs: evidence)
        XCTAssertEqual(evaluation.verdict, .invalid)
        XCTAssertTrue(evaluation.reasons.contains { $0.contains("shorter than 10 minutes") })
    }

    func testEvidenceFromTwoTitlesIsNeverPooled() {
        let gta = alternating([330, 332, 334, 336, 338], [290, 292, 294, 296, 298],
                              titleID: "gta")
        // The newest title has one candidate run of its own; the older title's five-vs-five
        // evidence must not decide it.
        let other = alternating([300, 302, 304, 306, 308], [270], titleID: "other", at: 1_000)
        let evaluation = VXABPolicy.evaluate(runs: gta + other)
        XCTAssertEqual(evaluation.verdict, .needMoreRuns)
        XCTAssertEqual(evaluation.candidateRuns, 1)
        XCTAssertEqual(evaluation.baselineRuns, 5)
    }

    func testANewBuildStartsANewComparisonAndAShortRunIsInvalid() {
        let base = runs("checkout", [330, 332, 334, 336, 338])
        // The newest run is on a new build, so the older five-vs-four evidence is history: the
        // new build has one candidate run and no baseline of its own.
        let mixed = alternating([330, 332, 334, 336, 338], [290, 292, 294, 296])
            + [run("optimised", p50: 298, build: "1.0.3.0", titleID: "gta", at: 200)]
        let mixedEvaluation = VXABPolicy.evaluate(runs: mixed)
        XCTAssertEqual(mixedEvaluation.verdict, .needMoreRuns)
        XCTAssertEqual(mixedEvaluation.baselineRuns, 0)
        XCTAssertEqual(mixedEvaluation.candidateRuns, 1)

        var short = alternating([330, 332, 334, 336, 338], [290, 292, 294, 296, 298])
        short[0] = run("checkout", p50: 330, frames: 20, titleID: "gta", at: 0)
        let evaluation = VXABPolicy.evaluate(runs: short)
        XCTAssertEqual(evaluation.verdict, .invalid)
        XCTAssertTrue(evaluation.reasons.contains { $0.contains("fewer than 120") })
    }

    func testRawWindowsSatisfyTheProtocolWhenWarmupIsExcludedFromMeasuredWindows() {
        var evidence = alternating([330, 332, 334, 336, 338], [290, 292, 294, 296, 298])
        evidence[0].frames = 115
        evidence[0].rawFrameWindows = 120
        let evaluation = VXABPolicy.evaluate(runs: evidence)
        XCTAssertEqual(evaluation.verdict, .candidateFaster)
        XCTAssertFalse(evaluation.reasons.contains { $0.contains("fewer than 120") })
    }

    func testAnUnrecordedDrawWorkloadCannotProveEquivalentScenes() {
        var evidence = alternating([330, 332, 334, 336, 338], [290, 292, 294, 296, 298])
        for index in evidence.indices { evidence[index].draws = 0 }
        let evaluation = VXABPolicy.evaluate(runs: evidence)
        XCTAssertEqual(evaluation.verdict, .invalid)
        XCTAssertTrue(evaluation.reasons.contains { $0.contains("draw workload was not recorded") })
    }

    func testAFullProfileComparisonRejectsSingleLeverCandidates() {
        var evidence = alternating([330, 332, 334, 336, 338], [290, 292, 294, 296, 298])
        for index in evidence.indices where evidence[index].isCandidate {
            evidence[index].lever = "idle-release"
        }
        let evaluation = VXABPolicy.evaluate(runs: evidence)
        XCTAssertEqual(evaluation.verdict, .invalid)
        XCTAssertTrue(evaluation.reasons.contains { $0.contains("single-lever") })
    }

    func testAnUnknownBuildDoesNotChooseTheComparisonBuild() {
        let evidence = alternating([330, 332, 334, 336, 338], [290, 292, 294, 296, 298])
            + [run("checkout", p50: 300, build: "unknown", titleID: "gta", at: 200)]
        XCTAssertEqual(VXABPolicy.evaluate(runs: evidence).verdict, .candidateFaster)
    }

    func testPipelineAheadCandidatesAreGroupedByObservedStatusNotIntent() {
        let baseline = runs("checkout", [330, 332, 334, 336, 338], at: 0)
        var enabled = runs("optimised", [290, 292, 294], at: 100)
        for index in enabled.indices { enabled[index].pipelineAheadStatus = "enabled" }
        var disabled = runs("optimised", [289, 291, 293], at: 200)
        for index in disabled.indices {
            disabled[index].pipelineAheadStatus = "disabled"
            disabled[index].pipelineAheadRequested = true
        }
        // The newest status is disabled, so the three requested-but-disabled runs are their own
        // set; the older enabled runs must not be pooled into the comparison.
        let evaluation = VXABPolicy.evaluate(runs: baseline + enabled + disabled)
        XCTAssertEqual(evaluation.verdict, .needMoreRuns)
        XCTAssertEqual(evaluation.candidateRuns, 3)
    }

    func testACheckoutRunWithPipelineAheadEnabledIsNotABaseline() {
        var baseline = runs("checkout", [330, 332, 334, 336, 338], at: 0)
        baseline[0].pipelineAheadStatus = "enabled"
        let candidate = runs("optimised", [290, 292, 294, 296, 298], at: 100)
        let evaluation = VXABPolicy.evaluate(runs: baseline + candidate)
        XCTAssertEqual(evaluation.verdict, .invalid)
        XCTAssertTrue(evaluation.reasons.contains { $0.contains("checkout run had pipeline-ahead enabled") })
    }

    func testOnlyTheLatestCandidateModeIsCompared() {
        let evidence = alternating([330, 332, 334, 336, 338], [290, 292, 294, 296])
            + [run("optimised-lowdetail", p50: 298, draws: 2_600, titleID: "gta", at: 200)]
        let evaluation = VXABPolicy.evaluate(runs: evidence)
        XCTAssertEqual(evaluation.verdict, .needMoreRuns)
        XCTAssertEqual(evaluation.candidateRuns, 1)
    }

    func testTheBootstrapIntervalIsReproducible() {
        let first = VXABPolicy.bootstrapInterval([330, 332, 334], [290, 292, 294])
        let second = VXABPolicy.bootstrapInterval([330, 332, 334], [290, 292, 294])
        XCTAssertEqual(first.low, second.low)
        XCTAssertEqual(first.high, second.high)
    }

    // MARK: Governor

    private func samples(frame: Double, gpu: Double, count: Int = 60) -> [VXFrameSample] {
        (0..<count).map { _ in VXFrameSample(frameTimeMS: frame, preparingMS: 5, gpuMS: gpu, drawsPerFrame: 100) }
    }

    func testTheGovernorHoldsWhenTheFrameAlreadyMeets30fps() {
        let decision = VXResolutionGovernor.decide(samples: samples(frame: 30, gpu: 25),
                                                   currentScale: nil, state: .none)
        XCTAssertEqual(decision, .hold("the median is 30.0 ms, at or above 30 fps"))
    }

    func testTheGovernorHoldsWhenTheFrameIsNotGPUBound() {
        let decision = VXResolutionGovernor.decide(samples: samples(frame: 100, gpu: 40),
                                                   currentScale: nil, state: .none)
        if case .hold(let reason) = decision {
            XCTAssertTrue(reason.contains("only 40%"))
        } else {
            XCTFail("expected hold, got \(decision)")
        }
    }

    func testTheGovernorLowersASlowGPUBoundFrame() {
        let decision = VXResolutionGovernor.decide(samples: samples(frame: 100, gpu: 70),
                                                   currentScale: nil, state: .none)
        guard case .lower(let scale, let reason) = decision else {
            return XCTFail("expected a lower scale, got \(decision)")
        }
        XCTAssertEqual(scale, 0.5)
        XCTAssertTrue(reason.contains("GPU-bound"))
    }

    func testTheGovernorDoesNotLowerPastItsFloorOrAfterALock() {
        if case .hold(let reason) = VXResolutionGovernor.decide(samples: samples(frame: 100, gpu: 80),
                                                               currentScale: 0.5, state: .none) {
            XCTAssertTrue(reason.contains("floor"))
        } else {
            XCTFail("expected the floor to hold")
        }
        let locked = VXTuningState(resolutionLocked: true)
        XCTAssertEqual(VXResolutionGovernor.decide(samples: samples(frame: 100, gpu: 80),
                                                   currentScale: nil, state: locked),
                       .locked("a lowered render scale did not improve the measured frame time on this Mac"))
    }

    func testALoweredScaleThatDoesNotImproveIsRevertedAndLocked() {
        var state = VXTuningState(renderScale: 0.5, renderScaleReferenceP50: 100)
        state.settleResolution(p50MS: 98)
        XCTAssertNil(state.renderScale)
        XCTAssertNil(state.renderScaleReferenceP50)
        XCTAssertTrue(state.resolutionLocked)
    }

    func testALoweredScaleThatImprovesIsKeptAndJudgedOnce() {
        var state = VXTuningState(renderScale: 0.5, renderScaleReferenceP50: 100)
        state.settleResolution(p50MS: 90)
        XCTAssertEqual(state.renderScale, 0.5)
        XCTAssertFalse(state.resolutionLocked)
        XCTAssertNil(state.renderScaleReferenceP50)
        // A later hot run cannot undo the measured gain.
        state.settleResolution(p50MS: 130)
        XCTAssertEqual(state.renderScale, 0.5)
        XCTAssertFalse(state.resolutionLocked)
    }

    // MARK: Pressure and ladder

    func testPressureRaisesTheThresholdsAndThenLowersTheBudget() {
        var state = VXTuningState(gpuBudgetMB: 3_072)
        state.recordPressure()
        XCTAssertEqual(state.ramLow, 0.20)
        XCTAssertEqual(state.ramFree, 0.26)
        XCTAssertEqual(state.pressureEvents, 1)
        XCTAssertEqual(state.gpuBudgetMB, 3_072)
        state.recordPressure()
        XCTAssertEqual(state.gpuBudgetMB, 2_560)
        XCTAssertEqual(state.pressureEvents, 2)
    }

    func testRepeatedPressureNeverReachesTheKnownBadBudget() {
        var state = VXTuningState(gpuBudgetMB: 3_072)
        for _ in 0..<6 { state.recordPressure() }
        XCTAssertEqual(state.gpuBudgetMB, 2_560)
        XCTAssertEqual(state.pressureEvents, 6)
        // No stored budget means the plan's own value is used; pressure does not invent one.
        var fresh = VXTuningState()
        fresh.recordPressure()
        fresh.recordPressure()
        XCTAssertNil(fresh.gpuBudgetMB)
    }

    func testPressureSnapsAnOffRungBudgetDownAndStopsAtTheFloor() {
        var high = VXTuningState(gpuBudgetMB: 4_096)
        high.recordPressure()
        high.recordPressure()
        XCTAssertEqual(high.gpuBudgetMB, 3_072)
        var low = VXTuningState(gpuBudgetMB: 2_560)
        for _ in 0..<4 { low.recordPressure() }
        XCTAssertEqual(low.gpuBudgetMB, 2_560)
    }

    func testAnOOMDoesNotRewriteABudgetWhenTheLadderIsOff() {
        let outOfMemory = VXRunSignals(outOfMemory: true, stoppedQueue: false, crashed: false, titleExit: "3")
        var state = VXTuningState(gpuBudgetMB: 3_072)
        state.recordRun(signals: outOfMemory, ladderEnabled: false)
        XCTAssertEqual(state.gpuBudgetMB, 3_072)
        state.recordRun(signals: outOfMemory, ladderEnabled: true)
        XCTAssertEqual(state.gpuBudgetMB, 2_560)
    }

    func testTheLadderSeedsFromTheBudgetTheLaunchUsed() throws {
        let evidence = samples(frame: 100, gpu: 70, count: 120)
        guard let summary = try VXFrameLog.summarize(evidence, warmupFrames: 0) else { return XCTFail("no summary") }
        let run = VXABRun(mode: "optimised", profile: "16gb", build: "1", summary: summary)
        let clean = VXRunSignals(outOfMemory: false, stoppedQueue: false, crashed: false, titleExit: "0")
        var state = VXTuningState(ladderEnabled: true)
        state.recordReport(run, samples: evidence, signals: clean, optimised: true,
                           ceilingProbe: false, plannedBudget: 5_120, ladderRequested: true)
        XCTAssertEqual(state.gpuBudgetMB, 5_120)
    }

    // MARK: Post-run settlement

    func testTheGovernorIsOptInAndRespectsItsWarmup() throws {
        let evidence = samples(frame: 100, gpu: 70, count: 300)
        guard let summary = try VXFrameLog.summarize(evidence, warmupFrames: 0) else { return XCTFail("no summary") }
        let run = VXABRun(mode: "optimised", profile: "16gb", build: "1", summary: summary)
        let clean = VXRunSignals(outOfMemory: false, stoppedQueue: false, crashed: false, titleExit: "0")
        var state = VXTuningState()
        state.recordReport(run, samples: evidence, signals: clean, optimised: true,
                           ceilingProbe: false, plannedBudget: 0, ladderRequested: false)
        XCTAssertNil(state.renderScale, "the governor must not move without the user asking")

        state.resolutionGovernorEnabled = true
        let shortSamples = samples(frame: 100, gpu: 70, count: 100)
        guard let shortSummary = try VXFrameLog.summarize(shortSamples, warmupFrames: 0) else {
            return XCTFail("no short summary")
        }
        let short = VXABRun(mode: "optimised", profile: "16gb", build: "1", summary: shortSummary)
        state.recordReport(short, samples: shortSamples, signals: clean, optimised: true,
                           ceilingProbe: false, plannedBudget: 0, ladderRequested: false)
        XCTAssertNil(state.renderScale, "fewer than two minutes of report lines is not a decision")

        state.recordReport(run, samples: evidence, signals: clean, optimised: true,
                           ceilingProbe: false, plannedBudget: 0, ladderRequested: false)
        XCTAssertEqual(state.renderScale, 0.5)
    }

    func testACeilingProbeIsNotACandidateAndDisarmsAfterItsRun() throws {
        let evidence = samples(frame: 100, gpu: 70, count: 200)
        guard let summary = try VXFrameLog.summarize(evidence, warmupFrames: 0) else { return XCTFail("no summary") }
        let probe = VXABRun(mode: "optimised-ceiling", profile: "16gb", build: "1", summary: summary)
        XCTAssertFalse(probe.isCandidate)
        let clean = VXRunSignals(outOfMemory: false, stoppedQueue: false, crashed: false, titleExit: "0")
        var state = VXTuningState(ceilingProbe: true, resolutionGovernorEnabled: true)
        state.recordReport(probe, samples: evidence, signals: clean, optimised: true,
                           ceilingProbe: true, plannedBudget: 0, ladderRequested: false)
        XCTAssertFalse(state.ceilingProbe)
        XCTAssertNil(state.renderScale, "a black no-draws frame is not a governor measurement")
        XCTAssertTrue(state.runs.isEmpty, "a diagnostic is not A/B evidence")
    }

    func testAFailedProbeStillDisarmsAndANonCleanRunIsNotEvidence() throws {
        let clean = VXRunSignals(outOfMemory: false, stoppedQueue: false, crashed: false, titleExit: "0")
        let oom = VXRunSignals(outOfMemory: true, stoppedQueue: false, crashed: false, titleExit: "3")
        let evidence = samples(frame: 100, gpu: 70, count: 200)
        guard let summary = try VXFrameLog.summarize(evidence, warmupFrames: 0) else { return XCTFail("no summary") }
        let run = VXABRun(mode: "optimised", profile: "16gb", build: "1", titleID: "gta", summary: summary)

        // A probe that produced no frame report at all still turns its switch off.
        var probe = VXTuningState(ladderEnabled: true, ceilingProbe: true)
        probe.recordReport(nil, samples: [], signals: clean, optimised: true,
                           ceilingProbe: true, plannedBudget: 0, ladderRequested: true)
        XCTAssertFalse(probe.ceilingProbe)

        // An out-of-memory run with plenty of frame lines is not one of the five, and it must
        // still step the enabled ladder back.
        var failed = VXTuningState(gpuBudgetMB: 3_072, ladderEnabled: true)
        failed.recordReport(run, samples: evidence, signals: oom, optimised: true,
                            ceilingProbe: false, plannedBudget: 3_072, ladderRequested: true)
        XCTAssertTrue(failed.runs.isEmpty)
        XCTAssertEqual(failed.gpuBudgetMB, 2_560)
    }

    func testTheBudgetLadderAdvancesAfterTwoCleanRunsAndStepsBackOnOOM() {
        var state = VXTuningState(gpuBudgetMB: 2_560)
        let clean = VXRunSignals(outOfMemory: false, stoppedQueue: false, crashed: false, titleExit: "0")
        state.recordRun(signals: clean, ladderEnabled: true)
        XCTAssertEqual(state.gpuBudgetMB, 2_560)
        state.recordRun(signals: clean, ladderEnabled: true)
        XCTAssertEqual(state.gpuBudgetMB, 3_072)
        state.recordRun(signals: VXRunSignals(outOfMemory: true, stoppedQueue: false,
                                             crashed: false, titleExit: "3"),
                        ladderEnabled: true)
        XCTAssertEqual(state.gpuBudgetMB, 2_560)
        XCTAssertEqual(state.cleanRuns, 0)

        // A fresh state has no stored budget; the ladder still starts at the safe 2,560 rung.
        var fresh = VXTuningState()
        fresh.recordRun(signals: clean, ladderEnabled: true)
        fresh.recordRun(signals: clean, ladderEnabled: true)
        XCTAssertEqual(fresh.gpuBudgetMB, 3_072)
    }

    func testTheLadderIsOffUnlessAsked() {
        var state = VXTuningState(gpuBudgetMB: 2_560)
        let clean = VXRunSignals(outOfMemory: false, stoppedQueue: false, crashed: false, titleExit: "0")
        for _ in 0..<4 { state.recordRun(signals: clean, ladderEnabled: false) }
        XCTAssertEqual(state.gpuBudgetMB, 2_560)
    }

    // MARK: State

    func testTheStateRoundTripsAndToleratesAnOlderFile() throws {
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-tuning-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let store = VXTuningStore(folder: folder)
        var state = VXTuningState(gpuBudgetMB: 3_072, renderScale: 0.5,
                                  renderScaleReferenceP50: 98, pressureEvents: 1,
                                  ramLow: 0.2, ramFree: 0.26, lastRunAt: Date(timeIntervalSince1970: 1_800_000_000),
                                  lowDetail: true, ladderEnabled: true, mode: "optimised",
                                  scene: .gameplay, warmupFrames: 12)
        state.record(run("optimised", p50: 290))
        try store.save(state)
        XCTAssertEqual(store.load(), state)

        let old = folder.appendingPathComponent("old.json")
        try Data("{\"cleanRuns\":2}".utf8).write(to: old)
        let decoded = try JSONDecoder().decode(VXTuningState.self, from: Data(contentsOf: old))
        XCTAssertEqual(decoded.cleanRuns, 2)
        XCTAssertTrue(decoded.runs.isEmpty)
        XCTAssertFalse(decoded.resolutionLocked)
        XCTAssertFalse(decoded.ceilingProbe)
        XCTAssertFalse(decoded.resolutionGovernorEnabled)
        XCTAssertNil(decoded.scene)
        XCTAssertEqual(decoded.warmupFrames, VXFrameLog.defaultWarmupFrames)
    }

    func testAStoredBudgetBelowTheFloorIsRaisedWhenRead() throws {
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-floor-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let store = VXTuningStore(folder: folder)
        try store.update { $0.gpuBudgetMB = 2_048 }
        XCTAssertEqual(store.load().gpuBudgetMB, 2_560)
        let decoded = try JSONDecoder().decode(VXTuningState.self,
                                               from: Data("{\"gpuBudgetMB\":2048}".utf8))
        XCTAssertEqual(decoded.gpuBudgetMB, 2_560)
        // The memberwise initializer is just as safe.
        XCTAssertEqual(VXTuningState(gpuBudgetMB: 2_048).gpuBudgetMB, 2_560)
    }

    func testTheVerdictIsScopedToTheTitleAskedFor() {
        let gta = alternating([330, 332, 334, 336, 338], [290, 292, 294, 296, 298],
                              titleID: "gta")
        let other = alternating([300, 302, 304, 306, 308], [270], titleID: "other", at: 1_000)
        let state = VXTuningState(runs: gta + other)
        XCTAssertEqual(state.abEvaluation(titleID: "gta").verdict, .candidateFaster)
        XCTAssertEqual(state.abEvaluation().verdict, .needMoreRuns)
        XCTAssertTrue(state.summary(titleID: "gta").contains("5 checkout / 5 optimised"))
        XCTAssertTrue(state.summary(titleID: "other").contains("5 checkout / 1 optimised"))
    }

    func testResetForgetsEveryPersistedLever() throws {
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-reset-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let store = VXTuningStore(folder: folder)
        try store.update {
            $0.gpuBudgetMB = 3_072
            $0.renderScale = 0.5
            $0.resolutionLocked = true
            $0.pressureEvents = 2
            $0.lowDetail = true
            $0.ladderEnabled = true
            $0.resolutionGovernorEnabled = true
            $0.ceilingProbe = true
        }
        XCTAssertEqual(store.load().renderScale, 0.5)
        store.reset()
        XCTAssertEqual(store.load(), .none)
    }

    func testTheStateKeepsAtMostOneHundredRuns() {
        var state = VXTuningState()
        for index in 0..<120 { state.record(run("checkout", p50: Double(index))) }
        XCTAssertEqual(state.runs.count, 100)
        XCTAssertEqual(state.runs.first?.p50MS, 20)
        XCTAssertEqual(state.runs.last?.p50MS, 119)
    }

    // MARK: Hygiene and storage

    func testOnlyOldLogsArePrunedAndTheNewestAndForeignFilesStay() throws {
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-logs-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let now = Date()
        let day: TimeInterval = 24 * 60 * 60
        for (index, age) in [30.0, 20.0, 10.0].enumerated() {
            let url = folder.appendingPathComponent("run-\(index).log")
            try Data("log".utf8).write(to: url)
            try FileManager.default.setAttributes([.modificationDate: now.addingTimeInterval(-age * day)],
                                                  ofItemAtPath: url.path)
        }
        let other = folder.appendingPathComponent("notes.txt")
        try Data("keep".utf8).write(to: other)
        XCTAssertEqual(VXSessionHygiene.logs(in: folder).count, 3)
        XCTAssertEqual(VXSessionHygiene.pruneLogs(in: folder, now: now), 2)
        let remaining = VXSessionHygiene.logs(in: folder).map(\.lastPathComponent).sorted()
        XCTAssertEqual(remaining, ["run-2.log"])
        XCTAssertTrue(FileManager.default.fileExists(atPath: other.path))
    }

    func testOnlyTheOldestLogIsKeptAndAFreshOneIsNeverPruned() throws {
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-age-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let now = Date()
        let old = folder.appendingPathComponent("run-old.log")
        try Data("old".utf8).write(to: old)
        try FileManager.default.setAttributes([.modificationDate: now.addingTimeInterval(-20 * 24 * 60 * 60)],
                                              ofItemAtPath: old.path)
        let fresh = folder.appendingPathComponent("run-new.log")
        try Data("new".utf8).write(to: fresh)
        try FileManager.default.setAttributes([.modificationDate: now], ofItemAtPath: fresh.path)
        XCTAssertEqual(VXSessionHygiene.expired(VXSessionHygiene.logs(in: folder),
                                                now: now).map(\.lastPathComponent), ["run-old.log"])
    }

    func testStorageNamesALocalVolumeAndItsFreeSpace() throws {
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-storage-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let report = VXStorage.report(dump: folder, cache: folder)
        XCTAssertTrue(report.sameVolume)
        XCTAssertTrue(report.dumpLocal)
        XCTAssertTrue(report.isReady)
        XCTAssertTrue(report.issues.isEmpty)
        XCTAssertTrue(report.freeKnown)
        XCTAssertTrue(report.summary.contains("free"))
    }

    func testAColdAndAWarmCacheAreToldApart() throws {
        let prefix = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-prefix-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: prefix) }
        XCTAssertTrue(VXCache.report(prefix: prefix).isCold)
        let cache = prefix.appendingPathComponent("drive_c/users/me/AppData/Local/victory/cache")
        try FileManager.default.createDirectory(at: cache, withIntermediateDirectories: true)
        try Data(repeating: 1, count: 4_096).write(to: cache.appendingPathComponent("pipeline.bin"))
        let warm = VXCache.report(prefix: prefix)
        XCTAssertFalse(warm.isCold)
        XCTAssertEqual(warm.files, 1)
        XCTAssertGreaterThanOrEqual(warm.bytes, 4_096)
        XCTAssertTrue(warm.summary.contains("shader cache"), warm.summary)
        XCTAssertFalse(warm.reachedLimit)
    }

    func testTheIdentityCacheReportCountsPipelineRecordsAndTheSharedDriver() throws {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-identity-cache-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let cache = root.appendingPathComponent("cache", isDirectory: true)
        let pipelines = cache.appendingPathComponent("pipelines", isDirectory: true)
        try FileManager.default.createDirectory(at: pipelines, withIntermediateDirectories: true)
        try Data(repeating: 1, count: 4_096).write(to: pipelines.appendingPathComponent("host-pipelines.bin"))
        try "a\nb\nc\n".write(to: pipelines.appendingPathComponent("early-pipelines.txt"), atomically: true, encoding: .utf8)
        try "one\ntwo\n".write(to: pipelines.appendingPathComponent("warm-done.txt"), atomically: true, encoding: .utf8)
        try "bad\n".write(to: pipelines.appendingPathComponent("warm-bad.txt"), atomically: true, encoding: .utf8)
        try "tag\n\(String(repeating: "a", count: 32))\n".write(to: pipelines.appendingPathComponent("prebuilt-pipelines.txt"),
                                                         atomically: true, encoding: .utf8)
        let shaders = cache.appendingPathComponent("shaders", isDirectory: true)
        try FileManager.default.createDirectory(at: shaders, withIntermediateDirectories: true)
        try Data(repeating: 3, count: 1_024).write(to: shaders.appendingPathComponent("shader.bin"))
        let driver = root.appendingPathComponent("d3dm/victory.exe", isDirectory: true)
        try FileManager.default.createDirectory(at: driver, withIntermediateDirectories: true)
        try Data(repeating: 2, count: 512).write(to: driver.appendingPathComponent("shaders.cache"))
        try Data(repeating: 4, count: 256).write(to: driver.appendingPathComponent("other.bin"))

        let report = VXCache.report(cache: cache, driver: driver, limit: 100)
        XCTAssertEqual(report.files, 6)
        XCTAssertGreaterThanOrEqual(report.bytes, 5_120)
        XCTAssertGreaterThanOrEqual(report.shadersBytes, 1_024)
        XCTAssertGreaterThanOrEqual(report.pipelinesBytes, 4_096)
        XCTAssertEqual(report.libraryBytes, 4_096)
        XCTAssertEqual(report.earlyCount, 3)
        XCTAssertEqual(report.warmDoneCount, 2)
        XCTAssertEqual(report.warmBadCount, 1)
        XCTAssertTrue(report.prebuilt)
        XCTAssertGreaterThanOrEqual(report.driverBytes ?? 0, 768)
        XCTAssertNotNil(report.driverModified)
        XCTAssertFalse(report.isCold)
        XCTAssertEqual(report.cacheState, .partial)
        XCTAssertTrue(report.detail.contains("D3DMetal"), report.detail)
        XCTAssertTrue(report.detail.contains("records 3 early"), report.detail)
        XCTAssertTrue(report.detail.contains("state partial"), report.detail)
    }

    func testACancelledIdentityCacheReportStopsBeforeWalkingFiles() throws {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-cancelled-cache-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let shaders = root.appendingPathComponent("cache/shaders", isDirectory: true)
        try FileManager.default.createDirectory(at: shaders, withIntermediateDirectories: true)
        try Data(repeating: 1, count: 4_096).write(to: shaders.appendingPathComponent("shader.bin"))
        let cancellation = VXCacheScanCancellation()
        cancellation.cancel()

        let report = VXCache.report(cache: root.appendingPathComponent("cache"),
                                    isCancelled: { cancellation.isCancelled })

        XCTAssertEqual(report.files, 0)
        XCTAssertEqual(report.bytes, 0)
    }

    func testAPartialPrebuildMarkerBlocksACompletePrebuildClaim() throws {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-partial-prebuild-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let cache = root.appendingPathComponent("cache", isDirectory: true)
        let pipelines = cache.appendingPathComponent("pipelines", isDirectory: true)
        try FileManager.default.createDirectory(at: pipelines, withIntermediateDirectories: true)
        try Data(repeating: 1, count: 4_096).write(to: pipelines.appendingPathComponent("host-pipelines.bin"))
        try "tag\n\(String(repeating: "a", count: 32))\n".write(to: pipelines.appendingPathComponent("prebuilt-pipelines.txt"),
                                                         atomically: true, encoding: .utf8)

        let complete = VXCache.report(cache: cache)
        XCTAssertTrue(complete.prebuilt)
        XCTAssertFalse(complete.prebuildPartial)
        XCTAssertNil(try VXPrebuildPartialMarker.fingerprint(cache: cache))

        try VXPrebuildPartialMarker.write(cache: cache, fingerprint: "fingerprint-1")
        XCTAssertEqual(try VXPrebuildPartialMarker.fingerprint(cache: cache), "fingerprint-1")
        let partial = VXCache.report(cache: cache)
        XCTAssertFalse(partial.prebuilt)
        XCTAssertTrue(partial.prebuildPartial)
        XCTAssertEqual(partial.cacheState, .partial)
        XCTAssertTrue(partial.detail.contains("prebuild partial marker present"), partial.detail)

        try VXPrebuildPartialMarker.clear(cache: cache)
        let cleared = VXCache.report(cache: cache)
        XCTAssertTrue(cleared.prebuilt)
        XCTAssertFalse(cleared.prebuildPartial)
    }

    func testTheRunLogNamesWhetherTheHostLibraryWasMapped() throws {
        let log = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-library-\(UUID().uuidString).log")
        defer { try? FileManager.default.removeItem(at: log) }
        try "build 1.0\nhost pipeline library loaded bytes=4096 mapped=true ms=3\n".write(to: log, atomically: true, encoding: .utf8)
        XCTAssertEqual(VXCache.libraryMapped(log: log), true)
        try "host pipeline library rejected; starting an empty one\n".write(to: log, atomically: true, encoding: .utf8)
        XCTAssertEqual(VXCache.libraryMapped(log: log), false)
        try "build 1.0\n".write(to: log, atomically: true, encoding: .utf8)
        XCTAssertNil(VXCache.libraryMapped(log: log))
        XCTAssertNil(VXCache.libraryMapped(log: nil))
    }

    func testCacheReportReadsTheLibraryMappingFromTheLogInOneCall() throws {
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-report-log-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let log = folder.appendingPathComponent("run.log")
        try "build 1.0\nhost pipeline library loaded bytes=4096 mapped=true ms=3\n"
            .write(to: log, atomically: true, encoding: .utf8)
        let report = VXCache.report(cache: folder.appendingPathComponent("cache"), log: log)
        XCTAssertEqual(report.libraryMapped, true)
        XCTAssertTrue(report.isCold)
    }

    func testTheCacheConditionNamesTheRecordedStateWithoutClaimingSpeed() {
        XCTAssertEqual(VXCacheReport(bytes: 0, files: 0).cacheState, .cold)
        XCTAssertEqual(VXCacheReport(bytes: 1, files: 1, pipelinesBytes: 1, earlyCount: 1).cacheState, .recorded)
        XCTAssertEqual(VXCacheReport(bytes: 1, files: 1, pipelinesBytes: 1, warmDoneCount: 1).cacheState, .warm)
        XCTAssertEqual(VXCacheReport(bytes: 1, files: 1, pipelinesBytes: 1, warmBadCount: 1).cacheState, .partial)
        XCTAssertEqual(VXCacheReport(bytes: 1, files: 1).cacheState, .stale)
    }

    func testAMissingIdentityCacheIsColdAndDoesNotCreateIt() {
        let cache = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-missing-cache-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: cache) }
        let report = VXCache.report(cache: cache)
        XCTAssertTrue(report.isCold)
        XCTAssertEqual(report.cacheState, .cold)
        XCTAssertEqual(report.files, 0)
        XCTAssertFalse(FileManager.default.fileExists(atPath: cache.path))
        XCTAssertTrue(report.detail.contains("not found"), report.detail)
    }

    // MARK: Incremental tail

    func testTheTailReadsOnlyNewBytesAndKeepsTheBuildMarker() throws {
        let log = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-tail-\(UUID().uuidString).log")
        defer { try? FileManager.default.removeItem(at: log) }
        try "build          Series 1.0.2.1\nconsole        series-s\n".write(to: log, atomically: true, encoding: .utf8)
        var tail = VXLogTail()
        let first = tail.poll(log)
        XCTAssertEqual(first, ["build          Series 1.0.2.1", "console        series-s"])
        XCTAssertTrue(tail.head.contains("build"))

        let handle = try FileHandle(forWritingTo: log)
        try handle.seekToEnd()
        try handle.write(contentsOf: Data("frame 1\n".utf8))
        try handle.close()
        XCTAssertEqual(tail.poll(log), ["frame 1"])

        // A partial line waits for its newline instead of being shown as a line.
        let partial = try FileHandle(forWritingTo: log)
        try partial.seekToEnd()
        try partial.write(contentsOf: Data("half".utf8))
        try partial.close()
        XCTAssertEqual(tail.poll(log), [])
        let rest = try FileHandle(forWritingTo: log)
        try rest.seekToEnd()
        try rest.write(contentsOf: Data("-line\n".utf8))
        try rest.close()
        XCTAssertEqual(tail.poll(log), ["half-line"])
    }

    func testTheTailLatchesThePlayerRequestEvenAfterItScrollsOut() throws {
        let log = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-user-\(UUID().uuidString).log")
        defer { try? FileManager.default.removeItem(at: log) }
        try "build          Series 1.0.2.1\n".write(to: log, atomically: true, encoding: .utf8)
        var tail = VXLogTail(lineLimit: 40)
        _ = tail.poll(log)
        XCTAssertFalse(tail.sawUserRequest)
        for line in ["2026 INFO victory_hle::modules::xuser: XUserAddAsync: the offline local user options=1"]
            + (1...100).map({ "noise \($0)" }) {
            let handle = try FileHandle(forWritingTo: log)
            try handle.seekToEnd()
            try handle.write(contentsOf: Data((line + "\n").utf8))
            try handle.close()
            _ = tail.poll(log)
        }
        XCTAssertFalse(tail.tail.contains { $0.contains("XUserAddAsync") })
        XCTAssertTrue(tail.sawUserRequest)
    }

    func testTheTailFindsARequestInTheMiddleOfALongExistingLog() throws {
        let log = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-middle-\(UUID().uuidString).log")
        defer { try? FileManager.default.removeItem(at: log) }
        var text = String(repeating: "head\n", count: 30_000)
        text += "2026 INFO victory_hle::modules::xuser: XUserAddAsync: the offline local user options=1\n"
        text += String(repeating: "tail\n", count: 70_000)
        try text.write(to: log, atomically: true, encoding: .utf8)
        var tail = VXLogTail(lineLimit: 40)
        _ = tail.poll(log)
        XCTAssertTrue(tail.sawUserRequest)
    }

    func testATruncatedLogResetsTheTail() throws {
        let log = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-truncate-\(UUID().uuidString).log")
        defer { try? FileManager.default.removeItem(at: log) }
        try "build old\none\ntwo\nthree\n".write(to: log, atomically: true, encoding: .utf8)
        var tail = VXLogTail()
        _ = tail.poll(log)
        try "new\n".write(to: log, atomically: true, encoding: .utf8)
        XCTAssertEqual(tail.poll(log), ["new"])
        XCTAssertTrue(tail.head.contains("new"))
    }

    func testTheStatusReadsAMemoizedHeadAndTail() throws {
        let status = try VXPlay.status(head: "build          Series 1.0.2.1\nconsole        series-s\n",
                                        tail: ["frame 1", "title exited with 0"])
        XCTAssertEqual(status.build, "Series 1.0.2.1")
        XCTAssertEqual(status.console, "series-s")
        XCTAssertEqual(status.titleExit, "0")
        XCTAssertEqual(status.tail, ["frame 1", "title exited with 0"])
    }

    func testTheSignalsRecogniseAnOutOfMemoryStop() throws {
        let oom = try VXRunSignals(logText: "kIOGPUCommandBufferCallbackErrorOutOfMemory",
                                  titleExit: "3")
        XCTAssertTrue(oom.outOfMemory)
        XCTAssertFalse(oom.isClean)
        let clean = try VXRunSignals(logText: "frame 1", titleExit: "0")
        XCTAssertTrue(clean.isClean)
        XCTAssertFalse(clean.outOfMemory)
    }

    func testTheSignalsSeparateAGPUQueueStopFromATitleAllocationFailure() throws {
        let stopped = try VXRunSignals(logText: "VIctory: host GPU failure: the host queue stopped running work",
                                       titleExit: nil)
        XCTAssertTrue(stopped.stoppedQueue)
        XCTAssertFalse(stopped.outOfMemory)
        XCTAssertFalse(stopped.isClean)
        let oomStatus = try VXPlay.status(head: "MTL4CommandQueueErrorDomain Code=3 Insufficient Memory", tail: [])
        XCTAssertEqual(oomStatus.gpuFailure, .outOfMemory)
        let allocatorStatus = try VXPlay.status(head: "the title's allocator reported out of memory", tail: [])
        XCTAssertNil(allocatorStatus.gpuFailure)
        XCTAssertFalse(VXRunSignals(outOfMemory: false, stoppedQueue: false, crashed: false,
                                    titleExit: "0", logUnreadable: true).isClean)
    }
}
