import Foundation
import XCTest
@testable import ElvoraCore

final class VXEvidenceTests: XCTestCase {
    private func frame(_ time: Double, dropped: Double? = nil) -> VXFrameSample {
        VXFrameSample(frameTimeMS: time, preparingMS: 1, gpuMS: time / 2,
                      drawsPerFrame: 4_800, copiesMBPerFrame: 1.5,
                      texturesMBPerFrame: 0.5, copiesBackMBPerFrame: 0.1,
                      droppedPerFrame: dropped)
    }

    private func frameSummary(_ samples: [VXFrameSample], warmup: Int = 0) -> VXFrameSummary {
        guard let summary = try! VXFrameLog.summarize(samples, warmupFrames: warmup) else {
            fatalError("the test fixture has no measurable frame report")
        }
        return summary
    }

    private func context(scene: VXScene = .gameplay,
                         cache: VXCacheCondition? = .warm,
                         summary: VXFrameSummary? = nil,
                         samples: [VXFrameSample]? = nil) -> VXRunContext {
        let fallback = try! VXFrameLog.summarize(
            (0..<6).map { _ in VXFrameSample(frameTimeMS: 100, preparingMS: 1, gpuMS: 50,
                                             drawsPerFrame: 4_800) },
            warmupFrames: VXFrameLog.defaultWarmupFrames)
        let effectiveSummary = summary ?? fallback
        return VXRunContext(scene: scene, cacheApplied: true,
                     cache: cache.map { VXCacheEvidence(state: $0, bytes: 1_024, files: 2) },
                     manifest: VXManifestEvidence(fingerprint: "manifest-test", build: "1.0",
                                                  identity: "cache-test", mode: "test", keys: 1,
                                                  truncated: false,
                                                  recordedAt: Date(timeIntervalSince1970: 100)),
                     pipeline: VXPipelineEvidence(),
                     startup: VXStartupEvidence(timeToFirstFrameSeconds: 8.5,
                                                firstFrameTimesMS: [8_500, 8_700],
                                                firstFrameAt: Date(timeIntervalSince1970: 100)),
                     versions: VXRunVersions(elvoraVersion: "0.9.0-rc.14",
                                             osVersion: "macOS test",
                                             runtimeLogBuild: "Series 1.0",
                                             gameBuild: "1.0",
                                             cacheIdentity: "cache-test"),
                     logPath: "/tmp/run.log",
                     frameSummary: effectiveSummary,
                     frameSamples: samples)
    }

    private func run(mode: String, p50: Double, scene: VXScene = .gameplay,
                     cache: VXCacheCondition? = .warm, at seconds: Double,
                     duration: Double = 600) -> VXABRun {
        VXABRun(mode: mode, profile: mode == "checkout" ? "checkout-default" : "16gb",
                build: "1.0", titleID: "gta",
                startedAt: Date(timeIntervalSince1970: 1_800_000_000 + seconds),
                durationSeconds: duration, frames: 120, rawFrameWindows: 120,
                p50MS: p50, p95MS: p50 * 1.1,
                maxMS: p50 * 1.3, medianGPUMS: p50 * 0.6, draws: 4_800,
                context: context(scene: scene, cache: cache))
    }

    func testFrameSummaryAddsP99DroppedAndStreamingWithExplicitBasis() {
        let samples = (1...10).map { frame(Double($0 * 10), dropped: Double($0)) }
        let summary = frameSummary(samples, warmup: 2)
        XCTAssertEqual(summary.reportWindows, 8)
        XCTAssertEqual(summary.skippedWarmupFrames, 2)
        XCTAssertEqual(summary.p99FrameTimeMS, 100)
        XCTAssertEqual(summary.minFrameTimeMS, 30)
        XCTAssertEqual(summary.meanFrameTimeMS, 65)
        XCTAssertEqual(summary.onePercentLowFPS, 10, accuracy: 0.0001)
        XCTAssertGreaterThan(summary.frameTimeCVPercent, 0)
        XCTAssertEqual(summary.droppedFrameReports, 8)
        XCTAssertEqual(summary.droppedPerFrameMedian, 6)
        XCTAssertEqual(summary.droppedPerFrameMax, 10)
        XCTAssertTrue(summary.fields["dropped_frames"] is NSNull)
        XCTAssertEqual(summary.fields["dropped_frames_basis"] as? String,
                       "the runtime reports dropped draws, not presented frames")
        XCTAssertEqual(summary.medianCopiesMBPerFrame, 1.5)
        XCTAssertEqual(summary.medianTexturesMBPerFrame, 0.5)
        XCTAssertEqual(summary.medianCopiesBackMBPerFrame, 0.1)
        XCTAssertEqual(summary.fields["frame_time_basis"] as? String,
                       VXFrameSummary.measurementBasis)
        XCTAssertTrue(summary.report.contains("report window"))
        XCTAssertTrue(summary.report.contains("dropped"))
    }

