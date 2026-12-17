@testable import ElvoraCore
import XCTest

final class PerformanceLabTests: XCTestCase {
    private func sample(_ frame: Double, gpu: Double = 8, memory: Double = 2_000) -> PerformanceSample {
        PerformanceSample(frameTimeMS: frame, cpuMS: 5, gpuMS: gpu, cpuPercent: 40,
                          residentMB: memory, swapMB: 0, diskReadMB: 1, shaderCompileMS: 0,
                          framesDelivered: 1, cacheHits: 9, cacheMisses: 1)
    }

    private func run(frame: Double, profile: String = "vx", source: PerformanceSource = .realGTAVI,
                     scene: String = "same", samples: Int = 120, warmup: Double = 0,
                     atSeconds: Double = 0) -> PerformanceRun {
        PerformanceRun(fingerprint: PerformanceFingerprint(
            engine: .vx, titleID: "PPSA00001", gameBuild: "1.0", scene: scene,
            input: "menu", machine: "Mac14,2", os: "macOS 14"),
            profile: profile, source: source, warmupSeconds: warmup,
            samples: (0..<samples).map { _ in
                PerformanceSample(atSeconds: atSeconds, frameTimeMS: frame, cpuMS: 5, gpuMS: 8,
                                  cpuPercent: 40, residentMB: 2_000, diskReadMB: 1,
                                  framesDelivered: 1, cacheHits: 9, cacheMisses: 1)
            },
            provenance: PerformanceProvenance(captureID: "test-\(UUID().uuidString)", engine: .vx,
                                               method: "fixture", sampleIntervalSeconds: 1,
                                               frameMetricsAvailable: true))
    }

    private func runs(frame: Double, profile: String = "vx", source: PerformanceSource = .realGTAVI,
                      scene: String = "same", samples: Int = 120) -> [PerformanceRun] {
        (0..<PerformanceLab.minimumComparableRuns).map { _ in
            run(frame: frame, profile: profile, source: source, scene: scene, samples: samples)
        }
    }

    func testTheCatalogueNamesEveryTechniqueWithoutDuplicates() {
        XCTAssertEqual(PerformanceLab.techniques.count, 50)
        XCTAssertEqual(Set(PerformanceLab.techniques).count, 50)
        XCTAssertEqual(Set(PerformanceLab.techniques.map(\.category)), Set(PerformanceCategory.allCases))
        XCTAssertEqual(PerformanceTechnique.framePacing.gate, .modelled)
        XCTAssertEqual(PerformanceTechnique.cpuToGPU.gate, .blockedNoFramePath)
        XCTAssertEqual(PerformanceTechnique.beforeAfter.gate, .needsRealRun)
    }

    func testAmdahlClampsAndReachesTheExpectedBounds() {
        let model = AmdahlModel(serialFraction: 0.25)
        XCTAssertEqual(model.maximumSpeedup, 4, accuracy: 0.0001)
        XCTAssertEqual(model.speedup(parallelWidth: 4), 1 / (0.25 + 0.75 / 4), accuracy: 0.0001)
        XCTAssertEqual(AmdahlModel(serialFraction: 1).maximumSpeedup, 1)
        XCTAssertEqual(AmdahlModel(serialFraction: -1).serialFraction, 0)
        XCTAssertEqual(AmdahlModel(serialFraction: 2).serialFraction, 1)
    }

    func testComplexityAndWorkloadModelsExposeTheirAssumptions() {
        let quadratic = ComplexityModel(baseOperations: 2, growth: .quadratic)
        XCTAssertEqual(quadratic.operations(at: 3), 18, accuracy: 0.0001)
        XCTAssertEqual(quadratic.workRatio(from: 1, to: 2), 4, accuracy: 0.0001)
        let workload = WorkloadModel(cpuMS: 8, gpuMS: 12, memoryMB: 4_000)
        XCTAssertEqual(workload.serialMS, 20, accuracy: 0.0001)
        XCTAssertEqual(workload.overlapUpperBoundMS, 12, accuracy: 0.0001)
        XCTAssertEqual(workload.limiter, "GPU")
        XCTAssertTrue(workload.fits(availableMB: 5_000))
        XCTAssertFalse(workload.fits(availableMB: 3_999))
    }

