import XCTest
@testable import ElvoraCore

final class VXLiveStatsTests: XCTestCase {
    private let measuredFrameLine = "2026-12-05T14:37:43.714057Z  INFO victory_gpu::host: 30.0 fps, 33.4 ms/frame (0.8 preparing: copies 0.3 ms 1.6 MB, textures 0.0 ms 0.0 MB; 7.7 on the GPU; 0.0 copying back 0.0 MB), 11 draws/frame, dropped 0 without a host pipeline"

    private func frameLine(_ frameTime: Double) -> String {
        String(format: "INFO victory_gpu::host: %.1f fps, %.1f ms/frame (0.8 preparing: copies 0.3 ms 1.6 MB, textures 0.0 ms 0.0 MB; 7.7 on the GPU; 0.0 copying back 0.0 MB), 11 draws/frame",
               1_000 / frameTime, frameTime)
    }

    private func manifest(keys: Int = 100, limit: Int = VXManifest.firstPassLimit) throws -> VXManifest {
        try VXManifest(titleID: "XBXF944C", build: "1.0", identity: "cache", mode: "checkout",
                   sourceRunToken: "run", recordedAt: Date(timeIntervalSince1970: 1_800_000_000),
                   keys: (0..<keys).map { String(format: "%032x", $0) }, limit: limit)
    }

    private func warm(_ manifest: VXManifest, known: Int, skipped: Int,
                      succeeded: Bool, fingerprint: String? = nil) -> VXWarmResult {
        VXWarmResult(
            manifestFingerprint: fingerprint ?? manifest.fingerprint,
            runtimeFingerprint: succeeded ? "runtime-fingerprint" : nil,
            requestedKeys: manifest.keys.count,
            knownKeys: known,
            skippedKeys: skipped,
            made: succeeded ? known : 0,
            bad: 0,
            durationSeconds: 1,
            succeeded: succeeded,
            completed: succeeded,
            failure: succeeded ? nil : "The warm was cancelled.",
            ledgerVerified: succeeded ? true : nil)
    }

    private func prebuild(_ manifest: VXManifest, requested: Int, matched: Int,
                          refused: Int, successful: Int?, succeeded: Bool = false,
                          completed: Bool? = nil, failure: String? = nil,
                          status: VXPrebuildStatus? = nil,
                          fingerprint: String? = nil) -> VXPrebuildResult {
        VXPrebuildResult(manifestFingerprint: fingerprint ?? manifest.fingerprint,
                         mode: manifest.mode, titleID: manifest.titleID,
                         cacheIdentity: manifest.identity, packRoot: "/game/shaders.rpf",
                         packBytes: 1_024, selectedKeys: manifest.keys.count,
                         requestedKeys: requested, matchedKeys: matched,
                         unmatchedKeys: max(0, requested - matched), refused: refused,
                         successfulKeys: successful, logPath: "/tmp/prebuild.log",
                         succeeded: succeeded, completed: completed ?? succeeded,
                         failure: failure, status: status)
    }

    func testAppendParsesOnlyMeasuredReportWindowsAndKeepsLatest() {
        var stats = VXLiveStats(startedAt: Date(timeIntervalSince1970: 1_800_000_000))
        XCTAssertEqual(stats.append([measuredFrameLine, "image: game.exe", "not a frame"]), 1)
        XCTAssertEqual(stats.sampleCount, 1)
        XCTAssertEqual(stats.latest?.frameTimeMS, 33.4)
        XCTAssertEqual(stats.currentFrameMS, 33.4)
        XCTAssertEqual(stats.latestGPUMS, 7.7)
        XCTAssertEqual(stats.latestPreparingMS, 0.8)
        XCTAssertEqual(stats.latestDrawsPerFrame, 11)
        XCTAssertEqual(try XCTUnwrap(stats.latestFPS), 1_000 / 33.4, accuracy: 0.0001)
        XCTAssertEqual(stats.graphFrameTimes, [33.4])
        XCTAssertEqual(stats.sampleCount, 1)

        let text = measuredFrameLine + "\n" + frameLine(20) + "\n"
        XCTAssertEqual(stats.append(text: text), 2)
        XCTAssertEqual(stats.sampleCount, 3)
        XCTAssertEqual(try XCTUnwrap(stats.currentFrameMS), 20, accuracy: 0.0001)
        XCTAssertEqual(stats.graphFrameTimes, [33.4, 33.4, 20])
    }