    func testDroppedCounterStaysNilWhenTheRuntimeDidNotPrintIt() {
        let summary = frameSummary((1...5).map { frame(Double($0 * 10)) })
        XCTAssertNil(summary.droppedPerFrameMedian)
        XCTAssertEqual(summary.droppedFrameReports, 0)
        XCTAssertTrue(summary.fields["dropped_draws_per_frame_median"] is NSNull)
        XCTAssertTrue(summary.report.contains("dropped draws not reported"))
    }

    func testAParsedLineKeepsOnlyTheOptionalCountersItActuallyPrinted() throws {
        let full = "2026-12-05T14:37:43.714057Z  INFO victory_gpu::host: 30.0 fps, 33.4 ms/frame (0.8 preparing: copies 0.3 ms 1.6 MB, textures 0.0 ms 0.0 MB; 7.7 on the GPU; 0.0 copying back 0.0 MB), 11 draws/frame, dropped 0.5 without a host pipeline"
        let parsed = try XCTUnwrap(try VXFrameSample.parse(full))
        XCTAssertEqual(parsed.droppedPerFrame, 0.5)
        XCTAssertEqual(parsed.copiesMBPerFrame, 1.6)

        let old = "INFO victory_gpu::host: 30.0 fps, 33.4 ms/frame (0.8 preparing: copies 0.3 ms 1.6 MB; 7.7 on the GPU), 11 draws/frame"
        let oldParsed = try XCTUnwrap(try VXFrameSample.parse(old))
        XCTAssertNil(oldParsed.droppedPerFrame)
        XCTAssertNil(oldParsed.texturesMBPerFrame)
        XCTAssertNil(oldParsed.copiesBackMBPerFrame)
    }

    func testMalformedFrameLinesAreCountedInsteadOfDisappearing() throws {
        let text = """
        30.0 fps, 33.4 ms/frame (0.8 preparing: copies 0.3 ms 1.6 MB; 7.7 on the GPU), 11 draws/frame
        30.0 fps, not-a-frame-time ms/frame, 11 draws/frame
        unrelated log line
        """
        let parsed = try VXFrameLog.parse(in: text)
        XCTAssertEqual(parsed.samples.count, 1)
        XCTAssertEqual(parsed.unparsed, 1)
        let summary = frameSummary(parsed.samples)
        XCTAssertEqual(summary.unparsedFrameLines, 0)
        let withMalformed = try VXFrameLog.summarize(parsed.samples, warmupFrames: 0,
                                                     unparsedFrameLines: parsed.unparsed)
        XCTAssertEqual(withMalformed?.unparsedFrameLines, 1)
        XCTAssertTrue(withMalformed?.report.contains("could not be parsed") == true)
    }