    func testCostModelRefusesToCallAZeroSavingAWin() {
        let model = CostModel(baselineMS: 100, optimisedMS: 90, oneTimeCostMS: 50)
        XCTAssertEqual(model.perRunSavingMS, 10)
        XCTAssertEqual(try XCTUnwrap(model.breakEvenRuns), 5)
        XCTAssertEqual(model.netSavingMS(runs: 5), 0)
        XCTAssertEqual(model.netSavingMS(runs: 6), 10)
        XCTAssertNil(CostModel(baselineMS: 10, optimisedMS: 20, oneTimeCostMS: 1).breakEvenRuns)
    }

    func testDependencyGraphFindsTheCriticalPathAndWidth() throws {
        let graph = DependencyGraph(
            nodes: [.init(id: "load", cost: 3), .init(id: "decode", cost: 5),
                    .init(id: "upload", cost: 2), .init(id: "draw", cost: 4)],
            prerequisites: ["decode": ["load"], "upload": ["load"], "draw": ["decode", "upload"]])
        XCTAssertEqual(try graph.topologicalOrder(), ["load", "decode", "upload", "draw"])
        XCTAssertEqual(try graph.criticalPath(), .init(nodes: ["load", "decode", "draw"], cost: 12))
        XCTAssertEqual(try graph.maximumReadyWidth(), 2)
        let cycle = DependencyGraph(nodes: [.init(id: "a", cost: 1), .init(id: "b", cost: 1)],
                                    prerequisites: ["a": ["b"], "b": ["a"]])
        XCTAssertThrowsError(try cycle.criticalPath()) { error in
            XCTAssertEqual(error as? DependencyGraph.GraphError, .cycle("a"))
        }
    }

    func testFramePacingReportsJitterAndLatency() {
        let pacing = FramePacingModel(intervalsMS: [16, 16, 16, 32])
        XCTAssertEqual(pacing.meanMS, 20, accuracy: 0.0001)
        XCTAssertEqual(pacing.p99MS, 32, accuracy: 0.0001)
        XCTAssertGreaterThan(pacing.jitterMS, 0)
        XCTAssertEqual(pacing.estimatedLatencyMS, 40, accuracy: 0.0001)
        XCTAssertFalse(pacing.isStable)
        XCTAssertTrue(FramePacingModel(intervalsMS: Array(repeating: 16, count: 20)).isStable)
    }

    func testMemoryCacheAndVisibilityModelsAreBounded() {
        let memory = MemoryBudgetModel(physicalMB: 8_192, reservedMB: 2_048, gpuBudgetMB: 1_024)
        XCTAssertEqual(memory.availableForWorkingSetMB, 5_120)
        XCTAssertTrue(memory.fits(workingSetMB: 5_120))
        XCTAssertFalse(memory.fits(workingSetMB: 5_121))

        let cache = CacheModel(hits: 9, misses: 1)
        XCTAssertEqual(cache.hitRate, 0.9, accuracy: 0.0001)
        XCTAssertEqual(cache.effectiveLatencyMS(hitMS: 2, missMS: 20), 3.8, accuracy: 0.0001)

        XCTAssertEqual(VisibilityModel.priority(visible: false, distance: 1, screenArea: 10, maximumDistance: 100), 0)
        XCTAssertGreaterThan(VisibilityModel.priority(visible: true, distance: 10, screenArea: 10, maximumDistance: 100),
                             VisibilityModel.priority(visible: true, distance: 80, screenArea: 10, maximumDistance: 100))
        XCTAssertTrue(VisibilityModel.shouldStream(visible: true, distance: 10, screenArea: 10, maximumDistance: 100, budget: 1))
    }

    func testSummaryUsesPercentilesAndOnePercentLow() throws {
        let summary = try XCTUnwrap(PerformanceSummary(samples: [
            sample(10), sample(10), sample(10), sample(10), sample(100),
        ]))
        XCTAssertEqual(summary.sampleCount, 5)
        XCTAssertEqual(summary.p50FrameMS, 10)
        XCTAssertEqual(summary.p99FrameMS, 100)
        XCTAssertEqual(summary.meanFrameMS, 28)
        XCTAssertEqual(summary.onePercentLowFPS, 10, accuracy: 0.0001)
        XCTAssertEqual(summary.cacheHitRate, 0.9, accuracy: 0.0001)
    }