    func testOnePercentLowUsesTheRuntimeReportWindows() throws {
        var stats = VXLiveStats(startedAt: Date(timeIntervalSince1970: 1_800_000_000))
        var lines = (0..<99).map { _ in frameLine(10) }
        lines.append(frameLine(100))
        XCTAssertEqual(stats.append(lines), 100)
        // The nearest-count rule makes the slowest 1% of 100 windows exactly the one 100 ms window.
        XCTAssertEqual(try XCTUnwrap(stats.onePercentLowFPS), 10, accuracy: 0.0001)
        XCTAssertEqual(try XCTUnwrap(stats.longestFrameMS), 100, accuracy: 0.0001)
        XCTAssertEqual(try XCTUnwrap(stats.averageFPS), 1_000 / 10.9, accuracy: 0.0001)
    }

    func testRetentionAndGraphKeepOnlyTheNewestWindows() {
        var stats = VXLiveStats()
        let lines = (0..<(VXLiveStats.maximumSamples + 5)).map { _ in frameLine(16.666) }
        XCTAssertEqual(stats.append(lines), VXLiveStats.maximumSamples + 5)
        XCTAssertEqual(stats.sampleCount, VXLiveStats.maximumSamples)
        XCTAssertEqual(stats.graphFrameTimes.count, VXLiveStats.graphWindowCount)
        XCTAssertEqual(stats.graphFrameTimes.last ?? 0, 16.7, accuracy: 0.0001)
    }

    func testHostSamplesClampAndNilLeavesThePreviousMeasurement() throws {
        var stats = VXLiveStats()
        stats.updateHost(cpuPercent: 42.5, residentMB: 512, footprintMB: 640)
        XCTAssertEqual(try XCTUnwrap(stats.hostCPUPercent), 42.5)
        XCTAssertEqual(try XCTUnwrap(stats.residentMB), 512)
        XCTAssertEqual(try XCTUnwrap(stats.footprintMB), 640)
        stats.updateHost(cpuPercent: -2, residentMB: nil, footprintMB: -1)
        XCTAssertEqual(try XCTUnwrap(stats.hostCPUPercent), 0)
        XCTAssertEqual(try XCTUnwrap(stats.residentMB), 512)
        XCTAssertEqual(try XCTUnwrap(stats.footprintMB), 0)
        XCTAssertEqual(stats.sessionSeconds(now: stats.startedAt.addingTimeInterval(12)), 12, accuracy: 0.0001)
    }

    func testNoSelectionReportsNoInventedPreparationCounts() {
        let progress = VXPreparationProgress.make(manifest: nil, warm: nil, prebuild: nil,
                                                  activity: .idle)
        XCTAssertEqual(progress.stage, .noSelection)
        XCTAssertFalse(progress.hasSelection)
        XCTAssertNil(progress.fraction)
        XCTAssertNil(progress.warmState)
        XCTAssertEqual(progress.selectedShaders, 0)
        XCTAssertEqual(progress.warmRemaining, 0)
        XCTAssertEqual(progress.hostRemaining, 0)

        let recording = VXPreparationProgress.make(manifest: nil, warm: nil, prebuild: nil,
                                                   activity: .recording)
        XCTAssertEqual(recording.stage, .recording)
        XCTAssertEqual(recording.selectedShaders, 0)
    }

    func testPartialWarmIsNeverReportedComplete() throws {
        let manifest = try manifest(keys: 100)
        let partial = warm(manifest, known: 90, skipped: 10, succeeded: false)
        let progress = VXPreparationProgress.make(manifest: manifest, warm: partial,
                                                  prebuild: nil, activity: .idle)
        XCTAssertEqual(progress.stage, .needsWarm)
        XCTAssertEqual(progress.warmState, .partial)
        XCTAssertEqual(progress.warmKnown, 90)
        XCTAssertEqual(progress.warmTotal, 90)
        XCTAssertEqual(progress.warmReady, 0)
        XCTAssertEqual(progress.warmRemaining, 90)
        XCTAssertEqual(progress.warmSkipped, 10)
        XCTAssertEqual(progress.hostRemaining, 100)
        XCTAssertEqual(progress.fraction, 0)
    }