    func testPipelineEvidenceReadsEachRuntimeCounterAndAttachesExactJobs() throws {
        let log = """
        host pipelines all made made=12 loaded=30 started_early=4 admitted_when_set=2 started_when_set=6
        host pipeline library saved bytes=4096 early=10 made=12 loaded=30 started_early=4 created=8 distinct=30 shaders_cached=9 shaders_translated=3
        host pipeline library loaded bytes=2048 mapped=true ms=3.5
        title pipelines known from earlier runs pipelines=30 shaders=12
        shaders from the cache and translated so far hits=22 misses=4
        pipeline ahead summary pending=0 queue_limit=2048 started=6 completed=5 failed=1 reused=2 skipped=1 paused=0 admitted=8 first_use_cold=3 first_use_waits=1 first_use_wait_ms=12.5 ahead_first_use_ready=4 ahead_first_use_waits=1 ahead_first_use_wait_ms=2.5
        """
        var evidence = try XCTUnwrap(try VXLogEvidence.read(logText: log).pipeline)
        XCTAssertEqual(evidence.hostPipelinesMade, 12)
        XCTAssertEqual(evidence.hostPipelinesLoaded, 30)
        XCTAssertEqual(evidence.hostPipelinesStartedEarly, 4)
        XCTAssertEqual(evidence.hostPipelinesStartedWhenSet, 6)
        XCTAssertEqual(evidence.hostLibrarySavedBytes, 4_096)
        XCTAssertEqual(evidence.hostLibraryLoadedBytes, 2_048)
        XCTAssertEqual(evidence.hostLibraryLoadMS, 3.5)
        XCTAssertEqual(evidence.titlePipelinesKnown, 30)
        XCTAssertEqual(evidence.shaderCacheHits, 22)
        XCTAssertEqual(evidence.shaderCacheMisses, 4)
        XCTAssertEqual(evidence.firstUseCold, 3)
        XCTAssertEqual(evidence.firstUseWaitMS, 12.5)
        XCTAssertEqual(evidence.aheadReadyFirstUse, 4)
        XCTAssertEqual(evidence.aheadWaits, 1)
        XCTAssertEqual(evidence.aheadWaitMS, 2.5)
        XCTAssertEqual(evidence.aheadStarted, 6)
        XCTAssertEqual(evidence.aheadCompleted, 5)
        XCTAssertEqual(evidence.aheadSkipped, 1)
        XCTAssertTrue(evidence.summary.contains("12 made"))

        let manifest = try VXManifest(titleID: "gta", build: "1.0", identity: "id",
                                  mode: "optimised", sourceRunToken: "run",
                                  keys: [String(repeating: "a", count: 32)])
        let warm = VXWarmResult(manifestFingerprint: manifest.fingerprint, requestedKeys: 1,
                                made: 1, bad: 0, refused: 0, durationSeconds: 4.5,
                                succeeded: true, completed: true)
        let prebuild = VXPrebuildResult(manifestFingerprint: manifest.fingerprint,
                                        mode: "optimised", titleID: "gta", cacheIdentity: "id",
                                        packRoot: "/tmp/shaders.rpf", packBytes: 1,
                                        selectedKeys: 1, requestedKeys: 1, matchedKeys: 1,
                                        newlyBuilt: 1, durationSeconds: 7.5, logPath: "/tmp/prebuild.log",
                                        succeeded: true, completed: true)
        evidence.attach(warm: warm, prebuild: prebuild)
        XCTAssertEqual(evidence.warmJobSeconds, 4.5)
        XCTAssertEqual(evidence.warmMade, 1)
        XCTAssertEqual(evidence.prebuildJobSeconds, 7.5)
        XCTAssertEqual(evidence.prebuildNewlyBuilt, 1)
        XCTAssertTrue(evidence.summary.contains("prebuild built 1"))
    }

    func testABPolicyRefusesMixedCacheStatesUnknownScenesAndUnrecordedContext() {
        var mixedCache: [VXABRun] = []
        for index in 0..<5 {
            mixedCache.append(run(mode: "checkout", p50: 100, at: Double(index * 2)))
            mixedCache.append(run(mode: "optimised", p50: 90,
                                  cache: index == 0 ? .cold : .warm,
                                  at: Double(index * 2 + 1)))
        }
        let mixed = VXABPolicy.evaluate(runs: mixedCache)
        XCTAssertEqual(mixed.verdict, .invalid)
        XCTAssertTrue(mixed.reasons.contains { $0.contains("cache states differ") })

        var unknownScene: [VXABRun] = []
        for index in 0..<5 {
            unknownScene.append(run(mode: "checkout", p50: 100, at: Double(index * 2)))
            unknownScene.append(run(mode: "optimised", p50: 90,
                                    scene: .unknown, at: Double(index * 2 + 1)))
        }
        let unknown = VXABPolicy.evaluate(runs: unknownScene)
        XCTAssertEqual(unknown.verdict, .invalid)
        XCTAssertTrue(unknown.reasons.contains { $0.contains("scene was not recorded") })

        var missingContext: [VXABRun] = []
        for index in 0..<5 {
            missingContext.append(VXABRun(mode: "checkout", profile: "checkout-default",
                                          build: "1.0", titleID: "gta",
                                          startedAt: Date(timeIntervalSince1970: 1_800_000_000 + Double(index * 2)),
                                          durationSeconds: 600, frames: 120, p50MS: 100,
                                          p95MS: 110, maxMS: 130, medianGPUMS: 60, draws: 4_800))
            missingContext.append(run(mode: "optimised", p50: 90, at: Double(index * 2 + 1)))
        }
        let missing = VXABPolicy.evaluate(runs: missingContext)
        XCTAssertEqual(missing.verdict, .invalid)
        XCTAssertTrue(missing.reasons.contains { $0.contains("cache state was not recorded") })

        var inactiveCache: [VXABRun] = []
        for index in 0..<5 {
            inactiveCache.append(run(mode: "checkout", p50: 100, at: Double(index * 2)))
            var candidate = run(mode: "optimised", p50: 90, at: Double(index * 2 + 1))
            candidate.context?.cacheApplied = false
            inactiveCache.append(candidate)
        }
        let inactive = VXABPolicy.evaluate(runs: inactiveCache)
        XCTAssertEqual(inactive.verdict, .invalid)
        XCTAssertTrue(inactive.reasons.contains { $0.contains("per-identity cache was not active") })

        var differentWarmup: [VXABRun] = []
        for index in 0..<5 {
            differentWarmup.append(run(mode: "checkout", p50: 100, at: Double(index * 2)))
            var candidate = run(mode: "optimised", p50: 90, at: Double(index * 2 + 1))
            candidate.context?.frameSummary = try! VXFrameLog.summarize(
                (0..<6).map { _ in VXFrameSample(frameTimeMS: 90, preparingMS: 1,
                                                 gpuMS: 50, drawsPerFrame: 4_800) },
                warmupFrames: 0)
            differentWarmup.append(candidate)
        }
        let warmup = VXABPolicy.evaluate(runs: differentWarmup)
        XCTAssertEqual(warmup.verdict, .invalid)
        XCTAssertTrue(warmup.reasons.contains { $0.contains("warm-up exclusions differ") })
    }