    func testComparisonNeedsRealComparableRuns() throws {
        let before = runs(frame: 20, profile: "checkout")
        let after = runs(frame: 18)
        let comparison = try XCTUnwrap(PerformanceLab.compare(before: before, after: after))
        XCTAssertEqual(comparison.verdict, .improvement)
        XCTAssertEqual(comparison.frameTimeDeltaPercent, -10, accuracy: 0.0001)
        XCTAssertTrue(comparison.isClaimable)
        XCTAssertEqual(comparison.beforeRuns, 3)
        XCTAssertEqual(comparison.afterRuns, 3)

        let synthetic = try XCTUnwrap(PerformanceLab.compare(
            before: runs(frame: 20, profile: "checkout", source: .synthetic), after: after))
        XCTAssertEqual(synthetic.verdict, .inconclusive)
        XCTAssertTrue(synthetic.reasons.contains("not a real GTA VI run"))

        let differentScene = try XCTUnwrap(PerformanceLab.compare(
            before: before, after: runs(frame: 18, scene: "other")))
        XCTAssertEqual(differentScene.verdict, .inconclusive)
        XCTAssertTrue(differentScene.reasons.contains("fingerprint differs"))

        let sameProfile = try XCTUnwrap(PerformanceLab.compare(
            before: runs(frame: 20), after: runs(frame: 18, profile: "vx")))
        XCTAssertEqual(sameProfile.verdict, .inconclusive)
        XCTAssertTrue(sameProfile.reasons.contains("same profile on both sides"))

        let single = try XCTUnwrap(PerformanceLab.compare(
            before: [run(frame: 20, profile: "checkout")], after: after))
        XCTAssertEqual(single.verdict, .inconclusive)
        XCTAssertTrue(single.reasons.contains("fewer than 3 runs per profile"))

        let unproven = PerformanceRun(fingerprint: try XCTUnwrap(before.first?.fingerprint),
                                      profile: "checkout", source: .realGTAVI,
                                      samples: Array(repeating: sample(20), count: 120))
        let missing = try XCTUnwrap(PerformanceLab.compare(
            before: [unproven, unproven, unproven], after: after))
        XCTAssertEqual(missing.verdict, .inconclusive)
        XCTAssertTrue(missing.reasons.contains("missing Elvora capture provenance"))
    }

    func testComparisonCanBeGivenASmallerMinimumForFixtures() throws {
        let before = runs(frame: 20, profile: "checkout", samples: 3)
        let after = runs(frame: 18, samples: 3)
        let comparison = try XCTUnwrap(PerformanceLab.compare(before: before, after: after, minimumSamples: 3))
        XCTAssertEqual(comparison.verdict, .improvement)
    }

    func testWarmupSamplesAreExcludedFromTheSummary() throws {
        let samples = [PerformanceSample(atSeconds: 0, frameTimeMS: 100),
                       PerformanceSample(atSeconds: 1, frameTimeMS: 20),
                       PerformanceSample(atSeconds: 2, frameTimeMS: 20)]
        let run = PerformanceRun(fingerprint: PerformanceFingerprint(
            engine: .vx, titleID: "PPSA00001", gameBuild: "1.0", scene: "same", input: "menu",
            machine: "Mac14,2", os: "macOS 14"), profile: "vx", source: .realGTAVI,
            warmupSeconds: 1, samples: samples)
        let summary = try XCTUnwrap(run.summary)
        XCTAssertEqual(summary.sampleCount, 2)
        XCTAssertEqual(summary.meanFrameMS, 20, accuracy: 0.0001)
    }

    func testStoreRoundTripsAndIgnoresCorruptFiles() throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent("elvora-perf-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: folder) }
        let store = PerformanceStore(folder: folder)
        let original = run(frame: 20)
        try store.save(original)
        let loaded = try store.load()
        XCTAssertEqual(loaded.count, 1)
        XCTAssertEqual(loaded.first?.id, original.id)
        XCTAssertEqual(loaded.first?.fingerprint, original.fingerprint)
        XCTAssertEqual(loaded.first?.profile, original.profile)
        XCTAssertEqual(loaded.first?.source, original.source)
        XCTAssertEqual(loaded.first?.samples, original.samples)
        try Data("not json".utf8).write(to: folder.appendingPathComponent("broken.json"))
        XCTAssertEqual(try store.load().count, 1)
        XCTAssertEqual(try store.load().first?.id, original.id)
    }

