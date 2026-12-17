import CryptoKit
import Foundation
import XCTest
@testable import ElvoraCore

final class VXPlayTests: XCTestCase {
    private var root: URL!
    private var checkout: URL!
    private var script: URL!
    private var wine: URL!
    private var game: URL!
    private var log: URL!
    private var lock: URL!
    private var quit: URL!
    private var driverCache: URL!
    private let manager = FileManager.default

    override func setUpWithError() throws {
        root = manager.temporaryDirectory.appendingPathComponent("victory-play-\(UUID().uuidString)", isDirectory: true)
        checkout = root.appendingPathComponent("checkout", isDirectory: true)
        script = checkout.appendingPathComponent("tools/macos/victory.sh")
        wine = checkout.appendingPathComponent("target/wine-cx/bin/wine")
        game = root.appendingPathComponent("game/game_scarlett_master.exe")
        log = root.appendingPathComponent("logs/run.log")
        lock = root.appendingPathComponent("state/run.lock")
        quit = root.appendingPathComponent("state/quit")
        driverCache = root.appendingPathComponent("driver/d3dm/victory.exe", isDirectory: true)
        try manager.createDirectory(at: script.deletingLastPathComponent(), withIntermediateDirectories: true)
        try manager.createDirectory(at: wine.deletingLastPathComponent(), withIntermediateDirectories: true)
        try manager.createDirectory(at: checkout.appendingPathComponent("target/wine-cx/lib/external/D3DMetal.framework/Versions/A/Resources"), withIntermediateDirectories: true)
        try manager.createDirectory(at: checkout.appendingPathComponent("tools/macos/sets"), withIntermediateDirectories: true)
        for profile in VXPlay.supportedProfiles {
            try "VICTORY_OUTPUT=1280x720\n".write(to: checkout.appendingPathComponent("tools/macos/sets/\(profile).txt"),
                                                   atomically: true, encoding: .utf8)
        }
        try manager.createDirectory(at: game.deletingLastPathComponent(), withIntermediateDirectories: true)
        try "#!/bin/sh\nexit 0\n".write(to: script, atomically: true, encoding: .utf8)
        try manager.setAttributes([.posixPermissions: 0o755], ofItemAtPath: script.path)
        try "wine\n".write(to: wine, atomically: true, encoding: .utf8)
        try manager.setAttributes([.posixPermissions: 0o755], ofItemAtPath: wine.path)
        let wineserver = wine.deletingLastPathComponent().appendingPathComponent("wineserver")
        try "wineserver\n".write(to: wineserver, atomically: true, encoding: .utf8)
        try manager.setAttributes([.posixPermissions: 0o755], ofItemAtPath: wineserver.path)
        try Data("MZ".utf8).write(to: game)
        try Data("rpf".utf8).write(to: game.deletingLastPathComponent().appendingPathComponent("appdata0.rpf"))
        let framework = checkout.appendingPathComponent("target/wine-cx/lib/external/D3DMetal.framework")
        try Data("metal".utf8).write(to: framework.appendingPathComponent("Versions/A/D3DMetal"))
        try manager.setAttributes([.posixPermissions: 0o755], ofItemAtPath: framework.appendingPathComponent("Versions/A/D3DMetal").path)
        let plist = try PropertyListSerialization.data(fromPropertyList: ["CFBundleShortVersionString": "4.0b3"],
                                                       format: .xml, options: 0)
        try plist.write(to: framework.appendingPathComponent("Versions/A/Resources/Info.plist"))
        let victory = checkout.appendingPathComponent("target/x86_64-pc-windows-gnullvm/release/victory.exe")
        try manager.createDirectory(at: victory.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("MZ".utf8).write(to: victory)
        try manager.setAttributes([.posixPermissions: 0o755], ofItemAtPath: victory.path)
    }

    override func tearDownWithError() throws {
        try? manager.removeItem(at: root)
    }

    private func plan(_ executable: URL? = nil,
                      environment: [String: String] = [:],
                      memory: UInt64 = 8 << 30,
                      profile: String? = nil,
                      console: String? = nil,
                      tuning: VXTuningState = .none,
                      titleID: String? = nil,
                      build: String? = nil,
                      recordPipelines: Bool = false,
                      accountKeys: URL? = nil,
                      lever: VXMemoryLever? = nil,
                      requirePreparedPipelineAhead: Bool = false,
                      manifestStore: VXManifestStore = VXManifestStore(),
                      warmStore: VXWarmStore = VXWarmStore()) throws -> VXPlay.Plan {
        try VXPlay.plan(executable: executable ?? game,
                             environment: environment,
                             script: script,
                             log: log,
                             lock: lock,
                             quit: quit,
                             profile: profile,
                             console: console,
                             physicalMemory: memory,
                             home: root,
                             fileManager: manager,
                             tuning: tuning,
                             titleID: titleID,
                             build: build,
                             recordPipelines: recordPipelines,
                             accountKeys: accountKeys,
                             lever: lever,
                             requirePreparedPipelineAhead: requirePreparedPipelineAhead,
                             manifestStore: manifestStore,
                             warmStore: warmStore)
    }

    /// A normal external-first plan, without an explicit script, for the vendored-overlay tests.
    private func autoPlan(_ executable: URL? = nil,
                          externalCheckout: URL,
                          runtimeSource: URL,
                          environment: [String: String] = [:],
                          memory: UInt64 = 8 << 30) throws -> VXPlay.Plan {
        try VXPlay.plan(executable: executable ?? game,
                        environment: environment,
                        log: log,
                        lock: lock,
                        quit: quit,
                        physicalMemory: memory,
                        home: root,
                        fileManager: manager,
                        externalCheckout: externalCheckout,
                        runtimeSource: runtimeSource)
    }

    /// A vendored source that advertises the mouse implementation, plus a verified d3d12 target.
    @discardableResult
    private func makeVendoredRuntime(at vendor: URL) throws -> URL {
        let source = vendor.appendingPathComponent("crates/victory-hle/src/modules", isDirectory: true)
        try manager.createDirectory(at: source, withIntermediateDirectories: true)
        try "// VICTORY_MOUSE fallback\nfn merge_mouse() {}\n".write(to: source.appendingPathComponent("gameinput.rs"),
                                         atomically: true, encoding: .utf8)
        let target = vendor.appendingPathComponent("target", isDirectory: true)
        let executable = target.appendingPathComponent("x86_64-pc-windows-gnullvm/release/victory.exe")
        try manager.createDirectory(at: executable.deletingLastPathComponent(), withIntermediateDirectories: true)
        let data = Data("MZ vendored mouse runtime".utf8)
        try data.write(to: executable)
        try manager.setAttributes([.posixPermissions: 0o755], ofItemAtPath: executable.path)
        let digest = SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
        let manifest = VXRuntimeManifest(targetDir: target.path,
                                         executable: "x86_64-pc-windows-gnullvm/release/victory.exe",
                                         executableBytes: Int64(data.count),
                                         executableSHA256: digest,
                                         executableModifiedAt: 0,
                                         sourceHead: "unknown", worktreeSHA256: "unknown",
                                         worktreeStamp: "unknown",
                                         builtAt: "2026-12-07T00:00:00Z")
        try JSONEncoder().encode(manifest).write(to: VXRuntimeManager.manifestURL(root: vendor))
        return target
    }

    private func markScriptAsTargetCapable() throws {
        try "#!/bin/sh\n# VICTORY_RUNTIME_TARGET_DIR is supported\nexit 0\n"
            .write(to: script, atomically: true, encoding: .utf8)
        try manager.setAttributes([.posixPermissions: 0o755], ofItemAtPath: script.path)
    }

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

    private func seedWarmHostCache(for plan: VXPlay.Plan) throws -> (VXManifestStore, VXWarmStore, VXManifest) {
        let cache = try XCTUnwrap(plan.cache)
        let pipelines = cache.layout.cacheURL.appendingPathComponent("pipelines", isDirectory: true)
        try manager.createDirectory(at: pipelines, withIntermediateDirectories: true)
        try sealedLibrary(Data("library".utf8)).write(to: pipelines.appendingPathComponent("host-pipelines.bin"))
        try "tag\n\(String(repeating: "a", count: 32))\n".write(to: pipelines.appendingPathComponent("prebuilt-pipelines.txt"),
                                                          atomically: true, encoding: .utf8)
        let manifest = VXManifest(titleID: cache.identity.titleID, build: "",
                                  identity: cache.identity.digest, mode: "optimised",
                                  sourceRunToken: "run",
                                  keys: [String(repeating: "a", count: 32)])
        let manifestStore = VXManifestStore(root: root.appendingPathComponent("manifests", isDirectory: true))
        try manifestStore.save(manifest)
        let warmStore = VXWarmStore(folder: root.appendingPathComponent("performance", isDirectory: true))
        try warmStore.record(VXWarmResult(manifestFingerprint: manifest.fingerprint,
                                          runtimeFingerprint: "runtime",
                                          requestedKeys: 1, made: 1, durationSeconds: 1,
                                          hostLibraryBytesAfter: 1, succeeded: true, completed: true))
        return (manifestStore, warmStore, manifest)
    }

    func testWarmReturnsAFailedResultWhenTheScriptCannotLaunch() throws {
        let base = try plan(profile: "16gb")
        let cache = try XCTUnwrap(base.cache)
        let manifest = VXManifest(titleID: cache.identity.titleID,
                                  build: cache.identity.build,
                                  identity: cache.identity.digest,
                                  mode: VXPrepareRunner.mode(base),
                                  sourceRunToken: "run",
                                  keys: (0..<200).map { String(format: "%032x", $0) })
        let store = VXManifestStore(root: root.appendingPathComponent("manifests-launch",
                                                                     isDirectory: true))
        try store.save(manifest)
        let manifestURL = store.textURL(titleID: manifest.titleID, identity: manifest.identity,
                                        mode: manifest.mode)
        try manager.removeItem(at: script)

        let result = try VXPrepareRunner.run(plan: base, manifest: manifest,
                                             manifestURL: manifestURL,
                                             logFolder: root.appendingPathComponent("warm-logs",
                                                                                    isDirectory: true))
        XCTAssertFalse(result.succeeded)
        XCTAssertFalse(result.completed)
        XCTAssertTrue(result.failure?.contains("did not start") == true)
        XCTAssertFalse(manager.fileExists(atPath: lock.path), "a failed launch must release its lock")
    }

    func testWarmCapabilityGateAcceptsV2AndRejectsLegacyOutput() throws {
        let base = try plan(profile: "16gb")
        let cache = try XCTUnwrap(base.cache)
        let manifest = VXManifest(titleID: cache.identity.titleID,
                                  build: cache.identity.build,
                                  identity: cache.identity.digest,
                                  mode: VXPrepareRunner.mode(base),
                                  sourceRunToken: "run",
                                  keys: (0..<200).map { String(format: "%032x", $0) })
        let store = VXManifestStore(root: root.appendingPathComponent("manifests-capability",
                                                                     isDirectory: true))
        try store.save(manifest)
        let manifestURL = store.textURL(titleID: manifest.titleID, identity: manifest.identity,
                                        mode: manifest.mode)
        let pipelines = cache.layout.cacheURL.appendingPathComponent("pipelines", isDirectory: true)
        try manager.createDirectory(at: pipelines, withIntermediateDirectories: true)
        let done = pipelines.appendingPathComponent("warm-done.txt")
        let key = manifest.keys[0]
        let body = """
        #!/bin/sh
        printf 'warm-ledger v2\n200 pipelines known, 0 made before (driver-abc), 0 bad; 200 to make, 1 processes\nselection 200 requested, 200 known, 0 skipped\n1 made in 0.1 s (0 have no host pipeline, 0 ended their process)\n'
        printf 'driver-abc \(key)\n' > '\(done.path)'
        /bin/sleep 1
        """
        try body.write(to: script, atomically: true, encoding: .utf8)
        try manager.setAttributes([.posixPermissions: 0o755], ofItemAtPath: script.path)

        let current = try VXPrepareRunner.run(plan: base, manifest: manifest,
                                              manifestURL: manifestURL,
                                              logFolder: root.appendingPathComponent("warm-capability",
                                                                                     isDirectory: true))
        XCTAssertTrue(current.succeeded, current.failure ?? "no failure")
        XCTAssertEqual(current.made, 1)
        XCTAssertTrue(current.ledgerVerified == true)

        try body.replacingOccurrences(of: "warm-ledger v2\n", with: "")
            .write(to: script, atomically: true, encoding: .utf8)
        try manager.setAttributes([.posixPermissions: 0o755], ofItemAtPath: script.path)
        let legacy = try VXPrepareRunner.run(plan: base, manifest: manifest,
                                             manifestURL: manifestURL,
                                             logFolder: root.appendingPathComponent("warm-capability-legacy",
                                                                                    isDirectory: true))
        XCTAssertFalse(legacy.succeeded)
        XCTAssertTrue(legacy.failure?.contains("warm-ledger v2") == true)
    }

    func testPreparedPipelineAheadIsEnabledOnlyWithWarmHostEvidence() throws {
        let environment = ["VX_PERFORMANCE_MODE": "optimised", "VICTORY_PIPELINE_AHEAD": "1"]
        let base = try plan(environment: environment)
        let (manifestStore, warmStore, manifest) = try seedWarmHostCache(for: base)
        let gated = try plan(environment: environment, requirePreparedPipelineAhead: true,
                             manifestStore: manifestStore, warmStore: warmStore)
        XCTAssertTrue(gated.pipelineAhead.enabled, gated.pipelineAhead.reason)
        XCTAssertEqual(gated.environment["VICTORY_PIPELINE_AHEAD"], "1")
        XCTAssertEqual(gated.environment["VICTORY_PIPELINE_AHEAD_MAX"], "2048")
        XCTAssertTrue(gated.environment["VICTORY_PIPELINE_AHEAD_PAUSE_FILE"]?.hasPrefix("Z:") == true)
        XCTAssertTrue(gated.performance.tuning.pipelineAhead)
        XCTAssertEqual(gated.pipelineAheadEnvironment["VICTORY_PIPELINE_AHEAD_MAX"], "2048")
        XCTAssertEqual(gated.pipelineAhead.pauseFile?.lastPathComponent, VXPipelineAheadPolicy.pauseFileName)
        XCTAssertEqual(manifest.mode, "optimised")
    }

    func testPreparedPipelineAheadIsStrippedWhenTheWarmEvidenceIsAbsent() throws {
        let environment = ["VX_PERFORMANCE_MODE": "optimised", "VICTORY_PIPELINE_AHEAD": "1"]
        let gated = try plan(environment: environment, requirePreparedPipelineAhead: true)
        XCTAssertFalse(gated.pipelineAhead.enabled)
        XCTAssertTrue(gated.pipelineAhead.reason.contains("manifest"), gated.pipelineAhead.reason)
        XCTAssertNil(gated.environment["VICTORY_PIPELINE_AHEAD"])
        XCTAssertNil(gated.environment["VICTORY_PIPELINE_AHEAD_MAX"])
        XCTAssertFalse(gated.performance.tuning.pipelineAhead)
    }

    func testPreparePlayClearsAStalePipelineAheadPauseFile() throws {
        let environment = ["VX_PERFORMANCE_MODE": "optimised", "VICTORY_PIPELINE_AHEAD": "1"]
        let base = try plan(environment: environment)
        let (manifestStore, warmStore, _) = try seedWarmHostCache(for: base)
        let cache = try XCTUnwrap(base.cache)
        let pause = VXPipelineAheadPolicy.pauseFile(in: cache.layout.cacheURL)
        try VXPipelineAheadPolicy.setPaused(true, cacheURL: cache.layout.cacheURL)
        XCTAssertTrue(manager.fileExists(atPath: pause.path))

        let prepared = try VXPlay.preparePlay(executable: game, environment: environment,
                                             script: script, log: log, lock: lock, quit: quit,
                                             physicalMemory: 8 << 30, home: root, fileManager: manager,
                                             driverCacheURL: driverCache,
                                             manifestStore: manifestStore, warmStore: warmStore)
        XCTAssertTrue(prepared.pipelineAhead.enabled, prepared.pipelineAhead.reason)
        XCTAssertFalse(manager.fileExists(atPath: pause.path))
    }

    func testExplicitPipelineAheadDisableWinsOnThePreparedSide() throws {
        let environment = ["VX_PERFORMANCE_MODE": "optimised", "VICTORY_PIPELINE_AHEAD": "0"]
        let gated = try plan(environment: environment, requirePreparedPipelineAhead: true)
        XCTAssertEqual(gated.environment["VICTORY_PIPELINE_AHEAD"], "0")
        XCTAssertNil(gated.environment["VICTORY_PIPELINE_AHEAD_MAX"])
        XCTAssertNil(gated.environment["VICTORY_PIPELINE_AHEAD_PAUSE_FILE"])
        XCTAssertEqual(gated.pipelineAhead.status, .disabled)
        XCTAssertFalse(gated.performance.tuning.pipelineAhead)
    }

    func testAnUngatedPlanCannotCarryThePipelineAheadSwitch() throws {
        let environment = ["VX_PERFORMANCE_MODE": "optimised", "VICTORY_PIPELINE_AHEAD": "1"]
        // The helper passes requirePreparedPipelineAhead: false, the old bypass. A direct plan
        // caller must not be able to hand the runtime an ungated switch either.
        let ungated = try plan(environment: environment)
        XCTAssertEqual(ungated.pipelineAhead.status, .notApplicable)
        XCTAssertFalse(ungated.pipelineAhead.enabled)
        XCTAssertNil(ungated.environment["VICTORY_PIPELINE_AHEAD"])
        XCTAssertNil(ungated.environment["VICTORY_PIPELINE_AHEAD_MAX"])
        XCTAssertNil(ungated.environment["VICTORY_PIPELINE_AHEAD_PAUSE_FILE"])
        XCTAssertFalse(ungated.performance.tuning.pipelineAhead)
    }

    func testCheckoutSideDoesNotApplyThePipelineAheadGate() throws {
        let environment = ["VX_PERFORMANCE_MODE": "checkout", "VICTORY_PIPELINE_AHEAD": "1"]
        let gated = try plan(environment: environment, requirePreparedPipelineAhead: true)
        XCTAssertEqual(gated.pipelineAhead.status, .notApplicable)
        XCTAssertFalse(gated.performance.tuning.pipelineAhead)
        XCTAssertNil(gated.environment["VICTORY_PIPELINE_AHEAD"])
        XCTAssertNil(gated.environment["VICTORY_PIPELINE_AHEAD_MAX"])
        XCTAssertNil(gated.environment["VICTORY_PIPELINE_AHEAD_PAUSE_FILE"])
    }

    func testASingleLeverPlanForcesTheCandidateSideAndAppliesOnlyThatSwitch() throws {
        let plan = try plan(tuning: VXTuningState(mode: "checkout"), lever: .writtenCache)
        XCTAssertEqual(plan.performance.mode, .optimised)
        XCTAssertEqual(plan.performance.tuning.lever, .writtenCache)
        XCTAssertEqual(plan.environment["VICTORY_WRITTEN_CACHE"], "1")
        XCTAssertNil(plan.environment["VICTORY_TEXTURE_HEAP_MB"])
        XCTAssertNil(plan.environment["VICTORY_SHADER_ARENA_420MIB"])
    }

    func testPipelineHistoryIsMergedFromThePrefixWithoutChangingThePrefix() throws {
        let prefix = root.appendingPathComponent("prefix", isDirectory: true)
        let source = prefix.appendingPathComponent("drive_c/users/crossover/AppData/Local/victory/cache/pipelines/early-pipelines.txt")
        let cache = root.appendingPathComponent("identity/cache", isDirectory: true)
        let destination = cache.appendingPathComponent("pipelines/early-pipelines.txt")
        try manager.createDirectory(at: source.deletingLastPathComponent(), withIntermediateDirectories: true)
        try manager.createDirectory(at: destination.deletingLastPathComponent(), withIntermediateDirectories: true)
        let first = String(repeating: "a", count: 32)
        let second = String(repeating: "b", count: 32)
        let third = String(repeating: "c", count: 32)
        try "\(first)\n".write(to: destination, atomically: true, encoding: .utf8)
        try "\(second)\n\(first)\n\(third)\n".write(to: source, atomically: true, encoding: .utf8)

        XCTAssertEqual(VXLaunchEnvironment.migratePipelineHistory(prefix: prefix, to: cache), 2)
        XCTAssertEqual(try String(contentsOf: destination, encoding: .utf8),
                       "\(first)\n\(second)\n\(third)\n")
        XCTAssertEqual(try String(contentsOf: source, encoding: .utf8),
                       "\(second)\n\(first)\n\(third)\n")
        XCTAssertEqual(VXLaunchEnvironment.migratePipelineHistory(prefix: prefix, to: cache), 0)
    }

    func testThePipelineBookIsEnabledOnlyForADeliberateRecordingRun() throws {
        let ordinary = try plan(environment: ["VICTORY_PIPELINE_BOOK": "1"])
        XCTAssertFalse(ordinary.recordPipelines)
        XCTAssertNil(ordinary.environment["VICTORY_PIPELINE_BOOK"])

        let recording = try plan(recordPipelines: true)
        XCTAssertTrue(recording.recordPipelines)
        XCTAssertEqual(recording.environment["VICTORY_PIPELINE_BOOK"], "1")
    }

    func testManifestRecordingUsesTheCacheTitleIDNotTheGameFolder() throws {
        let plan = try plan(titleID: "XBXF944C", recordPipelines: true)
        let cache = try XCTUnwrap(plan.cache)
        XCTAssertTrue(plan.cacheApplied)
        let early = cache.layout.cacheURL.appendingPathComponent("pipelines/early-pipelines.txt")
        try manager.createDirectory(at: early.deletingLastPathComponent(), withIntermediateDirectories: true)
        let key = String(repeating: "a", count: 32)
        try "\(key)\n".write(to: early, atomically: true, encoding: .utf8)

        let store = VXManifestStore(root: root.appendingPathComponent("manifests"))
        let manifest = try VXManifestRecorder.archive(plan: plan, build: "1.0.2.1",
                                                       runToken: "record-token", clean: true,
                                                       store: store)
        XCTAssertEqual(manifest?.titleID, "XBXF944C")
        let mode = VXPrepareRunner.mode(plan)
        XCTAssertNotNil(try store.load(titleID: "XBXF944C", identity: cache.identity.digest, mode: mode))
        XCTAssertNil(try store.load(titleID: game.deletingLastPathComponent().lastPathComponent,
                                    identity: cache.identity.digest, mode: mode))
    }

    func testTheCeilingProbeIsAPlanSwitchOnlyOnTheOptimisedSide() throws {
        let armed = try plan(environment: ["VX_PERFORMANCE_MODE": "optimised"],
                             tuning: VXTuningState(ceilingProbe: true))
        XCTAssertTrue(armed.performance.ceilingProbe)
        XCTAssertEqual(armed.environment["VICTORY_NO_DRAWS"], "1")
        XCTAssertTrue(armed.performance.summary.contains("ceiling"))

        let checkout = try plan(environment: ["VX_PERFORMANCE_MODE": "checkout"],
                                tuning: VXTuningState(ceilingProbe: true))
        XCTAssertFalse(checkout.performance.ceilingProbe)
        XCTAssertNil(checkout.environment["VICTORY_NO_DRAWS"])
    }

    func testThePlanRaisesAnEnvironmentBudgetBelowTheFloor() throws {
        let plan = try plan(environment: ["VX_PERFORMANCE_MODE": "optimised",
                                          "VICTORY_GPU_BUDGET_MB": "2048"])
        XCTAssertEqual(plan.performance.gpuBudgetMB, 2_560)
        XCTAssertEqual(plan.environment["VICTORY_GPU_BUDGET_MB"], "2560")
    }

    func testThePlanUsesTheScriptAndTheFlatWindowsPath() throws {
        let plan = try plan(environment: ["VX_PERFORMANCE_MODE": "optimised"])
        XCTAssertEqual(plan.arguments, ["run", "Z:" + game.path.replacingOccurrences(of: "/", with: "\\"), "--console", "series-s", "--execute"])
        XCTAssertEqual(plan.script, script)
        XCTAssertEqual(plan.wine, wine)
        XCTAssertEqual(plan.workingDirectory, checkout)
        XCTAssertEqual(plan.game, game)
        XCTAssertEqual(plan.profile, "16gb")
        XCTAssertEqual(plan.console, "series-s")
        XCTAssertEqual(plan.environment["VICTORY_SET"], "16gb")
        XCTAssertEqual(plan.environment["VICTORY_GAME_DIR"], game.deletingLastPathComponent().path)
        XCTAssertEqual(plan.environment["VICTORY_QUIT_FILE"], quit.path)
        XCTAssertEqual(plan.environment["WINEPREFIX"], checkout.appendingPathComponent("target/wineprefix-play").path)
        XCTAssertTrue(plan.environment["PATH"]?.split(separator: ":").contains("/opt/homebrew/bin") ?? false)
        XCTAssertEqual(plan.performance.profile, "16gb")
        XCTAssertEqual(plan.performance.console, "series-s")
        XCTAssertEqual(plan.performance.host, "d3d12")
        XCTAssertEqual(plan.performance.gpuBudgetMB, 2560)
        XCTAssertTrue(plan.performance.memorySaver)
        XCTAssertEqual(plan.environment["VICTORY_GPU_BUDGET_MB"], "2560")
        XCTAssertEqual(plan.environment["VICTORY_HOST"], "d3d12")
        XCTAssertEqual(plan.environment["WINEMSYNC"], "1")
        XCTAssertEqual(plan.environment["VICTORY_ASYNC_SUBMIT"], "1")
        XCTAssertEqual(plan.environment["VICTORY_STEP_OVER"], "pool")
        XCTAssertEqual(plan.environment["VICTORY_UPSCALER"], "6")
        XCTAssertEqual(plan.environment["VICTORY_CACHE_DIR"], plan.cache?.layout.windowsCachePath)
        XCTAssertNil(plan.environment["VICTORY_DATA_DIR"])
        XCTAssertEqual(plan.cache?.layout.titleID, "game")
        XCTAssertTrue(plan.cacheApplied)
        XCTAssertEqual(plan.source, game)
    }

    func testVICTORYROOTSelectsTheOwnedRuntimeInsteadOfTheExternalCheckout() throws {
        let plan = try VXPlay.plan(executable: game,
                                   environment: ["VICTORY_ROOT": checkout.path],
                                   log: log, lock: lock, quit: quit,
                                   physicalMemory: 8 << 30,
                                   home: root, fileManager: manager)
        XCTAssertEqual(plan.root, checkout)
        XCTAssertEqual(plan.script, script)
        XCTAssertEqual(plan.wine, wine)
        XCTAssertEqual(plan.workingDirectory, checkout)

        let readiness = VXPlay.readiness(executable: game,
                                         environment: ["VICTORY_ROOT": checkout.path],
                                         physicalMemory: 8 << 30,
                                         home: root, fileManager: manager)
        XCTAssertTrue(readiness.isReady, readiness.summary)
        XCTAssertEqual(readiness.items.first { $0.requirement == .script }?.detail, script.path)

        let prepared = try VXPlay.preparePlay(executable: game,
                                              environment: ["VICTORY_ROOT": checkout.path],
                                              log: log, lock: lock, quit: quit,
                                              physicalMemory: 8 << 30,
                                              home: root, fileManager: manager)
        XCTAssertEqual(prepared.root, checkout)
        XCTAssertEqual(prepared.script, script)
    }

    func testNormalExternalLaunchOverlaysAVerifiedVendoredMouseRuntime() throws {
        try markScriptAsTargetCapable()
        let vendor = root.appendingPathComponent("vendor", isDirectory: true)
        let vendorTarget = try makeVendoredRuntime(at: vendor)
        XCTAssertTrue(manager.isExecutableFile(atPath: vendor.appendingPathComponent("target/x86_64-pc-windows-gnullvm/release/victory.exe").path))
        let externalScriptBefore = try Data(contentsOf: script)
        let externalVictory = checkout.appendingPathComponent("target/x86_64-pc-windows-gnullvm/release/victory.exe")
        let externalVictoryBefore = try Data(contentsOf: externalVictory)

        let plan = try autoPlan(externalCheckout: checkout, runtimeSource: vendor)

        XCTAssertEqual(plan.root, checkout, "the external checkout must remain the launch root")
        XCTAssertEqual(plan.runtimeRoot, vendor, "the verified vendored target must supply the runtime")
        XCTAssertEqual(plan.script, script)
        XCTAssertEqual(plan.workingDirectory, checkout)
        XCTAssertEqual(plan.wine, wine)
        XCTAssertEqual(plan.environment["WINEPREFIX"], checkout.appendingPathComponent("target/wineprefix-play").path)
        XCTAssertEqual(plan.environment["VICTORY_SKIP_BUILD"], "1")
        XCTAssertEqual(plan.environment["VICTORY_RUNTIME_TARGET_DIR"], vendorTarget.path)
        XCTAssertEqual(plan.environment["VICTORY_RUNTIME_MANIFEST"],
                       VXRuntimeManager.manifestURL(root: vendor).path)
        XCTAssertTrue(plan.runtimePrebuilt)
        XCTAssertEqual(plan.cache?.identity.runtimeHash,
                       VXRuntimeManager.recordedManifest(root: vendor)?.executableSHA256,
                       "the verified runtime hash must feed the cache identity")
        XCTAssertTrue(plan.runtimeDetail.contains("verified vendored mouse runtime"), plan.runtimeDetail)
        XCTAssertEqual(try Data(contentsOf: script), externalScriptBefore,
                       "the external script must not be rewritten")
        XCTAssertEqual(try Data(contentsOf: externalVictory), externalVictoryBefore,
                       "the external victory.exe must not be overwritten")
        XCTAssertFalse(manager.fileExists(atPath: VXRuntimeManager.manifestURL(root: checkout).path),
                       "the external checkout must not receive a build record")

        let prepared = try VXPlay.preparePlay(executable: game, environment: [:],
                                               log: log, lock: lock, quit: quit,
                                               physicalMemory: 8 << 30, home: root,
                                               fileManager: manager,
                                               externalCheckout: checkout, runtimeSource: vendor)
        XCTAssertEqual(prepared.runtimeRoot, vendor, "the app's preparePlay path must forward the overlay")
        let evidence = VXEvidenceCollector.versions(plan: plan, statusBuild: nil)
        XCTAssertEqual(evidence.runtimeExecutableSHA256,
                       VXRuntimeManager.recordedManifest(root: vendor)?.executableSHA256,
                       "evidence must describe the executable that actually ran")
    }

    func testAnExplicitRuntimeSelectionDoesNotOverlayTheVendoredTarget() throws {
        try markScriptAsTargetCapable()
        let vendor = root.appendingPathComponent("vendor", isDirectory: true)
        _ = try makeVendoredRuntime(at: vendor)

        let plan = try autoPlan(externalCheckout: checkout, runtimeSource: vendor,
                                environment: ["VICTORY_ROOT": checkout.path])

        XCTAssertEqual(plan.root, checkout)
        XCTAssertEqual(plan.runtimeRoot, checkout)
        XCTAssertNil(plan.environment["VICTORY_SKIP_BUILD"])
        XCTAssertNil(plan.environment["VICTORY_RUNTIME_TARGET_DIR"])
    }

    func testELVORAVictoryRootAlsoRemainsAnExplicitRuntime() throws {
        try markScriptAsTargetCapable()
        let vendor = root.appendingPathComponent("vendor", isDirectory: true)
        _ = try makeVendoredRuntime(at: vendor)

        let plan = try autoPlan(externalCheckout: checkout, runtimeSource: vendor,
                                environment: ["ELVORA_VICTORY_ROOT": checkout.path])

        XCTAssertEqual(plan.runtimeRoot, checkout)
        XCTAssertNil(plan.environment["VICTORY_RUNTIME_TARGET_DIR"])
    }

    func testELVORAVictoryScriptAlsoRemainsAnExplicitRuntime() throws {
        try markScriptAsTargetCapable()
        let vendor = root.appendingPathComponent("vendor", isDirectory: true)
        _ = try makeVendoredRuntime(at: vendor)

        let plan = try autoPlan(externalCheckout: checkout, runtimeSource: vendor,
                                environment: ["ELVORA_VICTORY_SCRIPT": script.path])

        XCTAssertEqual(plan.runtimeRoot, checkout)
        XCTAssertNil(plan.environment["VICTORY_RUNTIME_TARGET_DIR"])
    }

    func testAnExternalRuntimeWithMouseSupportRemainsAuthoritative() throws {
        try markScriptAsTargetCapable()
        let source = checkout.appendingPathComponent("crates/victory-hle/src/modules", isDirectory: true)
        try manager.createDirectory(at: source, withIntermediateDirectories: true)
        try "// VICTORY_MOUSE fallback\nfn merge_mouse() {}\n".write(to: source.appendingPathComponent("gameinput.rs"),
                                                 atomically: true, encoding: .utf8)
        let vendor = root.appendingPathComponent("vendor", isDirectory: true)
        _ = try makeVendoredRuntime(at: vendor)

        let plan = try autoPlan(externalCheckout: checkout, runtimeSource: vendor)

        XCTAssertEqual(plan.runtimeRoot, checkout)
        XCTAssertNil(plan.environment["VICTORY_RUNTIME_TARGET_DIR"])
    }

    func testAnUnverifiedVendoredTargetDoesNotReplaceTheExternalRuntime() throws {
        try markScriptAsTargetCapable()
        let vendor = root.appendingPathComponent("vendor", isDirectory: true)
        let source = vendor.appendingPathComponent("crates/victory-hle/src/modules", isDirectory: true)
        try manager.createDirectory(at: source, withIntermediateDirectories: true)
        try "// VICTORY_MOUSE fallback\nfn merge_mouse() {}\n".write(to: source.appendingPathComponent("gameinput.rs"),
                                                 atomically: true, encoding: .utf8)

        let plan = try autoPlan(externalCheckout: checkout, runtimeSource: vendor)

        XCTAssertEqual(plan.root, checkout)
        XCTAssertEqual(plan.runtimeRoot, checkout)
        XCTAssertNil(plan.environment["VICTORY_RUNTIME_TARGET_DIR"])
        XCTAssertTrue(plan.runtimeDetail.contains("no verified vendored target"), plan.runtimeDetail)

        let readiness = VXPlay.readiness(executable: game, environment: [:],
                                         physicalMemory: 8 << 30, home: root,
                                         fileManager: manager,
                                         externalCheckout: checkout, runtimeSource: vendor)
        XCTAssertTrue(readiness.isReady, readiness.summary)
        XCTAssertTrue(readiness.warning?.contains("no verified vendored target") == true,
                      readiness.warning ?? "missing warning")
    }

    func testAnOldExternalScriptWithoutTheTargetProtocolFallsBackCleanly() throws {
        let vendor = root.appendingPathComponent("vendor", isDirectory: true)
        _ = try makeVendoredRuntime(at: vendor)

        let plan = try autoPlan(externalCheckout: checkout, runtimeSource: vendor)

        XCTAssertEqual(plan.runtimeRoot, checkout)
        XCTAssertNil(plan.environment["VICTORY_RUNTIME_TARGET_DIR"])
        XCTAssertTrue(plan.runtimeDetail.contains("cannot use a separate runtime target"), plan.runtimeDetail)
    }

    func testReadinessUsesTheSameVendoredRuntimeAsPlan() throws {
        try markScriptAsTargetCapable()
        let vendor = root.appendingPathComponent("vendor", isDirectory: true)
        _ = try makeVendoredRuntime(at: vendor)

        let readiness = VXPlay.readiness(executable: game,
                                         environment: [:],
                                         physicalMemory: 8 << 30,
                                         home: root, fileManager: manager,
                                         externalCheckout: checkout,
                                         runtimeSource: vendor)
        XCTAssertTrue(readiness.isReady, readiness.summary)
        XCTAssertNil(readiness.warning, "a successful overlay must not warn")
        XCTAssertEqual(readiness.cache?.identity.runtimeHash,
                       VXRuntimeManager.recordedManifest(root: vendor)?.executableSHA256,
                       "readiness must reuse the verified runtime digest")
        XCTAssertTrue(readiness.items.first { $0.requirement == .victory }?.detail.contains("vendored mouse runtime") == true)
        XCTAssertEqual(readiness.cache?.identity.digest,
                       (try autoPlan(externalCheckout: checkout, runtimeSource: vendor)).cache?.identity.digest)
    }

    func testAMissingOrInvalidRuntimeManifestLeavesTheSkipSwitchesUnset() throws {
        let missing = try plan()
        XCTAssertFalse(missing.runtimePrebuilt)
        XCTAssertNil(missing.environment["VICTORY_SKIP_BUILD"])
        XCTAssertNil(missing.environment["VICTORY_RUNTIME_TARGET_DIR"])

        try Data("not a runtime manifest".utf8).write(to: VXRuntimeManager.manifestURL(root: checkout))
        let invalid = try plan()
        XCTAssertFalse(invalid.runtimePrebuilt)
        XCTAssertNil(invalid.environment["VICTORY_SKIP_BUILD"])
        XCTAssertNil(invalid.environment["VICTORY_RUNTIME_TARGET_DIR"])
        XCTAssertTrue(invalid.runtimeDetail.contains("cannot be used"))
    }

    func testAVerifiedRuntimeManifestMakesTheNextPlanSkipCargo() throws {
        let target = checkout.appendingPathComponent("target", isDirectory: true)
        let executable = target.appendingPathComponent("x86_64-pc-windows-gnullvm/release/victory.exe")
        let data = Data("MZ prebuilt".utf8)
        try data.write(to: executable)
        let digest = SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
        let manifest = VXRuntimeManifest(targetDir: target.path,
                                         executable: "x86_64-pc-windows-gnullvm/release/victory.exe",
                                         executableBytes: Int64(data.count),
                                         executableSHA256: digest,
                                         executableModifiedAt: 0,
                                         sourceHead: "unknown", worktreeSHA256: "unknown",
                                         worktreeStamp: "unknown",
                                         builtAt: "2026-12-07T00:00:00Z")
        try JSONEncoder().encode(manifest).write(to: VXRuntimeManager.manifestURL(root: checkout))

        let prebuiltPlan = try plan()
        XCTAssertTrue(prebuiltPlan.runtimePrebuilt)
        XCTAssertEqual(prebuiltPlan.environment["VICTORY_SKIP_BUILD"], "1")
        XCTAssertEqual(prebuiltPlan.environment["VICTORY_RUNTIME_TARGET_DIR"], target.path)
        XCTAssertEqual(prebuiltPlan.environment["VICTORY_RUNTIME_MANIFEST"],
                       VXRuntimeManager.manifestURL(root: checkout).path)
        XCTAssertTrue(prebuiltPlan.runtimeDetail.contains("its Cargo build is skipped"))

        try Data("MZ changed".utf8).write(to: executable)
        let stale = try plan()
        XCTAssertFalse(stale.runtimePrebuilt)
        XCTAssertNil(stale.environment["VICTORY_SKIP_BUILD"])
        XCTAssertNil(stale.environment["VICTORY_RUNTIME_TARGET_DIR"])
        XCTAssertTrue(stale.runtimeDetail.contains("stale"))
    }

    func testAFaultTrackedTitleWithoutWideListsLeavesTheCacheUnsetForTheFirstRun() throws {
        try "VICTORY_FAULT_TRACKING=1\n".write(to: checkout.appendingPathComponent("tools/macos/sets/16gb.txt"),
                                                atomically: true, encoding: .utf8)
        let plan = try plan(environment: ["VICTORY_CACHE_DIR": "Z:\\stale"], titleID: "TITLE")
        XCTAssertFalse(plan.cacheApplied)
        XCTAssertNil(plan.environment["VICTORY_CACHE_DIR"])
        XCTAssertEqual(plan.cache?.identity.titleID, "TITLE")
    }

    func testWideStoreListsAreMigratedFromThePrefixBeforeTheIdentityCacheIsApplied() throws {
        try "VICTORY_FAULT_TRACKING=1\n".write(to: checkout.appendingPathComponent("tools/macos/sets/16gb.txt"),
                                                atomically: true, encoding: .utf8)
        let legacy = checkout.appendingPathComponent("target/wineprefix-play/drive_c/users/test/AppData/Local/victory/cache/wide",
                                                     isDirectory: true)
        try manager.createDirectory(at: legacy, withIntermediateDirectories: true)
        try Data().write(to: legacy.appendingPathComponent("b99f876b74d4a77f.txt"))

        let plan = try plan(titleID: "TITLE")
        XCTAssertTrue(plan.cacheApplied)
        XCTAssertEqual(plan.environment["VICTORY_CACHE_DIR"], plan.cache?.layout.windowsCachePath)
        let copied = try XCTUnwrap(plan.cache?.layout.cacheURL)
            .appendingPathComponent("wide/b99f876b74d4a77f.txt")
        XCTAssertTrue(manager.fileExists(atPath: copied.path))
    }

    func testAnIdentityCacheWithWideListsAppliesWithoutThePrefix() throws {
        try "VICTORY_FAULT_TRACKING=1\n".write(to: checkout.appendingPathComponent("tools/macos/sets/16gb.txt"),
                                                atomically: true, encoding: .utf8)
        let first = try plan(titleID: "TITLE")
        XCTAssertFalse(first.cacheApplied)
        let wide = try XCTUnwrap(first.cache?.layout.cacheURL).appendingPathComponent("wide", isDirectory: true)
        try manager.createDirectory(at: wide, withIntermediateDirectories: true)
        try Data().write(to: wide.appendingPathComponent("b99f876b74d4a77f.txt"))

        let second = try plan(titleID: "TITLE")
        XCTAssertTrue(second.cacheApplied)
        XCTAssertEqual(second.environment["VICTORY_CACHE_DIR"], second.cache?.layout.windowsCachePath)
    }

    func testThePlanCarriesTheRealTitleIdentityAndLeavesTheDataDirectoryAlone() throws {
        let plan = try plan(environment: ["VICTORY_DATA_DIR": "/saves"],
                            titleID: "PPSA01234", build: "01.002.000")
        XCTAssertEqual(plan.titleID, "PPSA01234")
        XCTAssertEqual(plan.cache?.identity.titleID, "PPSA01234")
        XCTAssertEqual(plan.cache?.identity.build, "01.002.000")
        XCTAssertTrue(plan.cache?.layout.cacheURL.path.contains("/PPSA01234/") ?? false)
        XCTAssertEqual(plan.environment["VICTORY_DATA_DIR"], "/saves")
    }

    /// GTA VI on an 8 GB Mac uses the memory ladder and the measured low-detail draws by default,
    /// because the checkout profile filled unified memory before the world loaded. This is a
    /// memory-safety choice, not a frame-rate claim; every other launch keeps the checkout baseline.
    func testGTAVIOnAnEightGigabyteMacDefaultsToTheMemoryLadder() throws {
        let plan = try plan(memory: 8 << 30, titleID: VXPlay.emptyAccountPickerTitleID)

        XCTAssertEqual(plan.performance.mode, .optimised)
        XCTAssertEqual(plan.environment["VICTORY_TEXTURE_HEAP_MB"], "16")
        XCTAssertEqual(plan.environment["VICTORY_TEXTURE_HEAP_SPARE"], "0")
        XCTAssertTrue(plan.performance.tuning.lowDetail)
        XCTAssertEqual(plan.environment["VICTORY_LEAVE_OUT"], VXTuning.lowDetailDraws)
        XCTAssertEqual(plan.environment["VICTORY_RENDER_SCALE"], "0.5")
        XCTAssertEqual(plan.environment["VICTORY_UPSCALER"], "6")
        XCTAssertTrue(plan.performance.summary.contains("16 MB texture heaps"),
                      plan.performance.summary)
        XCTAssertTrue(plan.performance.summary.contains("low-detail draws"),
                      plan.performance.summary)
    }

    func testGTAVIOnALargerMacStillDefaultsToCheckout() throws {
        let plan = try plan(memory: 16 << 30, titleID: VXPlay.emptyAccountPickerTitleID)

        XCTAssertEqual(plan.performance.mode, .checkout)
        XCTAssertEqual(plan.performance.profile, "checkout-default")
        XCTAssertNil(plan.environment["VICTORY_TEXTURE_HEAP_MB"])
        XCTAssertNil(plan.environment["VICTORY_LEAVE_OUT"])
    }

    func testGTAVIOnALargerMacWithTheOptimisedSideGetsLowDetail() throws {
        let plan = try plan(environment: ["VX_PERFORMANCE_MODE": "optimised"],
                            memory: 16 << 30, titleID: VXPlay.emptyAccountPickerTitleID)

        XCTAssertEqual(plan.performance.mode, .optimised)
        XCTAssertTrue(plan.performance.tuning.lowDetail)
        XCTAssertEqual(plan.environment["VICTORY_LEAVE_OUT"], VXTuning.lowDetailDraws)
    }

    func testGTAVIIgnoresLowDetailOffOnTheNormalOptimisedLaunch() throws {
        let plan = try plan(environment: ["VX_PERFORMANCE_MODE": "optimised",
                                          "VX_LOW_DETAIL": "0"],
                            titleID: VXPlay.emptyAccountPickerTitleID)

        XCTAssertTrue(plan.performance.tuning.lowDetail)
        XCTAssertEqual(plan.environment["VICTORY_LEAVE_OUT"], VXTuning.lowDetailDraws)
    }

    func testGTAVIWithASelectedSingleLeverDoesNotMixInLowDetail() throws {
        let plan = try plan(environment: ["VX_PERFORMANCE_MODE": "optimised"],
                            titleID: VXPlay.emptyAccountPickerTitleID,
                            lever: .writtenCache)

        XCTAssertFalse(plan.performance.tuning.lowDetail)
        XCTAssertNil(plan.environment["VICTORY_LEAVE_OUT"])
        XCTAssertEqual(plan.environment["VICTORY_WRITTEN_CACHE"], "1")
    }

    func testAnotherXboxTitleOnAnEightGigabyteMacStaysOnCheckout() throws {
        let plan = try plan(memory: 8 << 30, titleID: "XBXF0001")

        XCTAssertEqual(plan.performance.mode, .checkout)
        XCTAssertEqual(plan.performance.profile, "checkout-default")
        XCTAssertNil(plan.environment["VICTORY_TEXTURE_HEAP_MB"])
    }

    func testAnotherXboxTitleOnTheOptimisedSideDoesNotGetLowDetail() throws {
        let plan = try plan(environment: ["VX_PERFORMANCE_MODE": "optimised"],
                            titleID: "XBXF0001")

        XCTAssertFalse(plan.performance.tuning.lowDetail)
        XCTAssertNil(plan.environment["VICTORY_LEAVE_OUT"])
    }

    func testAnExplicitCheckoutChoiceWinsOnAnEightGigabyteGTAVIMac() throws {
        let environment = try plan(environment: ["VX_PERFORMANCE_MODE": "checkout"],
                                   memory: 8 << 30, titleID: VXPlay.emptyAccountPickerTitleID)
        XCTAssertEqual(environment.performance.mode, .checkout)
        XCTAssertNil(environment.environment["VICTORY_TEXTURE_HEAP_MB"])
        XCTAssertFalse(environment.performance.tuning.lowDetail)
        XCTAssertNil(environment.environment["VICTORY_LEAVE_OUT"])

        let stored = try plan(memory: 8 << 30, tuning: VXTuningState(mode: "checkout"),
                              titleID: VXPlay.emptyAccountPickerTitleID)
        XCTAssertEqual(stored.performance.mode, .checkout)
        XCTAssertNil(stored.environment["VICTORY_TEXTURE_HEAP_MB"])
        XCTAssertFalse(stored.performance.tuning.lowDetail)
        XCTAssertNil(stored.environment["VICTORY_LEAVE_OUT"])
    }

    /// The 8 GB ladder is applied on the optimised side only, and every value is one the runtime
    /// documents; the checkout side stays untouched.
    func testThe8GBProfileAddsTheDocumentedMemoryLadder() throws {
        let optimised = try plan(environment: ["VX_PERFORMANCE_MODE": "optimised"])
        XCTAssertEqual(optimised.environment["VICTORY_TEXTURE_HEAP_MB"], "16")
        XCTAssertEqual(optimised.environment["VICTORY_TEXTURE_HEAP_SPARE"], "0")
        XCTAssertEqual(optimised.environment["VICTORY_IDLE_RELEASE_S"], "30")
        XCTAssertEqual(optimised.environment["VICTORY_SHADER_ARENA_420MIB"], "1")
        XCTAssertEqual(optimised.environment["VICTORY_WRITTEN_CACHE"], "1")
        // The pipeline-ahead experiment is opt-in and not part of the automatic bundle.
        XCTAssertNil(optimised.environment["VICTORY_PIPELINE_AHEAD"])
        XCTAssertEqual(optimised.performance.tuning.textureHeapMB, 16)
        XCTAssertTrue(optimised.performance.summary.contains("16 MB texture heaps"), optimised.performance.summary)

        let checkout = try plan(environment: ["VX_PERFORMANCE_MODE": "checkout"],
                                titleID: VXPlay.emptyAccountPickerTitleID)
        XCTAssertNil(checkout.environment["VICTORY_TEXTURE_HEAP_MB"])
        XCTAssertNil(checkout.environment["VICTORY_WRITTEN_CACHE"])
    }

    func testTheStoredPerformanceSideSelectsTheNextLaunch() throws {
        let optimised = try plan(tuning: VXTuningState(mode: "optimised"))
        XCTAssertEqual(optimised.performance.mode, .optimised)
        XCTAssertEqual(optimised.environment["VICTORY_TEXTURE_HEAP_MB"], "16")

        let checkout = try plan(tuning: VXTuningState(mode: "checkout"))
        XCTAssertEqual(checkout.performance.mode, .checkout)

        // The environment is the explicit override, and a corrupt stored value is not a crash.
        let explicit = try plan(environment: ["VX_PERFORMANCE_MODE": "checkout"],
                                tuning: VXTuningState(mode: "optimised"))
        XCTAssertEqual(explicit.performance.mode, .checkout)
        let corrupt = try plan(tuning: VXTuningState(mode: "fast"))
        XCTAssertEqual(corrupt.performance.mode, .checkout)
    }

    func testAPersistedBudgetAndScaleWinOverTheAutomaticOnes() throws {
        let state = VXTuningState(gpuBudgetMB: 3_072, renderScale: 0.75, ramLow: 0.2, ramFree: 0.26)
        let plan = try plan(environment: ["VX_PERFORMANCE_MODE": "optimised"], tuning: state)
        XCTAssertEqual(plan.performance.gpuBudgetMB, 3_072)
        XCTAssertEqual(plan.environment["VICTORY_GPU_BUDGET_MB"], "3072")
        XCTAssertEqual(plan.environment["VICTORY_RENDER_SCALE"], "0.75")
        XCTAssertEqual(plan.environment["VICTORY_RAM_LOW"], "0.2")
        XCTAssertEqual(plan.environment["VICTORY_RAM_FREE"], "0.26")
    }

    func testAManualTuningValueAndTheLowDetailOptInWin() throws {
        let plan = try plan(environment: ["VX_PERFORMANCE_MODE": "optimised",
                                          "VICTORY_TEXTURE_HEAP_MB": "32",
                                          "VX_LOW_DETAIL": "1"])
        XCTAssertEqual(plan.environment["VICTORY_TEXTURE_HEAP_MB"], "32")
        XCTAssertEqual(plan.environment["VICTORY_LEAVE_OUT"], VXTuning.lowDetailDraws)
        XCTAssertEqual(plan.environment["VICTORY_RENDER_SCALE"], "0.5")
        XCTAssertTrue(plan.performance.summary.contains("low-detail draws"), plan.performance.summary)
    }

    func testCheckoutModeLeavesTheCheckoutDefaultsUntouched() throws {
        let plan = try plan()
        XCTAssertEqual(plan.performance.mode, .checkout)
        XCTAssertEqual(plan.performance.profile, "checkout-default")
        XCTAssertEqual(plan.performance.gpuBudgetMB, 0)
        XCTAssertNil(plan.environment["VICTORY_GPU_BUDGET_MB"])
        XCTAssertNil(plan.environment["WINEMSYNC"])
        XCTAssertNil(plan.environment["VICTORY_ASYNC_SUBMIT"])
        XCTAssertEqual(plan.environment["VICTORY_SET"], "16gb")
        XCTAssertEqual(plan.performance.summary, "checkout default · series-s · 8 GB Mac · D3DMetal")
    }

    func testAnUnknownPerformanceModeIsRefused() throws {
        XCTAssertThrowsError(try plan(environment: ["VX_PERFORMANCE_MODE": "fast"])) { error in
            XCTAssertEqual((error as? VXPlay.Failure)?.title, "No such VORTEX performance mode")
        }
    }

    func testPerformanceUsesVictorysMetalHostOnlyWhenItsWineDLLsExist() throws {
        let dlls = checkout.appendingPathComponent("target/wine-cx/lib/wine/x86_64-windows", isDirectory: true)
        try manager.createDirectory(at: dlls, withIntermediateDirectories: true)
        try Data("dll".utf8).write(to: dlls.appendingPathComponent("winemetal.dll"))
        try Data("dll".utf8).write(to: dlls.appendingPathComponent("victorymsc.dll"))
        let plan = try plan(environment: ["VX_PERFORMANCE_MODE": "optimised"], memory: 16 << 30)
        XCTAssertEqual(plan.performance.host, "metal")
        XCTAssertEqual(plan.environment["VICTORY_HOST"], "metal")
        XCTAssertEqual(plan.performance.gpuBudgetMB, 5120)
    }

    func testTheAutomaticGPUBudgetFollowsPhysicalMemory() throws {
        let optimised = ["VX_PERFORMANCE_MODE": "optimised"]
        XCTAssertEqual(try plan(environment: optimised, memory: 24 << 30).performance.gpuBudgetMB, 8704)
        XCTAssertEqual(try plan(environment: optimised, memory: 32 << 30).performance.gpuBudgetMB, 11776)
        XCTAssertEqual(try plan(environment: optimised, memory: 128 << 30).performance.gpuBudgetMB, 49152)
    }

    func testAnExplicitGPUHostAndBudgetWinAndAnUnknownHostIsRefused() throws {
        let chosen = try plan(environment: ["VX_PERFORMANCE_MODE": "optimised", "VICTORY_HOST": "d3d12", "VICTORY_GPU_BUDGET_MB": "4096"],
                              memory: 64 << 30)
        XCTAssertEqual(chosen.performance.host, "d3d12")
        XCTAssertEqual(chosen.performance.gpuBudgetMB, 4096)
        XCTAssertEqual(chosen.environment["VICTORY_GPU_BUDGET_MB"], "4096")
        XCTAssertFalse(chosen.performance.memorySaver)
        // 2,048 MB is documented to stop this title, so even an explicit lower value is raised
        // to the ladder's floor.
        XCTAssertEqual(try plan(environment: ["VX_PERFORMANCE_MODE": "optimised", "VICTORY_GPU_BUDGET_MB": "512"]).performance.gpuBudgetMB, 2_560)
        XCTAssertThrowsError(try plan(environment: ["VICTORY_HOST": "vulkan"])) { error in
            XCTAssertEqual((error as? VXPlay.Failure)?.title, "No such VORTEX GPU host")
        }
    }

    func testTheProfileFollowsMemoryAndAnExplicitProfileWins() throws {
        let small = try plan(memory: 16 << 30)
        XCTAssertEqual(small.profile, "16gb")
        XCTAssertEqual(small.console, "series-s")
        let large = try plan(memory: 64 << 30)
        XCTAssertEqual(large.profile, "m1max")
        XCTAssertEqual(large.console, "series-x")
        let chosen = try plan(memory: 64 << 30, profile: "24gb", console: "series-s")
        XCTAssertEqual(chosen.profile, "24gb")
        XCTAssertEqual(chosen.console, "series-s")
    }

    func testAnUnknownProfileListsTheSets() throws {
        XCTAssertThrowsError(try plan(profile: "8gb")) { error in
            let failure = error as? VXPlay.Failure
            XCTAssertEqual(failure?.title, "No such VORTEX profile")
            XCTAssertTrue(failure?.message.contains("16gb") ?? false)
        }
    }

    func testReadinessChecksEveryPrerequisiteAndListsWhatIsMissing() throws {
        let ready = VXPlay.readiness(executable: game, environment: [:], script: script,
                                          physicalMemory: 8 << 30, home: root, fileManager: manager,
                                          driverCacheURL: driverCache)
        XCTAssertTrue(ready.isReady, ready.summary)
        XCTAssertEqual(ready.items.count, 10)
        let storage = ready.items.first { $0.requirement == .storage }
        XCTAssertEqual(storage?.ready, true)
        XCTAssertTrue(storage?.detail.contains("free") ?? false)
        XCTAssertNotNil(ready.cache)
        XCTAssertTrue(ready.cache?.layout.cacheURL.path.hasPrefix(root.path) ?? false)
        XCTAssertEqual(ready.cache?.layout.titleID, "game")

        try manager.removeItem(at: checkout.appendingPathComponent("target/x86_64-pc-windows-gnullvm/release/victory.exe"))
        try manager.removeItem(at: game.deletingLastPathComponent().appendingPathComponent("appdata0.rpf"))
        let missing = VXPlay.readiness(executable: game, environment: [:], script: script,
                                            physicalMemory: 8 << 30, home: root, fileManager: manager,
                                            driverCacheURL: driverCache)
        XCTAssertFalse(missing.isReady)
        XCTAssertEqual(Set(missing.missing.map(\.requirement)), [.victory, .packages])
        XCTAssertTrue(missing.summary.contains("victory.exe"))
    }

    func testReadinessWarnsForGTAVIOnAnEightGBMac() throws {
        let ready = VXPlay.readiness(executable: game, titleID: "XBXF944C", environment: [:],
                                     script: script, physicalMemory: 8 << 30, home: root,
                                     fileManager: manager, driverCacheURL: driverCache)
        XCTAssertTrue(ready.isReady, ready.summary)
        XCTAssertTrue(ready.warning?.contains("8 GB") ?? false, ready.warning ?? "no warning")
        XCTAssertTrue(ready.warning?.contains("black screen") ?? false, ready.warning ?? "no warning")
    }

    func testANetworkVolumeIsAWarningThatStillAllowsPlay() {
        let share = VXPlay.Readiness(items: [
            .init(requirement: .storage, ready: false, detail: "the game dump is on a network volume"),
        ])
        XCTAssertFalse(share.isReady)
        XCTAssertTrue(share.blocksPlay)
        XCTAssertTrue(share.summary.contains("network"))
        let broken = VXPlay.Readiness(items: [
            .init(requirement: .wine, ready: false, detail: "no Wine under target/wine-cx"),
            .init(requirement: .storage, ready: false, detail: "the game dump is on a network volume"),
        ])
        XCTAssertFalse(broken.blocksPlay)
    }

    func testAMissingVictoryBinaryIsRefused() throws {
        try manager.removeItem(at: checkout.appendingPathComponent("target/x86_64-pc-windows-gnullvm/release/victory.exe"))
        XCTAssertThrowsError(try plan()) { error in
            let failure = error as? VXPlay.Failure
            XCTAssertEqual(failure?.title, "The VIctory runtime is not built")
            XCTAssertTrue(failure?.message.contains("setup.sh") ?? false)
        }
    }

    func testANestedLayoutNamesTheStagingNeed() throws {
        let flat = game.deletingLastPathComponent().appendingPathComponent("appdata0.rpf")
        let nested = game.deletingLastPathComponent().appendingPathComponent("Game")
        try manager.createDirectory(at: nested, withIntermediateDirectories: true)
        try manager.moveItem(at: flat, to: nested.appendingPathComponent("appdata0.rpf"))
        XCTAssertThrowsError(try plan()) { error in
            let failure = error as? VXPlay.Failure
            XCTAssertEqual(failure?.title, "The game packages are not flat")
            XCTAssertTrue(failure?.message.contains("staging") ?? false)
        }
    }

    func testANestedDumpIsStagedWithSymlinksAndBecomesReady() throws {
        let flat = game.deletingLastPathComponent().appendingPathComponent("appdata0.rpf")
        let nested = game.deletingLastPathComponent().appendingPathComponent("Game")
        try manager.createDirectory(at: nested, withIntermediateDirectories: true)
        try manager.moveItem(at: flat, to: nested.appendingPathComponent("appdata0.rpf"))
        let staged = try VXPlay.stageGameFiles(for: game, home: root, fileManager: manager)
        XCTAssertEqual(staged.resolvingSymlinksInPath(), game.resolvingSymlinksInPath())
        let stagedRPF = staged.deletingLastPathComponent().appendingPathComponent("appdata0.rpf")
        XCTAssertEqual(try stagedRPF.resourceValues(forKeys: [.isSymbolicLinkKey]).isSymbolicLink, true)
        XCTAssertEqual(stagedRPF.resolvingSymlinksInPath(), nested.appendingPathComponent("appdata0.rpf").resolvingSymlinksInPath())
        XCTAssertEqual(try Data(contentsOf: stagedRPF), Data("rpf".utf8))
        XCTAssertTrue(manager.fileExists(atPath: nested.appendingPathComponent("appdata0.rpf").path))
        let readiness = VXPlay.readiness(executable: game, environment: [:], script: script,
                                              physicalMemory: 8 << 30, home: root, fileManager: manager,
                                              driverCacheURL: driverCache)
        XCTAssertTrue(readiness.isReady, readiness.summary)
    }

    /// The play path has one owner for stage, readiness and plan: planning the nested dump is
    /// what stopped the second Play, so `preparePlay` must never hand `plan` that path.
    func testPreparePlayStagesANestedDumpAndReusesItsStage() throws {
        let flat = game.deletingLastPathComponent().appendingPathComponent("appdata0.rpf")
        let nested = game.deletingLastPathComponent().appendingPathComponent("Game")
        try manager.createDirectory(at: nested, withIntermediateDirectories: true)
        try manager.moveItem(at: flat, to: nested.appendingPathComponent("appdata0.rpf"))
        XCTAssertNil(VXPlay.stagedExecutable(for: game, home: root, fileManager: manager))
        XCTAssertThrowsError(try plan(game)) { error in
            XCTAssertEqual((error as? VXPlay.Failure)?.title, "The game packages are not flat")
        }

        let first = try VXPlay.preparePlay(executable: game, environment: [:], script: script,
                                           log: log, lock: lock, quit: quit,
                                           physicalMemory: 8 << 30, home: root, fileManager: manager,
                                           driverCacheURL: driverCache)
        XCTAssertNotEqual(first.game.deletingLastPathComponent(), game.deletingLastPathComponent())
        XCTAssertEqual(first.game.resolvingSymlinksInPath(), game.resolvingSymlinksInPath())
        XCTAssertEqual(first.source, game)
        XCTAssertEqual(first.cache?.layout.titleID, "game")

        XCTAssertNotNil(VXPlay.stagedExecutable(for: game, home: root, fileManager: manager))
        let second = try VXPlay.preparePlay(executable: game, environment: [:], script: script,
                                            log: log, lock: lock, quit: quit,
                                            physicalMemory: 8 << 30, home: root, fileManager: manager,
                                            driverCacheURL: driverCache)
        XCTAssertEqual(second.game, first.game)
    }

    func testALegacyStageIsUsedOnlyWhenItsLinksResolveToThisDump() throws {
        let flat = game.deletingLastPathComponent().appendingPathComponent("appdata0.rpf")
        let nested = game.deletingLastPathComponent().appendingPathComponent("Game")
        try manager.createDirectory(at: nested, withIntermediateDirectories: true)
        try manager.moveItem(at: flat, to: nested.appendingPathComponent("appdata0.rpf"))
        let legacy = root.appendingPathComponent("Library/Caches/Elvora/Victory/game-stage")
        try manager.createDirectory(at: legacy, withIntermediateDirectories: true)
        try manager.createSymbolicLink(at: legacy.appendingPathComponent(game.lastPathComponent),
                                       withDestinationURL: game)
        try manager.createSymbolicLink(at: legacy.appendingPathComponent("appdata0.rpf"),
                                       withDestinationURL: nested.appendingPathComponent("appdata0.rpf"))
        XCTAssertEqual(VXPlay.stagedExecutable(for: game, home: root, fileManager: manager)?.resolvingSymlinksInPath(),
                       game.resolvingSymlinksInPath())

        let other = root.appendingPathComponent("other/game/game_scarlett_master.exe")
        let otherNested = other.deletingLastPathComponent().appendingPathComponent("Game")
        try manager.createDirectory(at: otherNested, withIntermediateDirectories: true)
        try Data("MZ".utf8).write(to: other)
        try Data("other-rpf".utf8).write(to: otherNested.appendingPathComponent("appdata0.rpf"))
        XCTAssertNil(VXPlay.stagedExecutable(for: other, home: root, fileManager: manager))
        XCTAssertNil(VXPlay.stagedExecutable(for: other, home: root, fileManager: manager))
    }

    func testAMixedLegacyStageIsRefused() throws {
        let flat = game.deletingLastPathComponent().appendingPathComponent("appdata0.rpf")
        let nested = game.deletingLastPathComponent().appendingPathComponent("Game")
        try manager.createDirectory(at: nested, withIntermediateDirectories: true)
        try manager.moveItem(at: flat, to: nested.appendingPathComponent("appdata0.rpf"))
        let legacy = root.appendingPathComponent("Library/Caches/Elvora/Victory/game-stage")
        try manager.createDirectory(at: legacy, withIntermediateDirectories: true)
        try manager.createSymbolicLink(at: legacy.appendingPathComponent(game.lastPathComponent),
                                       withDestinationURL: game)
        try manager.createSymbolicLink(at: legacy.appendingPathComponent("appdata0.rpf"),
                                       withDestinationURL: nested.appendingPathComponent("appdata0.rpf"))
        let outside = root.appendingPathComponent("outside-package.rpf")
        try Data("outside".utf8).write(to: outside)
        try manager.createSymbolicLink(at: legacy.appendingPathComponent("mixed.rpf"),
                                       withDestinationURL: outside)
        XCTAssertNil(VXPlay.stagedExecutable(for: game, home: root, fileManager: manager))
        XCTAssertNil(VXPlay.stagedExecutable(for: game, home: root, fileManager: manager))
    }

    func testSameNamedDumpsGetSeparateVerifiedStages() throws {
        let flat = game.deletingLastPathComponent().appendingPathComponent("appdata0.rpf")
        let nested = game.deletingLastPathComponent().appendingPathComponent("Game")
        try manager.createDirectory(at: nested, withIntermediateDirectories: true)
        try manager.moveItem(at: flat, to: nested.appendingPathComponent("appdata0.rpf"))
        let first = try VXPlay.stageGameFiles(for: game, home: root, fileManager: manager)

        let other = root.appendingPathComponent("other/game/game_scarlett_master.exe")
        let otherNested = other.deletingLastPathComponent().appendingPathComponent("Game")
        try manager.createDirectory(at: otherNested, withIntermediateDirectories: true)
        try Data("MZ".utf8).write(to: other)
        try Data("other-rpf".utf8).write(to: otherNested.appendingPathComponent("appdata0.rpf"))
        let second = try VXPlay.stageGameFiles(for: other, home: root, fileManager: manager)

        XCTAssertNotEqual(first.deletingLastPathComponent(), second.deletingLastPathComponent())
        XCTAssertEqual(first.resolvingSymlinksInPath(), game.resolvingSymlinksInPath())
        XCTAssertEqual(second.resolvingSymlinksInPath(), other.resolvingSymlinksInPath())
        XCTAssertNil(VXPlay.stagedExecutable(for: root.appendingPathComponent("elsewhere/game/game_scarlett_master.exe"),
                                                  home: root, fileManager: manager))
    }

    func testAnOldD3DMetalIsRefused() throws {
        let plist = checkout.appendingPathComponent("target/wine-cx/lib/external/D3DMetal.framework/Versions/A/Resources/Info.plist")
        let old = try PropertyListSerialization.data(fromPropertyList: ["CFBundleShortVersionString": "4.0b2"],
                                                     format: .xml, options: 0)
        try old.write(to: plist)
        XCTAssertThrowsError(try plan()) { error in
            XCTAssertEqual((error as? VXPlay.Failure)?.title, "D3DMetal is incomplete")
        }
    }

    func testAMissingWineNamesSetup() throws {
        try manager.removeItem(at: wine)
        XCTAssertThrowsError(try plan()) { error in
            let failure = error as? VXPlay.Failure
            XCTAssertEqual(failure?.title, "The runtime's Wine is not built")
            XCTAssertTrue(failure?.message.contains("setup.sh") ?? false)
        }
    }

    func testAnExplicitWineThatIsNotThereIsNotSilentlySkipped() throws {
        let missing = root.appendingPathComponent("not-wine")
        XCTAssertThrowsError(try plan(environment: ["WINE": missing.path])) { error in
            XCTAssertEqual((error as? VXPlay.Failure)?.title, "The Wine executable was not found")
        }
    }

    func testD3DMetalIsRequired() throws {
        try manager.removeItem(at: checkout.appendingPathComponent("target/wine-cx/lib/external/D3DMetal.framework"))
        XCTAssertThrowsError(try plan()) { error in
            let failure = error as? VXPlay.Failure
            XCTAssertEqual(failure?.title, "D3DMetal is missing")
            XCTAssertTrue(failure?.message.contains("Game Porting Toolkit") ?? false)
        }
    }

    func testTheGameMustBeOutsideTheCheckout() throws {
        let inside = checkout.appendingPathComponent("game.exe")
        try Data("MZ".utf8).write(to: inside)
        XCTAssertThrowsError(try plan(inside)) { error in
            XCTAssertEqual((error as? VXPlay.Failure)?.title, "The game folder is inside the runtime checkout")
        }
    }

    func testAnUnreadableTitleIsRefused() throws {
        try manager.removeItem(at: game)
        XCTAssertThrowsError(try plan()) { error in
            XCTAssertEqual((error as? VXPlay.Failure)?.title, "The Xbox title cannot be read")
        }
    }

    func testAMissingScriptNamesTheCheckout() throws {
        let other = root.appendingPathComponent("tools/macos/other.sh")
        XCTAssertThrowsError(try VXPlay.plan(executable: game, environment: [:], script: other, home: root,
                                                  fileManager: manager))
    }

    func testStatusReadsTheRuntimesMarkersAndFailures() throws {
        let text = """
        build          Series 1.0.2.1 (abc)
        console        series-s
        2026-12-05T23:09:49Z  INFO victory_gpu::host: selected host GPU backend backend="d3d12"
        title dll      msvcp140.dll
        title dll      vcruntime140.dll
        missing dlls   audio.dll, media.dll
        title exited with 3
        """
        try manager.createDirectory(at: log.deletingLastPathComponent(), withIntermediateDirectories: true)
        try text.write(to: log, atomically: true, encoding: .utf8)
        let status = VXPlay.status(log: log)
        XCTAssertEqual(status.build, "Series 1.0.2.1 (abc)")
        XCTAssertEqual(status.console, "series-s")
        XCTAssertEqual(status.host, "d3d12")
        XCTAssertEqual(status.titleDLLs, ["msvcp140.dll", "vcruntime140.dll"])
        XCTAssertEqual(status.missingDLLs, ["audio.dll", "media.dll"])
        XCTAssertEqual(status.titleExit, "3")
        XCTAssertTrue(status.summary.contains("title exited"))
        XCTAssertTrue(status.summary.contains("GPU d3d12"), status.summary)
        XCTAssertTrue(status.tail.contains { $0.contains("build") })
    }

    func testStatusReadsTheRuntimesOwnExitLine() throws {
        let text = """
        build          Series 1.0.2.1 (abc)
        2026-12-05T23:43:05Z  INFO victory_gpu::host: selected host GPU backend backend="d3d12"
        VIctory: quit: 0 audio stream(s) closed (0 capture), 0 threads ended, 2 ms; exiting with 0
        """
        try manager.createDirectory(at: log.deletingLastPathComponent(), withIntermediateDirectories: true)
        try text.write(to: log, atomically: true, encoding: .utf8)
        let status = VXPlay.status(log: log)
        XCTAssertEqual(status.titleExit, "0")
        XCTAssertEqual(status.summary, "The title exited (0). GPU d3d12.")
    }

    func testStatusReadsAGPUOutOfMemoryStop() throws {
        let text = """
        build          Series 1.0.2.1 (abc)
        [DoExecute_block_invoke:1347][ERROR] ExecuteCL MTL4 completion error: Error Domain=MTL4CommandQueueErrorDomain Code=3 "Insufficient Memory (00000008:kIOGPUCommandBufferCallbackErrorOutOfMemory)"
        VIctory: host GPU failure: the host queue stopped running work, and a new queue does not run it either
        """
        try manager.createDirectory(at: log.deletingLastPathComponent(), withIntermediateDirectories: true)
        try text.write(to: log, atomically: true, encoding: .utf8)
        let status = VXPlay.status(log: log)
        XCTAssertEqual(status.gpuFailure, .outOfMemory)
        XCTAssertNil(status.titleExit)
        XCTAssertEqual(status.summary, "The GPU ran out of memory.")
    }

    func testStatusReadsAGPUQueueStopWithoutClaimingTheTitleRanOutOfMemory() throws {
        let text = """
        build          Series 1.0.2.1 (abc)
        VIctory: host GPU failure: the host queue stopped running work, and a new queue does not run it either
        """
        try manager.createDirectory(at: log.deletingLastPathComponent(), withIntermediateDirectories: true)
        try text.write(to: log, atomically: true, encoding: .utf8)
        let status = VXPlay.status(log: log)
        XCTAssertEqual(status.gpuFailure, .stoppedQueue)
        XCTAssertEqual(status.summary, "The GPU stopped running the title.")
    }

    func testStatusDoesNotCallAnOrdinaryStopAGPUOutOfMemoryStop() throws {
        let text = """
        build          Series 1.0.2.1 (abc)
        VIctory: quit: 0 audio stream(s) closed (0 capture), 0 threads ended, 2 ms; exiting with 0
        """
        try manager.createDirectory(at: log.deletingLastPathComponent(), withIntermediateDirectories: true)
        try text.write(to: log, atomically: true, encoding: .utf8)
        let status = VXPlay.status(log: log)
        XCTAssertNil(status.gpuFailure)
        XCTAssertEqual(status.titleExit, "0")
    }

    func testGTAVIOnEightGBGetsAMemoryWarningBeforeLaunch() {
        XCTAssertNotNil(VXPlay.memoryWarning(titleID: "XBXF944C", memory: 8 << 30))
        XCTAssertNil(VXPlay.memoryWarning(titleID: "XBXF944C", memory: 16 << 30))
        XCTAssertNil(VXPlay.memoryWarning(titleID: "XBXF0001", memory: 8 << 30))
    }

    func testStatusShowsTheGPUTheRuntimeSelected() throws {
        let text = """
        build          Series 1.0.2.1 (abc)
        2026-12-05T23:09:49Z  INFO victory_gpu::host: selected host GPU backend backend="d3d12"
        """
        try manager.createDirectory(at: log.deletingLastPathComponent(), withIntermediateDirectories: true)
        try text.write(to: log, atomically: true, encoding: .utf8)
        let status = VXPlay.status(log: log)
        XCTAssertEqual(status.host, "d3d12")
        XCTAssertTrue(status.summary.contains("GPU d3d12"), status.summary)
    }

    func testStartFailsBeforeLaunchWhenTheAccountKeyFileCannotBeCreated() throws {
        let blocker = root.appendingPathComponent("key-blocker")
        try Data("not a directory".utf8).write(to: blocker)
        let keys = blocker.appendingPathComponent("account.keys")
        let plan = try self.plan(accountKeys: keys)
        XCTAssertThrowsError(try VXPlay.start(plan))
    }

    func testOnlyTheEmptyPickerTitleAsksForTheAccountKey() {
        XCTAssertTrue(VXPlay.selectsOnlyPlayer(titleID: "XBXF944C"))
        XCTAssertTrue(VXPlay.selectsOnlyPlayer(titleID: "xbxf944c"))
        XCTAssertFalse(VXPlay.selectsOnlyPlayer(titleID: "XBXF0001"))
        XCTAssertFalse(VXPlay.selectsOnlyPlayer(titleID: nil))
    }

    func testAnAccountKeyFileIsHandedToTheRuntimeAsAWindowsPath() throws {
        let keys = root.appendingPathComponent("state/account.keys")
        let planned = try plan(accountKeys: keys)
        XCTAssertEqual(planned.accountKeys, keys)
        XCTAssertEqual(planned.environment["VICTORY_KEYS_FILE"],
                       "Z:" + keys.path.replacingOccurrences(of: "/", with: "\\"))
    }

    func testACallersOwnKeyFileIsNeverJoinedByTheAccountPicker() throws {
        let keys = root.appendingPathComponent("state/account.keys")
        let planned = try plan(environment: ["VICTORY_KEYS_FILE": "Z:\\their.keys"], accountKeys: keys)
        XCTAssertNil(planned.accountKeys)
        XCTAssertEqual(planned.environment["VICTORY_KEYS_FILE"], "Z:\\their.keys")
        XCTAssertFalse(VXPlay.confirmDefaultPlayer(planned))
    }

    func testConfirmingThePlayerWritesOneCompleteEnterLine() throws {
        let keys = root.appendingPathComponent("state/account.keys")
        try manager.createDirectory(at: keys.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data().write(to: keys)
        let planned = try plan(accountKeys: keys)
        XCTAssertTrue(VXPlay.confirmDefaultPlayer(planned))
        XCTAssertEqual(try String(contentsOf: keys, encoding: .utf8), "Enter\n")
        XCTAssertTrue(VXPlay.confirmDefaultPlayer(planned))
        XCTAssertEqual(try String(contentsOf: keys, encoding: .utf8), "Enter\nEnter\n")
    }

    func testTheCrashLogIsFoundUnderThePrefix() throws {
        let crash = root.appendingPathComponent("prefix/drive_c/users/me/AppData/Local/victory/data/00000000/crashes.log")
        try manager.createDirectory(at: crash.deletingLastPathComponent(), withIntermediateDirectories: true)
        try "boom".write(to: crash, atomically: true, encoding: .utf8)
        XCTAssertEqual(VXPlay.crashLog(prefix: root.appendingPathComponent("prefix"))?.resolvingSymlinksInPath(),
                       crash.resolvingSymlinksInPath())
    }

    func testALongLogKeepsTheEarlyBuildMarker() throws {
        try manager.createDirectory(at: log.deletingLastPathComponent(), withIntermediateDirectories: true)
        var text = "build          Series 1.0.2.1 (abc)\nconsole        series-s\n"
        text += String(repeating: "noise\n", count: 80_000)
        text += "title exited with 0\n"
        try text.write(to: log, atomically: true, encoding: .utf8)
        let status = VXPlay.status(log: log)
        XCTAssertEqual(status.build, "Series 1.0.2.1 (abc)")
        XCTAssertEqual(status.console, "series-s")
        XCTAssertEqual(status.titleExit, "0")
    }

    func testACorruptLockFromACrashedRunIsReclaimed() throws {
        try manager.createDirectory(at: lock.deletingLastPathComponent(), withIntermediateDirectories: true)
        try "not json".write(to: lock, atomically: true, encoding: .utf8)
        let plan = try plan()
        let session = try VXPlay.start(plan, fileManager: manager)
        session.process.waitUntilExit()
        XCTAssertEqual(session.process.terminationStatus, 0)
    }

    func testStopKillsAChildThatIgnoresTheQuitFileBeforeReleasingTheLock() throws {
        let childPID = root.appendingPathComponent("state/child.pid")
        try manager.createDirectory(at: childPID.deletingLastPathComponent(), withIntermediateDirectories: true)
        try """
        #!/bin/sh
        sleep 30 &
        echo $! > "$VICTORY_CHILD_PID"
        while true; do sleep 1; done
        """.write(to: script, atomically: true, encoding: .utf8)
        try manager.setAttributes([.posixPermissions: 0o755], ofItemAtPath: script.path)

        let plan = try plan(environment: ["VICTORY_CHILD_PID": childPID.path])
        let session = try VXPlay.start(plan, fileManager: manager)
        let deadline = Date().addingTimeInterval(2)
        while !manager.fileExists(atPath: childPID.path), Date() < deadline { Thread.sleep(forTimeInterval: 0.05) }
        let child = Int32((try String(contentsOf: childPID, encoding: .utf8)).trimmingCharacters(in: .whitespacesAndNewlines)) ?? 0
        XCTAssertGreaterThan(child, 0)

        let outcome = VXPlay.stop(session, timeout: 0.2, fileManager: manager)
        XCTAssertTrue(outcome.exited)
        XCTAssertFalse(manager.fileExists(atPath: lock.path))
        XCTAssertNotEqual(kill(child, 0), 0, "the build/runtime child is gone")
    }

    func testStartTakesTheLockAndStopUsesTheQuitFile() throws {
        try """
        #!/bin/sh
        while [ ! -f "$VICTORY_QUIT_FILE" ]; do sleep 0.05; done
        echo stopped cleanly
        exit 0
        """.write(to: script, atomically: true, encoding: .utf8)
        try manager.setAttributes([.posixPermissions: 0o755], ofItemAtPath: script.path)

        let plan = try plan()
        let session = try VXPlay.start(plan, fileManager: manager)
        XCTAssertTrue(manager.fileExists(atPath: lock.path))
        XCTAssertThrowsError(try VXPlay.start(plan, fileManager: manager)) { error in
            XCTAssertEqual((error as? VXPlay.Failure)?.title, "VIctory is already running")
        }

        let outcome = VXPlay.stop(session, timeout: 5, fileManager: manager)
        XCTAssertFalse(outcome.forced)
        XCTAssertTrue(outcome.exited)
        XCTAssertFalse(manager.fileExists(atPath: quit.path))
        XCTAssertFalse(manager.fileExists(atPath: lock.path))
        let text = try String(contentsOf: log, encoding: .utf8)
        XCTAssertTrue(text.contains("stopped cleanly"))
    }
}