    func testRunComparisonShowsChangesButNeverClaimsSignificance() {
        let before = run(mode: "checkout", p50: 100, at: 0)
        let after = run(mode: "optimised", p50: 90, at: 1)
        let comparison = VXRunComparisonPolicy.compare(before: before, after: after)
        XCTAssertEqual(comparison.verdict, .improvement)
        XCTAssertEqual(comparison.p50DeltaPercent ?? 0, -10, accuracy: 0.0001)
        XCTAssertFalse(comparison.isClaimable)
        XCTAssertTrue(comparison.summary.contains("Single pair"))
        XCTAssertTrue(comparison.warnings.contains { $0.contains("descriptive") })

        let menu = run(mode: "optimised", p50: 80, scene: .menu, at: 1)
        XCTAssertEqual(VXRunComparisonPolicy.compare(before: before, after: menu).verdict,
                       .inconclusive)
        let cold = run(mode: "optimised", p50: 80, cache: .cold, at: 1)
        XCTAssertEqual(VXRunComparisonPolicy.compare(before: before, after: cold).verdict,
                       .inconclusive)
        XCTAssertTrue(comparison.warnings.contains { $0.contains("configurations differ") })

        var noDraws = after
        noDraws.draws = 0
        let unrecorded = VXRunComparisonPolicy.compare(before: before, after: noDraws)
        XCTAssertEqual(unrecorded.verdict, .inconclusive)
        XCTAssertTrue(unrecorded.reasons.contains { $0.contains("draw workload was not recorded") })
    }

    func testPairComparisonRejectsMismatchedDurationsAndUnderSampledRuns() {
        let before = run(mode: "checkout", p50: 100, at: 0)
        var after = run(mode: "optimised", p50: 90, at: 1)
        after.durationSeconds = 60
        after.frames = 4
        after.rawFrameWindows = 9
        let comparison = VXRunComparisonPolicy.compare(before: before, after: after)
        XCTAssertEqual(comparison.verdict, .inconclusive)
        XCTAssertTrue(comparison.underSampled)
        XCTAssertTrue(comparison.reasons.contains { $0.contains("run durations differ") })
        XCTAssertTrue(comparison.reasons.contains { $0.contains("under-sampled") })
        XCTAssertEqual(comparison.beforeRawFrameWindows, 120)
        XCTAssertEqual(comparison.afterMeasuredFrameWindows, 4)
        XCTAssertTrue(comparison.summary.contains("before 120/120 windows"))
    }

    func testExportWithoutRawWindowsDeclaresThatItCannotBeRecomputed() {
        var compact = run(mode: "checkout", p50: 100, at: 0)
        compact.context?.frameSamples = nil
        let document = VXEvidenceDocument(run: compact)
        XCTAssertTrue(document.rawFrameSamples.isEmpty)
        XCTAssertTrue(document.limitations.contains { $0.contains("Raw frame report windows are unavailable") })
    }