    func testImportCopiesAGeneratedRunIntoTheStore() throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent("elvora-import-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: folder) }
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let exported = folder.appendingPathComponent("exported.json")
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .secondsSince1970
        try encoder.encode(run(frame: 20)).write(to: exported)
        let store = PerformanceStore(folder: folder.appendingPathComponent("store"))
        let imported = try store.importRun(from: exported)
        XCTAssertEqual(try store.load().map(\.id), [imported.id])
    }

    func testPartialCaptureIsRecordedButCannotBecomeAFrameClaim() throws {
        let provenance = PerformanceProvenance(captureID: "run-token", engine: .vx, method: "ps",
                                                sampleIntervalSeconds: 2,
                                                frameMetricsAvailable: false)
        var capture = PerformanceCapture(fingerprint: PerformanceFingerprint(
            engine: .vx, titleID: "XBOX", gameBuild: "1.0", scene: "live", input: "launcher",
            machine: "Mac14,2", os: "macOS 14"), profile: "checkout-default",
            source: .realGTAVI, provenance: provenance)
        capture.record(atSeconds: 2, cpuPercent: 50, residentMB: 2_000)
        let run = capture.makeRun(notes: "host only")
        XCTAssertEqual(run.samples.count, 1)
        XCTAssertNil(run.summary)
        XCTAssertNil(PerformanceLab.compare(before: [run], after: [run]),
                     "a capture with no frame time cannot produce a frame comparison")
        XCTAssertEqual(run.provenance?.frameMetricsAvailable, false)
    }

    func testLaunchLedgerMintsAndChecksTokens() throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent("elvora-ledger-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: folder) }
        let ledger = PerformanceLaunchLedger(folder: folder)
        try ledger.record(captureID: "token-1", engine: .vx)
        XCTAssertTrue(ledger.contains("token-1"))
        XCTAssertFalse(ledger.contains("token-2"))
        XCTAssertEqual(ledger.entries().first?.engine, .vx)
    }

    func testARealCaptureWithoutALedgerTokenIsUnverified() throws {
        let before = runs(frame: 20, profile: "checkout")
        var after = runs(frame: 18)
        for index in after.indices {
            after[index].provenance?.method = "vx-process-tree-ps"
            after[index].provenance?.captureID = "not-minted-\(UUID().uuidString)"
        }
        let comparison = try XCTUnwrap(PerformanceLab.compare(before: before, after: after))
        XCTAssertEqual(comparison.verdict, .inconclusive)
        XCTAssertTrue(comparison.reasons.contains("unverified Elvora capture token"))
    }

    private let measuredFrameLine = "2026-12-05T14:37:43.714057Z  INFO victory_gpu::host: 30.0 fps, 33.4 ms/frame (0.8 preparing: copies 0.3 ms 1.6 MB, textures 0.0 ms 0.0 MB; 7.7 on the GPU; 0.0 copying back 0.0 MB), 11 draws/frame, dropped 0 without a host pipeline"

    func testAVXFrameLineParsesEveryMeasuredField() throws {
        let sample = try XCTUnwrap(try VXFrameSample.parse(measuredFrameLine))
        XCTAssertEqual(sample.frameTimeMS, 33.4)
        XCTAssertEqual(sample.preparingMS, 0.8)
        XCTAssertEqual(sample.gpuMS, 7.7)
        XCTAssertEqual(sample.drawsPerFrame, 11)
        XCTAssertEqual(sample.droppedPerFrame, 0)
        XCTAssertEqual(sample.copiesMBPerFrame, 1.6)
        XCTAssertEqual(sample.texturesMBPerFrame, 0.0)
        XCTAssertEqual(sample.copiesBackMBPerFrame, 0.0)
    }

    func testALogWithoutAFrameReportYieldsNoSamples() throws {
        let text = "image: game.exe\nmetal: Apple M3\ntls: 1 callback(s) installed\n"
        XCTAssertTrue(try VXFrameLog.samples(in: text).isEmpty)
        XCTAssertNil(try VXFrameLog.summarize(try VXFrameLog.samples(in: text), warmupFrames: 0))
    }