    func testWarmWithNoMeasuredKnownKeysNeverClaimsEveryShaderWarmed() throws {
        let manifest = try manifest(keys: 100)
        let noKnown = warm(manifest, known: 0, skipped: 100, succeeded: true)
        let progress = VXPreparationProgress.make(manifest: manifest, warm: noKnown,
                                                  prebuild: nil, activity: .idle)
        XCTAssertEqual(progress.stage, .needsWarm)
        XCTAssertEqual(progress.warmState, .warm)
        XCTAssertEqual(progress.warmKnown, 0)
        XCTAssertEqual(progress.warmTotal, 100)
        XCTAssertEqual(progress.warmReady, 0)
        XCTAssertEqual(progress.warmRemaining, 100)
        XCTAssertEqual(try XCTUnwrap(progress.fraction), 0)
    }

    func testWarmCompleteStillNeedsTheExactHostPrebuild() throws {
        let manifest = try manifest(keys: 100)
        let warmed = warm(manifest, known: 100, skipped: 0, succeeded: true)
        let progress = VXPreparationProgress.make(manifest: manifest, warm: warmed,
                                                  prebuild: nil, activity: .idle)
        XCTAssertEqual(progress.stage, .needsPrebuild)
        XCTAssertEqual(progress.warmState, .warm)
        XCTAssertEqual(progress.warmReady, 100)
        XCTAssertEqual(progress.warmRemaining, 0)
        XCTAssertEqual(progress.hostReady, 0)
        XCTAssertEqual(progress.hostRemaining, 100)
        XCTAssertEqual(try XCTUnwrap(progress.fraction), 100.0 / 200.0, accuracy: 0.0001)
    }

    func testExactPrebuildCountsOnlyMeasuredSuccessfulKeysAndSetsAsideUnavailableOnes() throws {
        let manifest = try manifest(keys: 100)
        let warmed = warm(manifest, known: 100, skipped: 0, succeeded: true)
        let host = prebuild(manifest, requested: 100, matched: 95, refused: 0, successful: 95,
                            succeeded: true, status: .succeeded)
        let progress = VXPreparationProgress.make(manifest: manifest, warm: warmed,
                                                  prebuild: host, activity: .idle)
        XCTAssertEqual(progress.stage, .ready)
        XCTAssertEqual(progress.hostTotal, 95)
        XCTAssertEqual(progress.hostReady, 95)
        XCTAssertEqual(progress.hostRemaining, 0)
        XCTAssertEqual(progress.hostUnavailable, 5)
        XCTAssertEqual(progress.hostRefused, 0)
        XCTAssertEqual(try XCTUnwrap(progress.fraction), 1)
    }

    func testPartialPrebuildKeepsOnlyItsSuccessfulKeysReady() throws {
        let manifest = try manifest(keys: 100)
        let warmed = warm(manifest, known: 100, skipped: 0, succeeded: true)
        let host = prebuild(manifest, requested: 100, matched: 95, refused: 3, successful: 80,
                            completed: true, status: .partial)
        let progress = VXPreparationProgress.make(manifest: manifest, warm: warmed,
                                                  prebuild: host, activity: .prebuilding)
        XCTAssertEqual(progress.stage, .prebuilding)
        XCTAssertEqual(progress.hostTotal, 92)
        XCTAssertEqual(progress.hostReady, 80)
        XCTAssertEqual(progress.hostRemaining, 12)
        XCTAssertEqual(progress.hostUnavailable, 8)
        XCTAssertLessThan(try XCTUnwrap(progress.fraction), 1)
    }