    func testAMalformedSwiftDocumentIsReportedCorruptAndDoesNotHideOlderEvidence() throws {
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-evidence-malformed-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let archive = VXEvidenceArchive(folder: folder)
        let older = run(mode: "checkout", p50: 100, at: 0)
        let olderURL = try archive.record(older, at: Date(timeIntervalSince1970: 1_800_000_000))
        let newer = run(mode: "optimised", p50: 90, at: 100)
        let document = VXEvidenceDocument(run: newer,
                                           exportedAt: Date(timeIntervalSince1970: 1_800_000_100))
        var object = try XCTUnwrap(try RustBackend.jsonObject(document) as? [String: Any])
        object["rawFrameSamples"] = ["bad"]
        let corruptURL = folder.appendingPathComponent("vx-run-\(newer.id.uuidString).json")
        try JSONSerialization.data(withJSONObject: object).write(to: corruptURL)

        let listing = archive.listing()
        XCTAssertEqual(listing.documents.map(\.run.id), [older.id])
        XCTAssertEqual(listing.corruptFiles, [corruptURL])
        XCTAssertTrue(FileManager.default.fileExists(atPath: olderURL.path))
        XCTAssertEqual(archive.latest()?.run.id, older.id)
        XCTAssertNil(archive.find(String(newer.id.uuidString.prefix(8))))
    }

    func testEvidenceArchiveRetainsRawSamplesAndSkipsCorruptDocuments() throws {
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("vx-evidence-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let samples = (1...5).map { frame(Double($0 * 10), dropped: Double($0)) }
        let summary = frameSummary(samples)
        let evidenceContext = context(summary: summary, samples: samples)
        let original = VXABRun(mode: "checkout", profile: "checkout-default", build: "1.0",
                               titleID: "gta", durationSeconds: 600, frames: 5,
                               p50MS: 30, p95MS: 50, maxMS: 50, medianGPUMS: 15,
                               draws: 4_800, context: evidenceContext)
        let archive = VXEvidenceArchive(folder: folder)
        let url = try archive.record(original, at: Date(timeIntervalSince1970: 1_800_000_000))
        XCTAssertTrue(FileManager.default.fileExists(atPath: url.path))
        let document = try XCTUnwrap(archive.load(id: original.id))
        XCTAssertEqual(document.rawFrameSamples, samples)
        XCTAssertNil(document.run.context?.frameSamples)
        XCTAssertEqual(document.run.id, original.id)
        XCTAssertEqual(document.run.scene, .gameplay)
        XCTAssertEqual(document.run.cacheState, .warm)
        XCTAssertFalse(document.limitations.isEmpty)
        XCTAssertEqual(archive.all().count, 1)

        try Data("not json".utf8).write(to: folder.appendingPathComponent("vx-run-broken.json"))
        XCTAssertEqual(archive.all().count, 1)
        XCTAssertEqual(archive.listing().corruptFiles.map(\.lastPathComponent), ["vx-run-broken.json"])
        XCTAssertEqual(archive.find(original.id.uuidString.prefix(8).lowercased())?.run.id,
                       original.id)
    }

    func testAContextWrittenBeforeOptimisationFieldsDecodesWithSafeDefaults() throws {
        let json = """
        {"scene":"menu","limitations":["kept"]}
        """
        let context = try JSONDecoder().decode(VXRunContext.self, from: Data(json.utf8))
        XCTAssertEqual(context.scene, .menu)
        XCTAssertTrue(context.optimisations.isEmpty)
        XCTAssertNil(context.tuningSummary)
        XCTAssertEqual(context.limitations, ["kept"])
    }

    func testOlderABRunsStillDecodeWithoutTheNewContext() throws {
        let json = """
        {"id":"00000000-0000-0000-0000-000000000001","mode":"checkout","profile":"checkout-default",
         "build":"1.0","startedAt":0,"frames":120,"p50MS":100,"p95MS":110,"maxMS":130,
         "medianGPUMS":60,"draws":100}
        """
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .secondsSince1970
        let run = try decoder.decode(VXABRun.self, from: Data(json.utf8))
        XCTAssertNil(run.context)
        XCTAssertNil(run.scene)
        XCTAssertNil(run.p99MS)
    }
}