    func testVXFrameSummaryUsesNearestRankPercentilesAndDropsWarmup() throws {
        let samples = zip([10.0, 20.0, 30.0, 40.0], [7, 9, 11, 13]).map { frame, draws in
            VXFrameSample(frameTimeMS: frame, preparingMS: 1, gpuMS: 4, drawsPerFrame: draws)
        }
        let summary = try XCTUnwrap(try VXFrameLog.summarize(samples, warmupFrames: 0))
        XCTAssertEqual(summary.frames, 4)
        XCTAssertEqual(summary.medianFrameTimeMS, 20)
        XCTAssertEqual(summary.p95FrameTimeMS, 40)
        XCTAssertEqual(summary.maxFrameTimeMS, 40)
        XCTAssertEqual(summary.medianPreparingMS, 1)
        XCTAssertEqual(summary.medianGPUMS, 4)
        XCTAssertEqual(summary.medianDrawsPerFrame, 9)
        XCTAssertEqual(summary.medianFPS, 50)

        let warmed = try XCTUnwrap(try VXFrameLog.summarize(samples, warmupFrames: 3))
        XCTAssertEqual(warmed.frames, 1)
        XCTAssertEqual(warmed.skippedWarmupFrames, 3)
        XCTAssertEqual(warmed.medianFrameTimeMS, 40)
        XCTAssertEqual(warmed.medianDrawsPerFrame, 13)
        XCTAssertNil(try VXFrameLog.summarize(samples, warmupFrames: 4))
    }

    func testAShortLogIsNotALogWithoutFrames() throws {
        let short = "INFO victory_gpu::host: 30.0 fps, 33.3 ms/frame (0.8 preparing: copies 0.0 ms 0.0 MB; 7.9 on the GPU; 0.0 copying back 0.0 MB), 11 draws/frame"
        let samples = try VXFrameLog.samples(in: short)
        XCTAssertEqual(samples.count, 1)
        XCTAssertNil(try VXFrameLog.summarize(samples, warmupFrames: 5))
        XCTAssertEqual(refusal(of: short, warmup: 5),
                       .nothingMeasurableAfterWarmup(path: "run.log", lines: 1, warmup: 5))
        let summary = try XCTUnwrap(try VXFrameLog.summarize(samples, warmupFrames: 0))
        XCTAssertEqual(summary.frames, 1)
        XCTAssertEqual(summary.medianFrameTimeMS, 33.3)
    }

    func testAFrameWithoutAPositiveTimeIsNotCounted() throws {
        let samples = [VXFrameSample(frameTimeMS: 0, preparingMS: 0, gpuMS: 0, drawsPerFrame: 0),
                       VXFrameSample(frameTimeMS: 33.3, preparingMS: 1, gpuMS: 8, drawsPerFrame: 11)]
        let summary = try XCTUnwrap(try VXFrameLog.summarize(samples, warmupFrames: 0))
        XCTAssertEqual(summary.frames, 1)
        XCTAssertEqual(summary.medianFrameTimeMS, 33.3)
        XCTAssertEqual(summary.unmeasurableFrames, 1)
    }

    private func refusal(of text: String, warmup: Int = 0) -> VXFrameLogError? {
        do {
            _ = try VXFrameLog.summary(in: text, path: "run.log", warmupFrames: warmup)
            return nil
        } catch let error as VXFrameLogError {
            return error
        } catch {
            return nil
        }
    }

    func testALogWithoutFrameLinesIsRefusedWithItsPath() {
        let error = refusal(of: "image: game.exe\nmetal: Apple M3\ntls: 1 callback(s) installed\n")
        XCTAssertEqual(error, .noFrames(path: "run.log"))
        XCTAssertEqual(error?.isNotFound, false)
        XCTAssertEqual(error?.message.contains("this log has none"), true)
    }

    func testALogWithOnlyMalformedFrameLinesReportsTheirCount() {
        let malformed = "INFO victory_gpu::host: 30.0 fps, not-a-frame-time ms/frame, 11 draws/frame"
        XCTAssertEqual(refusal(of: malformed),
                       .malformedOnly(path: "run.log", unparsed: 1))
        XCTAssertTrue(refusal(of: malformed)?.message.contains("lost a required field") == true)
    }

    func testALogWhoseOnlyFramesHaveNoPositiveTimeIsRefusedWithItsLineCount() {
        let zero = "INFO victory_gpu::host: 0.0 fps, 0.0 ms/frame (0.0 preparing: copies 0.0 ms 0.0 MB; 0.0 on the GPU; 0.0 copying back 0.0 MB), 0 draws/frame"
        XCTAssertEqual(refusal(of: zero + "\n" + zero),
                       .noPositiveFrameTime(path: "run.log", lines: 2))
        XCTAssertEqual(refusal(of: zero)?.message.contains("none with a positive frame time"), true)
    }