    func testFailedFullCountPrebuildIsNeverReady() throws {
        let manifest = try manifest(keys: 100)
        let warmed = warm(manifest, known: 100, skipped: 0, succeeded: true)
        let host = prebuild(manifest, requested: 100, matched: 100, refused: 0, successful: 100,
                            succeeded: false, completed: true,
                            failure: "The prebuild status marker could not be updated.",
                            status: .failed)
        let progress = VXPreparationProgress.make(manifest: manifest, warm: warmed,
                                                  prebuild: host, activity: .idle)
        XCTAssertEqual(progress.stage, .needsPrebuild)
        XCTAssertEqual(progress.hostReady, 0)
        XCTAssertEqual(progress.hostRemaining, 100)
        XCTAssertEqual(try XCTUnwrap(progress.fraction), 0.5, accuracy: 0.0001)
    }

    func testPartialStatusCannotReachReadyEvenWhenAllKeysArePresent() throws {
        let manifest = try manifest(keys: 100)
        let warmed = warm(manifest, known: 100, skipped: 0, succeeded: true)
        let host = prebuild(manifest, requested: 100, matched: 100, refused: 0, successful: 100,
                            completed: true, status: .partial)
        let progress = VXPreparationProgress.make(manifest: manifest, warm: warmed,
                                                  prebuild: host, activity: .idle)
        XCTAssertEqual(progress.stage, .needsPrebuild)
        XCTAssertEqual(progress.hostReady, 100)
        XCTAssertEqual(progress.hostRemaining, 0)
        XCTAssertEqual(try XCTUnwrap(progress.fraction), 1)
    }

    func testSucceededStatusIsReadyOnlyWithACompleteWarm() throws {
        let manifest = try manifest(keys: 100)
        let warmed = warm(manifest, known: 100, skipped: 0, succeeded: true)
        let host = prebuild(manifest, requested: 100, matched: 100, refused: 0, successful: 100,
                            succeeded: true, completed: true, status: .succeeded)
        let progress = VXPreparationProgress.make(manifest: manifest, warm: warmed,
                                                  prebuild: host, activity: .idle)
        XCTAssertEqual(progress.stage, .ready)
        XCTAssertEqual(progress.hostReady, 100)
        XCTAssertEqual(progress.hostRemaining, 0)
        XCTAssertEqual(try XCTUnwrap(progress.fraction), 1)
    }

    func testStaleFingerprintsContributeNothingAndAreFlagged() throws {
        let manifest = try manifest(keys: 100)
        let staleWarm = warm(manifest, known: 100, skipped: 0, succeeded: true,
                             fingerprint: "another-manifest")
        let stalePrebuild = prebuild(manifest, requested: 100, matched: 100, refused: 0,
                                     successful: 100, fingerprint: "another-manifest")
        let progress = VXPreparationProgress.make(manifest: manifest, warm: staleWarm,
                                                  prebuild: stalePrebuild, activity: .idle)
        XCTAssertEqual(progress.stage, .needsWarm)
        XCTAssertTrue(progress.warmIsStale)
        XCTAssertTrue(progress.prebuildIsStale)
        XCTAssertNil(progress.warmState)
        XCTAssertEqual(progress.warmReady, 0)
        XCTAssertEqual(progress.warmRemaining, 100)
        XCTAssertEqual(progress.hostReady, 0)
        XCTAssertEqual(progress.hostRemaining, 100)
        XCTAssertEqual(progress.hostUnavailable, 0)
    }

    func testTruncatedManifestIsCarriedAndFractionStaysBounded() throws {
        let manifest = try manifest(keys: 20, limit: 10)
        XCTAssertTrue(manifest.truncated)
        let warmed = warm(manifest, known: 10, skipped: 0, succeeded: true)
        let progress = VXPreparationProgress.make(manifest: manifest, warm: warmed,
                                                  prebuild: nil, activity: .warming)
        XCTAssertEqual(progress.stage, .warming)
        XCTAssertTrue(progress.manifestTruncated)
        XCTAssertEqual(progress.selectedShaders, 10)
        XCTAssertEqual(progress.warmTotal, 10)
        XCTAssertEqual(progress.hostTotal, 10)
        let fraction = try XCTUnwrap(progress.fraction)
        XCTAssertEqual(fraction, 0.5)
        XCTAssertGreaterThanOrEqual(fraction, 0)
        XCTAssertLessThanOrEqual(fraction, 1)
    }
}