    func testALogThatTheWarmupEmptiesNamesTheWarmupOption() {
        let one = "INFO victory_gpu::host: 30.0 fps, 33.3 ms/frame (0.8 preparing: copies 0.0 ms 0.0 MB; 7.9 on the GPU; 0.0 copying back 0.0 MB), 11 draws/frame"
        let error = refusal(of: one, warmup: 5)
        XCTAssertEqual(error, .nothingMeasurableAfterWarmup(path: "run.log", lines: 1, warmup: 5))
        XCTAssertEqual(error?.message.contains("--warmup 0"), true)
    }

    func testAMissingLogIsReportedAsNotFound() {
        let path = NSTemporaryDirectory() + "elvora-missing-\(UUID().uuidString).log"
        do {
            _ = try VXFrameLog.read(path: path)
            XCTFail("a missing log must not summarise")
        } catch let error as VXFrameLogError {
            XCTAssertEqual(error, .notFound(path: path))
            XCTAssertTrue(error.isNotFound)
            XCTAssertEqual(error.message, "VORTEX log not found: \(path)")
        } catch {
            XCTFail("unexpected error: \(error)")
        }
    }

    func testReadSummarisesARealLogFile() throws {
        let path = NSTemporaryDirectory() + "elvora-log-\(UUID().uuidString).log"
        try (measuredFrameLine + "\n" + measuredFrameLine + "\n").write(toFile: path, atomically: true, encoding: .utf8)
        defer { try? FileManager.default.removeItem(atPath: path) }
        let summary = try VXFrameLog.read(path: path, warmupFrames: 0)
        XCTAssertEqual(summary.frames, 2)
        XCTAssertEqual(summary.medianFrameTimeMS, 33.4)
    }

    func testALogThatIsNotUTF8IsNotReportedAsMissing() throws {
        let path = NSTemporaryDirectory() + "elvora-binary-\(UUID().uuidString).log"
        try Data([0xff, 0xfe, 0x00, 0x01]).write(to: URL(fileURLWithPath: path))
        defer { try? FileManager.default.removeItem(atPath: path) }
        do {
            _ = try VXFrameLog.read(path: path)
            XCTFail("a binary file must not summarise")
        } catch let error as VXFrameLogError {
            XCTAssertEqual(error, .unreadable(path: path))
            XCTAssertFalse(error.isNotFound)
            XCTAssertEqual(error.message.contains("could not be read as UTF-8"), true)
        } catch {
            XCTFail("unexpected error: \(error)")
        }
    }

    func testUnmeasurableFramesAreCountedAndNamed() throws {
        let samples = [VXFrameSample(frameTimeMS: 33.3, preparingMS: 1, gpuMS: 8, drawsPerFrame: 11),
                       VXFrameSample(frameTimeMS: 0, preparingMS: 0, gpuMS: 0, drawsPerFrame: 0),
                       VXFrameSample(frameTimeMS: 33.5, preparingMS: 1, gpuMS: 8, drawsPerFrame: 11)]
        let summary = try XCTUnwrap(try VXFrameLog.summarize(samples, warmupFrames: 0))
        XCTAssertEqual(summary.frames, 2)
        XCTAssertEqual(summary.unmeasurableFrames, 1)
        XCTAssertEqual(summary.fields["unmeasurable_frames"] as? Int, 1)
        XCTAssertEqual(summary.report.contains("1 unmeasurable left out"), true)
    }

    func testTheReportAndFieldsCarryTheSameNumbers() throws {
        let samples = zip([10.0, 20.0, 30.0, 40.0], [7, 9, 11, 13]).map { frame, draws in
            VXFrameSample(frameTimeMS: frame, preparingMS: 1, gpuMS: 4, drawsPerFrame: draws)
        }
        let summary = try XCTUnwrap(try VXFrameLog.summarize(samples, warmupFrames: 0))
        XCTAssertEqual(summary.report,
                       "4 report window(s) (first 0 skipped) · p50 20.00 ms (50.0 fps) · p95 40.00 ms · p99 40.00 ms · max 40.00 ms · 1% low 25.0 fps · report CV 44.7% · prep 1.0 ms · GPU 4.0 ms · 9 draws/frame · dropped draws not reported · slow report windows ≥50 ms: 0 (0.0%) · ≥100 ms: 0")
        XCTAssertEqual(summary.fields["p95_frame_time_ms"] as? Double, 40)
        XCTAssertEqual(summary.fields["median_draws_per_frame"] as? Int, 9)
        XCTAssertEqual(summary.fields["slow_window_threshold_ms"] as? Double, 50)
        XCTAssertEqual(summary.fields["slow_window_count"] as? Int, 0)
        XCTAssertEqual(summary.fields["severe_slow_window_threshold_ms"] as? Double, 100)
        XCTAssertEqual(summary.fields["severe_slow_window_count"] as? Int, 0)
        XCTAssertNil(summary.fields["log"])
        XCTAssertNil(summary.fields["recorded"])
    }

    func testSlowReportWindowsReportThresholdsRunsAndContributions() throws {
        let samples = [
            VXFrameSample(frameTimeMS: 40, preparingMS: 4, gpuMS: 20, drawsPerFrame: 11),
            VXFrameSample(frameTimeMS: 50, preparingMS: 5, gpuMS: 25, drawsPerFrame: 11),
            VXFrameSample(frameTimeMS: 120, preparingMS: 12, gpuMS: 60, drawsPerFrame: 11),
            VXFrameSample(frameTimeMS: 35, preparingMS: 3, gpuMS: 15, drawsPerFrame: 11),
            VXFrameSample(frameTimeMS: 100, preparingMS: 10, gpuMS: 50, drawsPerFrame: 11),
            VXFrameSample(frameTimeMS: 130, preparingMS: 13, gpuMS: 65, drawsPerFrame: 11),
        ]
        let summary = try XCTUnwrap(try VXFrameLog.summarize(samples, warmupFrames: 0))
        XCTAssertEqual(summary.slowWindowThresholdMS, 50)
        XCTAssertEqual(summary.slowWindowCount, 4)
        XCTAssertEqual(summary.slowWindowPercent ?? 0, 66.666, accuracy: 0.01)
        XCTAssertEqual(summary.longestSlowRunWindows, 2)
        XCTAssertEqual(summary.severeSlowWindowThresholdMS, 100)
        XCTAssertEqual(summary.severeSlowWindowCount, 3)
        XCTAssertEqual(summary.medianPreparingOnSlowWindowsMS, 10)
        XCTAssertEqual(summary.medianGPUOnSlowWindowsMS, 50)
        XCTAssertEqual(summary.slowWindowSummary,
                       "slow report windows ≥50 ms: 4 (66.7%) · ≥100 ms: 3 · longest slow run 2 windows · slow-window prep 10.0 ms / GPU 50.0 ms")
        XCTAssertTrue(summary.report.hasSuffix(summary.slowWindowSummary ?? ""))
        XCTAssertEqual(summary.fields["slow_window_percent"] as? Double ?? 0,
                       66.666, accuracy: 0.01)
        XCTAssertEqual(summary.fields["longest_slow_run_windows"] as? Int, 2)
        XCTAssertEqual(summary.fields["median_preparing_on_slow_windows_ms"] as? Double, 10)
        XCTAssertEqual(summary.fields["median_gpu_on_slow_windows_ms"] as? Double, 50)
    }

    func testOlderEvidenceWithoutSlowWindowDiagnosticsStillDecodes() throws {
        let samples = [VXFrameSample(frameTimeMS: 33.3, preparingMS: 1, gpuMS: 4, drawsPerFrame: 11)]
        let summary = try XCTUnwrap(try VXFrameLog.summarize(samples, warmupFrames: 0))
        var object = try XCTUnwrap(try RustBackend.jsonObject(summary) as? [String: Any])
        for key in ["slowWindowThresholdMS", "slowWindowCount", "slowWindowPercent",
                    "longestSlowRunWindows", "severeSlowWindowThresholdMS",
                    "severeSlowWindowCount", "medianPreparingOnSlowWindowsMS",
                    "medianGPUOnSlowWindowsMS"] {
            object.removeValue(forKey: key)
        }
        let data = try JSONSerialization.data(withJSONObject: object)
        let old = try JSONDecoder().decode(VXFrameSummary.self, from: data)
        XCTAssertEqual(old.medianFrameTimeMS, summary.medianFrameTimeMS)
        XCTAssertNil(old.slowWindowCount)
        XCTAssertNil(old.slowWindowSummary)
        XCTAssertNil(old.fields["slow_window_count"] as? Int)
        XCTAssertTrue(old.fields["slow_window_count"] is NSNull)
        XCTAssertFalse(old.report.contains("slow report windows"))
    }
}
