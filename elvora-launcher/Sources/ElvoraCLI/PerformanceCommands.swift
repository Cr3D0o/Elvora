import ElvoraCore
import Foundation

/// The performance store is a local evidence log, not a settings database. These commands can
/// inspect it, compare two already-recorded series and import a run produced by an external
/// sampler. They never invent frame samples or mark a run as GTA VI without its source field.
func performanceList(context: Context) -> CLIOutcome {
    if context.options.has("vx") { return performanceVXList(context: context) }
    let runs = (try? PerformanceStore().load()) ?? []
    let detailed = context.options.has("detailed")
    let objects = runs.map { run -> [String: Any] in
        var value: [String: Any] = [
            "id": run.id.uuidString,
            "profile": run.profile,
            "source": run.source.rawValue,
            "samples": run.effectiveSamples.count,
            "warmup_seconds": run.warmupSeconds,
            "started_at": ISO8601DateFormatter().string(from: run.startedAt),
            "fingerprint": ["engine": run.fingerprint.engine.rawValue, "title_id": run.fingerprint.titleID,
                            "build": run.fingerprint.gameBuild, "scene": run.fingerprint.scene,
                            "input": run.fingerprint.input, "machine": run.fingerprint.machine,
                            "os": run.fingerprint.os],
        ]
        if detailed { value["notes"] = run.notes }
        return value
    }
    let human = objects.isEmpty ? "No performance runs recorded." : objects.map {
        "\($0["id"]!) · \($0["profile"]!) · \($0["source"]!) · \($0["samples"]!) samples"
    }.joined(separator: "\n")
    return CLIOutcome(data: ["runs": objects, "count": objects.count, "detailed": detailed], human: human)
}

func performanceCompare(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 2, "performance compare needs two run IDs with --vx, or a before and after profile")
    if context.options.has("vx") { return try performanceVXCompare(context: context) }
    let beforeProfile = context.arguments[0]
    let afterProfile = context.arguments[1]
    let runs = (try? PerformanceStore().load()) ?? []
    let before = runs.filter { $0.profile == beforeProfile }
    let after = runs.filter { $0.profile == afterProfile }
    guard let comparison = PerformanceLab.compare(before: before, after: after) else {
        throw CLIError.compatibility("The recorded runs have no usable frame samples for a comparison.")
    }
    let reasons = comparison.reasons.joined(separator: "; ")
    let data: [String: Any] = [
        "before_profile": beforeProfile, "after_profile": afterProfile,
        "before_runs": comparison.beforeRuns, "after_runs": comparison.afterRuns,
        "verdict": comparison.verdict.rawValue, "claimable": comparison.isClaimable,
        "reasons": comparison.reasons,
        "frame_time_delta_percent": comparison.frameTimeDeltaPercent,
        "fps_delta_percent": comparison.fpsDeltaPercent,
    ]
    let human = "\(beforeProfile) → \(afterProfile): \(comparison.verdict.rawValue)" +
        (reasons.isEmpty ? "" : " (\(reasons))") +
        " · p50 frame time \(String(format: "%.2f", comparison.frameTimeDeltaPercent))%"
    return CLIOutcome(data: data, human: human, exit: comparison.isClaimable ? 0 : 1)
}

func performanceImport(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "performance import needs a JSON file")
    let path = (context.arguments[0] as NSString).expandingTildeInPath
    guard FileManager.default.fileExists(atPath: path) else {
        throw CLIError.notFound("Performance run not found: \(path)")
    }
    try requireConfirmation(context, "Import performance run \(path)")
    let run = try PerformanceStore().importRun(from: URL(fileURLWithPath: path))
    let data: [String: Any] = ["run_id": run.id.uuidString, "profile": run.profile,
                                "source": run.source.rawValue, "samples": run.effectiveSamples.count,
                                "schema_version": run.schemaVersion]
    return CLIOutcome(data: data, human: "Imported \(run.id.uuidString) · \(run.profile) · \(run.effectiveSamples.count) samples")
}

/// Runs the one deliberate recording launch. The runtime book is enabled only here, and the
/// manifest is archived only when the title exited 0 without an OOM, stopped queue or crash.
func performanceRecord(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "performance record needs an Xbox game ID or title ID")
    let resolved = try resolveGame(context.arguments[0])
    guard let image = resolved.game.xbox else {
        throw CLIError.compatibility("\(resolved.game.name) has no Xbox executable to record.")
    }
    try requireConfirmation(context, "Record VORTEX pipeline selection for \(resolved.game.name)")
    let seconds = min(max(context.options.int("seconds") ?? 35, 5), 300)
    let plan = try VXPlay.preparePlay(executable: image.path,
                                      tuning: VXTuningStore().load(),
                                      titleID: resolved.game.titleID,
                                      build: resolved.game.version,
                                      recordPipelines: true)
    guard !plan.performance.ceilingProbe else {
        throw CLIError.compatibility("The persisted CPU ceiling probe is armed; turn it off before recording a pipeline manifest.")
    }
    let session = try VXPlay.start(plan)
    let deadline = Date().addingTimeInterval(Double(seconds))
    while Date() < deadline, session.process.isRunning {
        Thread.sleep(forTimeInterval: 0.25)
    }
    let stop = VXPlay.stop(session, timeout: 20)
    let status = try VXPlay.status(for: session)
    let log = session.plan.log
    let text: String
    do {
        text = try String(contentsOf: log, encoding: .utf8)
    } catch {
        throw CLIError.compatibility("The runtime log could not be read: \(error.localizedDescription)")
    }
    let signals = try VXRunSignals(logText: text, titleExit: status.titleExit)
    let clean = signals.isClean && !stop.forced && stop.exited && status.titleExit == "0"
    guard clean, plan.cacheApplied, let cache = plan.cache else {
        throw CLIError.compatibility("The recording run was not clean, so no manifest was archived. Verify the title exited 0; the log is \(log.path).")
    }
    let manifest = try VXManifestRecorder.archive(plan: plan,
                                                  build: resolved.game.version,
                                                  runToken: plan.runToken,
                                                  clean: true)
    guard let manifest else {
        throw CLIError.compatibility("The clean run produced no early-pipeline list; no manifest was archived.")
    }
    let json = manifestJSON(manifest, path: VXManifestStore().jsonURL(titleID: cache.identity.titleID,
                                                                       identity: cache.identity.digest,
                                                                       mode: manifest.mode).path)
        .merging(["game_id": resolved.game.id, "title_id": resolved.game.titleID,
                  "clean": clean, "log": log.path, "cache": cache.layout.cacheURL.path,
                  "seconds": seconds, "forced_stop": stop.forced]) { _, new in new }
    return CLIOutcome(data: json,
                      human: "Recorded \(manifest.keys.count) VORTEX pipeline key(s) from a clean run · \(manifest.shortFingerprint)")
}

/// Warms only the recorded selection. It never calls the host prebuild or `translate`, and its
/// result is persisted under the exact manifest fingerprint the runtime printed.
func performanceWarm(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "performance warm needs an Xbox game ID or title ID")
    let resolved = try resolveGame(context.arguments[0])
    guard let image = resolved.game.xbox else {
        throw CLIError.compatibility("\(resolved.game.name) has no Xbox executable to warm.")
    }
    try requireConfirmation(context, "Warm the recorded VORTEX selection for \(resolved.game.name)")
    let plan = try VXPlay.preparePlay(executable: image.path,
                                      tuning: VXTuningStore().load(),
                                      titleID: resolved.game.titleID,
                                      build: resolved.game.version)
    guard plan.cacheApplied, let cache = plan.cache else {
        throw CLIError.compatibility("This identity has no active wide-store lists yet; run it once cleanly before warming.")
    }
    let store = VXManifestStore()
    let mode = VXPrepareRunner.mode(plan)
    guard let manifest = try store.load(titleID: cache.identity.titleID,
                                        identity: cache.identity.digest,
                                        mode: mode) else {
        throw CLIError.compatibility("No recorded pipeline manifest exists for this exact cache identity and performance side.")
    }
    try VXWarmPolicy.validate(manifest)
    let limit = context.options.int("limit")
    let pressure = VXMemoryTelemetry.pressureLevel()
    let pressureWorkers = VXMemoryControl.warmWorkers(pressureLevel: pressure)
    let jobs = min(context.options.int("jobs") ?? pressureWorkers, pressureWorkers)
    let memoryLimit = context.options.int("memory-limit") ?? VXWarmPolicy.maximumWarmResidentMB
    let result = try VXPrepareRunner.run(plan: plan,
                                         manifest: manifest,
                                         manifestURL: store.textURL(titleID: cache.identity.titleID,
                                                                    identity: cache.identity.digest,
                                                                    mode: mode),
                                         driverCacheURL: cache.layout.driverCacheURL,
                                         jobs: jobs,
                                         limit: limit,
                                         again: context.options.has("again"),
                                         memoryLimitMB: memoryLimit,
                                         timeout: context.options.timeout ?? VXPrepareRunner.defaultTimeout)
    try VXWarmStore().record(result)
    var json = manifestJSON(manifest, path: store.jsonURL(titleID: cache.identity.titleID,
                                                           identity: cache.identity.digest,
                                                           mode: mode).path)
    json.merge(["game_id": resolved.game.id, "title_id": resolved.game.titleID,
                "runtime_fingerprint": result.runtimeFingerprint ?? NSNull(),
                "requested": result.requestedKeys, "known": result.selectedKnownKeys,
                "skipped": result.skippedKeys, "made": result.made, "bad": result.bad,
                "refused": result.refused, "crashed": result.crashed,
                "succeeded": result.succeeded, "completed": result.completed,
                "duration_seconds": result.durationSeconds,
                "driver_cache_before": result.driverCacheBytesBefore ?? NSNull(),
                "driver_cache_after": result.driverCacheBytesAfter ?? NSNull(),
                "driver_cache_growth": result.driverCacheGrowthBytes ?? NSNull(),
                "host_library_before": result.hostLibraryBytesBefore ?? NSNull(),
                "host_library_after": result.hostLibraryBytesAfter ?? NSNull(),
                "host_pipeline_built": result.hostPipelineBuilt,
                "peak_resident_mb": result.peakResidentMB ?? NSNull(),
                "peak_footprint_mb": result.peakFootprintMB ?? NSNull(),
                "peak_system_swap_used_mb": result.peakSystemSwapUsedMB ?? NSNull(),
                "pressure_events": result.pressureEvents ?? NSNull(),
                "memory_samples": result.memorySamples ?? NSNull(),
                "memory_budget_mb": result.memoryBudgetMB ?? NSNull(),
                "worker_limit": result.workerLimit ?? NSNull(),
                "driver_identity": result.driverIdentity ?? NSNull(),
                "manifest_version": result.manifestVersion ?? NSNull(),
                "current_fingerprint_bad": result.currentFingerprintBad ?? NSNull(),
                "foreign_fingerprint_entries": result.foreignFingerprintEntries ?? NSNull(),
                "malformed_ledger_lines": result.malformedLedgerLines ?? NSNull(),
                "ledger_verified": result.ledgerVerified ?? NSNull(),
                "log": result.logPath ?? NSNull()]) { _, new in new }
    let memory = result.peakResidentMB.map { String(format: "; peak RSS %.0f MB", $0) } ?? ""
    let human = "VORTEX selection warm: \(result.made) made, \(result.bad) bad in \(String(format: "%.1f", result.durationSeconds)) s"
        + (result.driverCacheGrowthBytes.map { "; driver cache \(byteText($0))" } ?? "")
        + (result.hostPipelineBuilt ? "; HOST LIBRARY CHANGED" : "; host library unchanged")
        + memory
    return boundedJobOutcome(data: json, human: human,
                             succeeded: result.succeeded, failure: result.failure)
}

/// A bounded runtime job that was stopped by its wall-clock limit gets the documented timeout
/// code and an error envelope, not a successful response with a misleading zero exit. Any other
/// failed job also gets a non-nil error envelope with the general-failure `JOB_FAILED` code and
/// exit 1. The result data is still carried so the partial run can be inspected.
func boundedJobOutcome(data: Any, human: String, succeeded: Bool,
                       failure: String?) -> CLIOutcome {
    if !succeeded {
        if let failure, isTimeoutFailure(failure) {
            return CLIOutcome(data: data, human: human, error: CLIError.timeout(failure), exit: 7)
        }
        return CLIOutcome(data: data, human: human,
                          error: CLIError.jobFailed(failure ?? "The job did not succeed."), exit: 1)
    }
    return CLIOutcome(data: data, human: human, exit: 0)
}

private func isTimeoutFailure(_ failure: String) -> Bool {
    let text = failure.lowercased()
    return text.contains("exceeded") && text.contains("second")
}

/// Prebuilds only the recorded host pipeline selection from one verified shader archive. This is
/// deliberately separate from `performance warm`: the driver cache and the host library are
/// different caches and are never mixed in one result.
func performancePrebuild(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "performance prebuild needs an Xbox game ID or title ID")
    let resolved = try resolveGame(context.arguments[0])
    guard let image = resolved.game.xbox else {
        throw CLIError.compatibility("\(resolved.game.name) has no Xbox executable to prebuild.")
    }
    try requireConfirmation(context, "Prebuild the recorded VORTEX host-pipeline selection for \(resolved.game.name)")
    let plan = try VXPlay.preparePlay(executable: image.path,
                                      tuning: VXTuningStore().load(),
                                      titleID: resolved.game.titleID,
                                      build: resolved.game.version)
    guard plan.cacheApplied, let cache = plan.cache else {
        throw CLIError.compatibility("This identity has no active cache; host prebuild was not started.")
    }
    let store = VXManifestStore()
    let mode = VXPrepareRunner.mode(plan)
    guard let manifest = try store.load(titleID: cache.identity.titleID,
                                        identity: cache.identity.digest,
                                        mode: mode) else {
        throw CLIError.compatibility("No recorded pipeline manifest exists for this exact cache identity and performance side.")
    }
    guard let packRoot = try VXPrebuildPolicy.packRoot(for: plan) else {
        throw CLIError.compatibility("No regular Game/shaders.rpf exists beside the original title executable; host prebuild was not started.")
    }
    let pressure = VXMemoryTelemetry.pressureLevel()
    let jobs = min(context.options.int("jobs") ?? VXPrebuildPolicy.workers(pressureLevel: pressure),
                   VXPrebuildPolicy.workers(pressureLevel: pressure))
    let memoryLimit = context.options.int("memory-limit") ?? VXPrebuildPolicy.maximumResidentMB
    let result = try VXPrebuildRunner.run(plan: plan,
                                          manifest: manifest,
                                          manifestURL: store.textURL(titleID: cache.identity.titleID,
                                                                     identity: cache.identity.digest,
                                                                     mode: mode),
                                          packRoot: packRoot,
                                          jobs: jobs,
                                          memoryLimitMB: memoryLimit,
                                          timeout: context.options.timeout ?? VXPrebuildPolicy.defaultTimeout)
    try VXPrebuildStore().record(result)
    var json = manifestJSON(manifest, path: store.jsonURL(titleID: cache.identity.titleID,
                                                           identity: cache.identity.digest,
                                                           mode: mode).path)
    json.merge(["game_id": resolved.game.id, "title_id": resolved.game.titleID,
                "requested": result.requestedKeys, "selected": result.selectedKeys,
                "matched": result.matchedKeys, "unmatched": result.unmatchedKeys,
                "already_prebuilt": result.alreadyPrebuilt, "loaded": result.loaded,
                "newly_built": result.newlyBuilt, "refused": result.refused,
                "excluded": result.excluded, "duplicates": result.duplicates,
                "unkeyable": result.unkeyable,
                "matched_fraction": result.matchedFraction ?? NSNull(),
                "pack_root": result.packRoot, "pack_bytes": result.packBytes,
                "library_before": result.libraryBytesBefore ?? NSNull(),
                "library_after": result.libraryBytesAfter ?? NSNull(),
                "successful_keys": result.successfulKeys ?? NSNull(),
                "successful_key_list": result.successfulKeyList ?? NSNull(),
                "prebuilt_index": result.prebuiltIndexPath ?? NSNull(),
                "pending_library_promoted": result.pendingLibraryPromoted,
                "partial": result.partial,
                "status": result.effectiveStatus.rawValue,
                "prebuilt_index_bytes": result.prebuiltIndexBytes ?? NSNull(),
                "backup": result.backupPath ?? NSNull(), "backup_verified": result.backupVerified,
                "duration_seconds": result.durationSeconds,
                "peak_resident_mb": result.peakResidentMB ?? NSNull(),
                "peak_footprint_mb": result.peakFootprintMB ?? NSNull(),
                "peak_system_swap_used_mb": result.peakSystemSwapUsedMB ?? NSNull(),
                "pressure_events": result.pressureEvents ?? NSNull(),
                "memory_samples": result.memorySamples ?? NSNull(),
                "memory_budget_mb": result.memoryBudgetMB,
                "worker_limit": result.workerLimit,
                "succeeded": result.succeeded, "completed": result.completed,
                "failure": result.failure ?? NSNull(), "log": result.logPath]) { _, new in new }
    let memory = result.peakResidentMB.map { String(format: "; peak RSS %.0f MB", $0) } ?? ""
    let human = "VORTEX host prebuild: \(result.matchedKeys)/\(result.requestedKeys) matched, "
        + "\(result.successfulKeys ?? 0) successful, \(result.newlyBuilt) newly built, "
        + "\(result.alreadyPrebuilt) already prebuilt, \(result.refused) refused "
        + "in \(String(format: "%.1f", result.durationSeconds)) s"
        + "; library \(byteText(result.libraryBytesBefore ?? 0)) → \(byteText(result.libraryBytesAfter ?? 0))"
        + memory + (result.effectiveStatus == .succeeded ? "" : "; \(result.effectiveStatus.rawValue.uppercased())")
    return boundedJobOutcome(data: json, human: human,
                             succeeded: result.isComplete, failure: result.failure)
}

/// A prepared launch: no pipeline booking, the same identity cache, and the runtime's own first
/// frame attached to the exact manifest's warm result.
func performancePlay(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "performance play needs an Xbox game ID or title ID")
    let resolved = try resolveGame(context.arguments[0])
    guard let image = resolved.game.xbox else {
        throw CLIError.compatibility("\(resolved.game.name) has no Xbox executable to play.")
    }
    try requireConfirmation(context, "Launch the prepared VORTEX run for \(resolved.game.name)")
    let seconds = min(max(context.options.int("seconds") ?? 30, 5), 300)
    let lever: VXMemoryLever?
    if let raw = context.options.value("lever") {
        guard let parsed = VXMemoryLever(rawValue: raw) else {
            throw CLIError.invalidArguments("--lever must be one of " + VXMemoryLever.allCases.map(\.rawValue).joined(separator: ", "))
        }
        lever = parsed
    } else {
        lever = nil
    }
    let tuning = VXTuningStore().load()
    let scene: VXScene
    if let raw = context.options.value("scene") {
        guard let parsed = VXScene.named(raw) else {
            throw CLIError.invalidArguments("--scene must be gameplay, menu, loading, benchmark, other or unknown")
        }
        scene = parsed
    } else {
        scene = tuning.scene ?? .unknown
    }
    // GTA VI's first screen is its account picker, and VORTEX exposes one offline local user.
    // Give the run a fresh key file so the launcher can confirm that one player with Enter.
    let accountKeys = !context.options.has("record") && VXPlay.selectsOnlyPlayer(titleID: resolved.game.titleID)
        ? FileManager.default.temporaryDirectory
            .appendingPathComponent("Elvora", isDirectory: true)
            .appendingPathComponent("vx-account-\(UUID().uuidString).keys")
        : nil
    let plan = try VXPlay.preparePlay(executable: image.path,
                                      tuning: tuning,
                                      titleID: resolved.game.titleID,
                                      build: resolved.game.version,
                                      scene: scene,
                                      accountKeys: accountKeys,
                                      lever: lever)
    guard !plan.performance.ceilingProbe else {
        throw CLIError.compatibility("The persisted CPU ceiling probe is armed; a ceiling launch has no representative first frame.")
    }
    guard plan.cacheApplied, let cache = plan.cache else {
        throw CLIError.compatibility("This identity has no active cache; the prepared launch was not started.")
    }
    let manifestStore = VXManifestStore()
    let mode = VXPrepareRunner.mode(plan)
    let manifest = try manifestStore.load(titleID: cache.identity.titleID,
                                          identity: cache.identity.digest,
                                          mode: mode)
    let warmStore = VXWarmStore()
    let recordEvidence = context.options.has("record")
    let evidenceBaseline = VXEvidenceCollector.baseline(plan: plan)
    let startedAt = Date()
    let session = try VXPlay.start(plan)
    var memory = VXMemorySampler(budgetMB: 8_192)
    var nextMemorySample = Date()
    var aheadPaused = false
    var logTail = VXLogTail()
    var userRequestedAt: Date?
    var playerConfirmed = false
    let deadline = Date().addingTimeInterval(Double(seconds))
    while Date() < deadline, session.process.isRunning {
        if Date() >= nextMemorySample {
            if let snapshot = VXMemoryTelemetry.sample(rootPID: session.process.processIdentifier) {
                memory.observe(snapshot)
                // The same control the app's watchdog uses: the first warning or critical notice
                // pauses ahead work for the rest of this run. It is never resumed in-run, because
                // a pressure episode is evidence to back off, not a signal to restart compiling.
                if plan.pipelineAhead.enabled, !aheadPaused, memory.pressureEvents > 0 {
                    do {
                        try VXPipelineAheadPolicy.setPaused(true, cacheURL: cache.cacheURL)
                        aheadPaused = true
                    } catch {
                        aheadPaused = false
                    }
                }
            }
            nextMemorySample = Date().addingTimeInterval(1)
        }
        if accountKeys != nil {
            _ = logTail.poll(plan.log)
            if logTail.sawUserRequest, userRequestedAt == nil { userRequestedAt = Date() }
            if let requested = userRequestedAt, !playerConfirmed,
               Date().timeIntervalSince(requested) >= VXPlay.accountPickerConfirmDelay,
               VXPlay.confirmDefaultPlayer(plan) {
                playerConfirmed = true
            }
        }
        Thread.sleep(forTimeInterval: 0.25)
    }
    if let snapshot = VXMemoryTelemetry.sample(rootPID: session.process.processIdentifier) {
        memory.observe(snapshot)
    }
    let stop = VXPlay.stop(session, timeout: 20)
    let elapsed = max(0, Date().timeIntervalSince(startedAt))
    let status = try VXPlay.status(for: session)
    let log = session.plan.log
    let text: String
    do {
        text = try String(contentsOf: log, encoding: .utf8)
    } catch {
        throw CLIError.compatibility("The runtime log could not be read: \(error.localizedDescription)")
    }
    // The report windows and runtime log evidence are parsed once, then shared by the optional
    // evidence archive and the output below. Warm/prebuild attach only when the baseline manifest
    // is exactly this run's manifest.
    let created = (try? log.resourceValues(forKeys: [.creationDateKey]))?.creationDate
    let logEvidence = try VXLogEvidence.read(logText: text, createdAt: created,
                                             titleExit: status.titleExit)
    let signals = logEvidence.signals
    let clean = signals.isClean && !stop.forced && stop.exited && status.titleExit == "0"
    let evidence = logEvidence.startup
    let parsedFrames = try VXFrameLog.parse(in: text)
    let frameSummary = try VXFrameLog.summarize(parsedFrames.samples,
                                                 warmupFrames: plan.warmupFrames,
                                                 unparsedFrameLines: parsedFrames.unparsed)
    var pipeline = logEvidence.pipeline ?? VXPipelineEvidence()
    let exactManifest = evidenceBaseline.manifest?.fingerprint
    pipeline.attach(warm: evidenceBaseline.warm.flatMap { $0.manifestFingerprint == exactManifest ? $0 : nil },
                    prebuild: evidenceBaseline.prebuild.flatMap { $0.manifestFingerprint == exactManifest ? $0 : nil })
    // A pause marker belongs to this run only. Clear it after every stop so a crash or a forced
    // stop cannot make the next prepared launch inherit background work that never resumes.
    VXPipelineAheadPolicy.clearPause(cacheURL: cache.cacheURL)
    _ = try VXManifestRecorder.attachStartup(plan: plan, startup: evidence,
                                             runToken: plan.runToken, clean: clean)
    let warmForReport = manifest.flatMap { (try? warmStore.load())?.result(for: $0) }
    let report = VXCache.report(cache: cache.layout.cacheURL, driver: cache.layout.driverCacheURL,
                                runtimeFingerprint: warmForReport?.runtimeFingerprint)
    var evidencePath: String?
    if recordEvidence, let frameSummary {
        let installedVersion = appVersion()
        let versions = VXEvidenceCollector.versions(
            plan: plan, statusBuild: status.build,
            appVersion: installedVersion == "not_installed" ? nil : installedVersion,
            appBuild: Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String,
            gameBuild: resolved.game.version)
        let system = VXSystemEvidence(
            peakResidentMB: memory.sampleCount > 0 ? memory.peakResidentMB : nil,
            peakFootprintMB: memory.sampleCount > 0 && memory.footprintSamples > 0 ? memory.peakFootprintMB : nil,
            peakSystemSwapUsedMB: memory.sampleCount > 0 ? memory.peakSystemSwapUsedMB : nil,
            pressureEvents: memory.sampleCount > 0 ? memory.pressureEvents : nil,
            peakPressureLevel: memory.sampleCount > 0 ? memory.highestPressureLevel : nil,
            memorySamples: memory.sampleCount > 0 ? memory.sampleCount : nil,
            medianGPUTimeMS: frameSummary.medianGPUMS,
            medianCopiesMBPerFrame: frameSummary.medianCopiesMBPerFrame,
            medianTexturesMBPerFrame: frameSummary.medianTexturesMBPerFrame,
            medianCopyBackMBPerFrame: frameSummary.medianCopiesBackMBPerFrame)
        var limitations: [String] = []
        if elapsed < VXABPolicy.minimumRunSeconds {
            limitations.append(String(format: "Run was %.0f s, below the protocol's 600 s; it is history, not a five-run A/B sample.", elapsed))
        }
        if !clean {
            limitations.append("Run was not clean (out-of-memory, stopped queue, crash, forced stop or a non-zero title exit); it is archived as evidence but excluded from the A/B history.")
        }
        if frameSummary.unparsedFrameLines > 0 {
            limitations.append("\(frameSummary.unparsedFrameLines) frame line(s) could not be parsed; they are counted, not treated as absent.")
        }
        let mode = plan.performance.mode.rawValue
            + (plan.performance.tuning.lowDetail ? "-lowdetail" : "")
            + (plan.performance.ceilingProbe ? "-ceiling" : "")
        let run = VXEvidenceCollector.makeRun(
            plan: plan, mode: mode,
            profile: plan.performance.mode == .optimised ? plan.profile : "checkout-default",
            build: status.build ?? "unknown", titleID: resolved.game.titleID,
            durationSeconds: elapsed, summary: frameSummary,
            frameSamples: parsedFrames.samples, baseline: evidenceBaseline,
            pipeline: pipeline.hasRuntimeCounters || pipeline.warmMade != nil || pipeline.prebuildNewlyBuilt != nil ? pipeline : nil,
            startup: evidence, pipelineAhead: evidence?.pipelineAhead,
            system: system, versions: versions, logPath: log.path,
            limitations: limitations)
        do {
            evidencePath = try VXEvidenceArchive().record(run).path
        } catch {
            limitations.append("The evidence archive could not be written: \(error.localizedDescription)")
        }
    }
    let ahead = evidence?.pipelineAhead
    var pipelineAheadJSON: [String: Any] = [
        "requested": plan.pipelineAhead.enabled || plan.performance.tuning.pipelineAhead,
        "status": plan.pipelineAhead.status.rawValue,
        "reason": plan.pipelineAhead.reason,
        "queue_limit": plan.pipelineAhead.queueLimit,
        "pause_file": plan.pipelineAhead.pauseFile.map { $0.path as Any } ?? NSNull(),
        "paused_for_pressure": aheadPaused,
        "summary": ahead.map { $0.summary as Any } ?? NSNull(),
    ]
    if let ahead {
        pipelineAheadJSON["admitted"] = ahead.admitted
        pipelineAheadJSON["started"] = ahead.started
        pipelineAheadJSON["completed"] = ahead.completed
        pipelineAheadJSON["failed"] = ahead.failed
        pipelineAheadJSON["reused"] = ahead.reused
        pipelineAheadJSON["skipped"] = ahead.skipped
        pipelineAheadJSON["paused"] = ahead.paused
        pipelineAheadJSON["pending"] = ahead.pending
        pipelineAheadJSON["first_use_cold"] = ahead.firstUseCold
        pipelineAheadJSON["first_use_waits"] = ahead.firstUseWaits
        pipelineAheadJSON["first_use_wait_ms"] = ahead.firstUseWaitMS
        pipelineAheadJSON["ahead_ready_first_use"] = ahead.aheadReadyFirstUse
        pipelineAheadJSON["ahead_waits"] = ahead.aheadWaits
        pipelineAheadJSON["ahead_wait_ms"] = ahead.aheadWaitMS
    } else {
        for key in ["admitted", "started", "completed", "failed", "reused", "skipped",
                    "paused", "pending", "first_use_cold", "first_use_waits", "first_use_wait_ms",
                    "ahead_ready_first_use", "ahead_waits", "ahead_wait_ms"] {
            pipelineAheadJSON[key] = NSNull()
        }
    }
    var data: [String: Any] = ["game_id": resolved.game.id, "title_id": resolved.game.titleID,
                               "log": log.path, "clean": clean,
                               "scene": scene.rawValue,
                               "duration_actual_seconds": elapsed,
                               "warmup_frames": plan.warmupFrames,
                               "evidence": evidencePath ?? NSNull(),
                               "title_exit": status.titleExit ?? NSNull(),
                               "forced_stop": stop.forced,
                               "manifest_fingerprint": manifest?.fingerprint ?? NSNull(),
                               "warm_ready": manifest.map { current in
                                   (try? warmStore.load())?.result(for: current)?.state(for: current) == .warm
                               } ?? false,
                               "pipeline_ahead": pipelineAheadJSON,
                               "driver_cache_bytes": report.driverBytes ?? NSNull(),
                               "lever": plan.performance.tuning.lever?.rawValue ?? NSNull(),
                               "tuning": plan.performance.tuning.summary,
                               "cache": report.detail,
                               "peak_resident_mb": memory.sampleCount > 0 ? memory.peakResidentMB : NSNull(),
                               "peak_footprint_mb": memory.sampleCount > 0 ? memory.peakFootprintMB : NSNull(),
                               "peak_system_swap_used_mb": memory.sampleCount > 0 ? memory.peakSystemSwapUsedMB : NSNull(),
                               "highest_pressure_level": memory.sampleCount > 0 ? memory.highestPressureLevel : NSNull(),
                               "pressure_events": memory.sampleCount > 0 ? memory.pressureEvents : NSNull(),
                               "memory_samples": memory.sampleCount > 0 ? memory.sampleCount : NSNull()]
    if let evidence {
        data["time_to_first_frame_seconds"] = evidence.timeToFirstFrameSeconds
        data["first_frame_times_ms"] = evidence.firstFrameTimesMS
    } else {
        data["time_to_first_frame_seconds"] = NSNull()
        data["first_frame_times_ms"] = []
    }
    let ttff = evidence.map { String(format: "%.2f", $0.timeToFirstFrameSeconds) } ?? "unavailable"
    let aheadText: String
    if let ahead {
        aheadText = "; pipeline ahead \(ahead.summary)"
    } else if plan.pipelineAhead.enabled {
        aheadText = "; pipeline ahead enabled but the runtime printed no summary"
    } else {
        aheadText = ""
    }
    let human = "Prepared VORTEX run: \(ttff) s to first frame; clean \(clean ? "yes" : "no"); driver cache \(byteText(report.driverBytes ?? 0))\(aheadText)."
    return CLIOutcome(data: data, human: human, exit: clean ? 0 : 1)
}

/// VX evidence is a separate record family from the imported `PerformanceStore`. `--vx` keeps
/// the old command's default behaviour intact while making the runtime's own runs inspectable.
func performanceVXList(context: Context) -> CLIOutcome {
    let detailed = context.options.has("detailed")
    let listing = VXEvidenceArchive().listing(limit: 500)
    var seen = Set<UUID>()
    var runs: [VXABRun] = []
    for document in listing.documents {
        guard seen.insert(document.run.id).inserted else { continue }
        runs.append(document.run)
    }
    for run in VXTuningStore().load().runs where seen.insert(run.id).inserted {
        runs.append(run)
    }
    runs.sort { $0.startedAt > $1.startedAt }
    let objects = runs.map { vxRunJSON($0, detailed: detailed) }
    let human = objects.isEmpty
        ? "No VORTEX evidence runs recorded."
        : objects.map { object in
            let scene = object["scene"] as? String ?? "unknown"
            let cache = object["cache_state"] as? String ?? "unknown"
            return "\(object["id"]!) · \(object["mode"]!) · \(scene) · \(cache) · p50 \(object["p50_ms"]!) ms"
        }.joined(separator: "\n")
    return CLIOutcome(data: ["runs": objects, "count": objects.count, "detailed": detailed,
                              "source": "vx", "corrupt_count": listing.corruptFiles.count,
                              "corrupt_files": listing.corruptFiles.map(\.lastPathComponent)],
                      human: listing.corruptFiles.isEmpty ? human
                          : human + "\n\(listing.corruptFiles.count) corrupt evidence file(s) were reported, not silently skipped.")
}

func performanceInspect(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "performance inspect needs a VORTEX evidence run ID (or unique prefix)")
    guard let document = vxEvidenceDocument(identifier: context.arguments[0]) else {
        throw CLIError.notFound("No VORTEX evidence run matches \(context.arguments[0]). Try `performance list --vx`.")
    }
    let run = document.run
    let human = "\(run.id.uuidString) · \(run.mode) · \(run.scene?.rawValue ?? "unknown") · "
        + "\(run.frames) report windows · p50 \(String(format: "%.2f", run.p50MS)) ms · "
        + "p99 \(run.p99MS.map { String(format: "%.2f", $0) } ?? "unavailable") ms · "
        + "\(document.rawFrameSamples.count) raw report sample(s) · \(document.limitations.count) limitation(s)"
    let data: [String: Any] = [
        "schema_version": document.schemaVersion,
        "format": document.format,
        "exported_at": ISO8601DateFormatter().string(from: document.exportedAt),
        "frame_time_basis": document.frameTimeBasis,
        "run": vxRunJSON(document.run, detailed: true),
        "raw_frame_samples": jsonObject(document.rawFrameSamples),
        "limitations": document.limitations,
    ]
    return CLIOutcome(data: data, human: human)
}

func performanceExport(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "performance export needs a VORTEX evidence run ID (or unique prefix)")
    guard let path = context.options.value("file") else {
        throw CLIError.invalidArguments("performance export needs --file <path> for the structured JSON document")
    }
    guard let document = vxEvidenceDocument(identifier: context.arguments[0]) else {
        throw CLIError.notFound("No VORTEX evidence run matches \(context.arguments[0]). Try `performance list --vx`.")
    }
    let url = URL(fileURLWithPath: (path as NSString).expandingTildeInPath)
    try document.write(to: url)
    let data: [String: Any] = ["run_id": document.run.id.uuidString,
                                "schema_version": document.schemaVersion,
                                "format": document.format,
                                "file": url.path,
                                "raw_frame_samples": document.rawFrameSamples.count,
                                "frame_time_basis": document.frameTimeBasis]
    return CLIOutcome(data: data, human: "Wrote \(document.format) v\(document.schemaVersion) for \(document.run.id.uuidString) to \(url.path)")
}

private func performanceVXCompare(context: Context) throws -> CLIOutcome {
    let beforeID = context.arguments[0]
    let afterID = context.arguments[1]
    guard let before = vxEvidenceDocument(identifier: beforeID)?.run,
          let after = vxEvidenceDocument(identifier: afterID)?.run else {
        throw CLIError.notFound("Both --vx arguments must name recorded VORTEX evidence runs.")
    }
    let comparison = VXRunComparisonPolicy.compare(before: before, after: after)
    var data = (jsonObject(comparison) as? [String: Any]) ?? [:]
    data["summary"] = comparison.summary
    return CLIOutcome(data: data, human: comparison.summary,
                      exit: comparison.verdict == .regression || comparison.verdict == .inconclusive ? 1 : 0)
}

private func vxEvidenceDocument(identifier: String) -> VXEvidenceDocument? {
    if let document = VXEvidenceArchive().find(identifier) { return document }
    let needle = identifier.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    guard !needle.isEmpty else { return nil }
    let run: VXABRun?
    if let exact = UUID(uuidString: needle) {
        run = VXTuningStore().load().runs.first { $0.id == exact }
    } else {
        run = VXTuningStore().load().runs.first { $0.id.uuidString.lowercased().hasPrefix(needle) }
    }
    return run.map { VXEvidenceDocument(run: $0) }
}

private func vxRunJSON(_ run: VXABRun, detailed: Bool) -> [String: Any] {
    var value: [String: Any] = [
        "id": run.id.uuidString,
        "evidence_kind": run.evidenceKind.rawValue,
        "mode": run.mode,
        "profile": run.profile,
        "title_id": run.titleID ?? NSNull(),
        "build": run.build,
        "started_at": ISO8601DateFormatter().string(from: run.startedAt),
        "duration_seconds": run.durationSeconds ?? NSNull(),
        "report_windows": run.frames,
        "p50_ms": run.p50MS,
        "p95_ms": run.p95MS,
        "p99_ms": run.p99MS ?? NSNull(),
        "max_ms": run.maxMS,
        "median_fps": run.medianFPS,
        "mean_fps": run.context?.frameSummary?.meanFPS ?? NSNull(),
        "one_percent_low_fps": run.onePercentLowFPS ?? NSNull(),
        "scene": run.scene?.rawValue ?? "unknown",
        "cache_applied": run.cacheApplied ?? NSNull(),
        "cache_state": run.cacheState?.rawValue ?? "unknown",
        "manifest_fingerprint": run.manifestFingerprint ?? NSNull(),
        "time_to_first_frame_seconds": run.timeToFirstFrameSeconds ?? NSNull(),
        "peak_rss_mb": run.peakResidentMB ?? NSNull(),
        "peak_footprint_mb": run.peakFootprintMB ?? NSNull(),
        "peak_swap_mb": run.peakSwapUsedMB ?? NSNull(),
        "pressure_events": run.pressureEvents ?? NSNull(),
        "pipeline": run.context?.pipeline?.summary ?? NSNull(),
        "optimisations": run.context?.optimisations ?? [:],
        "tuning_summary": run.context?.tuningSummary ?? NSNull(),
        "log": run.context?.logPath ?? NSNull(),
    ]
    if detailed {
        value["context"] = run.context.map { jsonObject($0) } ?? NSNull()
        value["limitations"] = run.context?.declaredLimitations ?? []
    }
    return value
}

private func manifestJSON(_ manifest: VXManifest, path: String) -> [String: Any] {
    ["manifest_path": path, "fingerprint": manifest.fingerprint,
     "keys": manifest.keys.count, "truncated": manifest.truncated,
     "mode": manifest.mode, "recorded_at": ISO8601DateFormatter().string(from: manifest.recordedAt),
     "source_run_token": manifest.sourceRunToken]
}

/// Reads the frame lines a finished VORTEX log carries. It records nothing and refuses a log without
/// the runtime's own frame report instead of summarising frames that were never measured.
func performanceFrames(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "performance frames needs a finished VORTEX log")
    let path = (context.arguments[0] as NSString).expandingTildeInPath
    let warmup = context.options.int("warmup") ?? VXFrameLog.defaultWarmupFrames
    let scene: VXScene?
    if let raw = context.options.value("scene") {
        guard let parsed = VXScene.named(raw) else {
            throw CLIError.invalidArguments("--scene must be gameplay, menu, loading, benchmark, other or unknown")
        }
        scene = parsed
    } else {
        scene = nil
    }
    let summary: VXFrameSummary
    let text: String
    do {
        summary = try VXFrameLog.read(path: path, warmupFrames: warmup)
        text = try String(contentsOfFile: path, encoding: .utf8)
    } catch let error as VXFrameLogError {
        throw error.isNotFound ? CLIError.notFound(error.message) : CLIError.compatibility(error.message)
    } catch {
        throw CLIError.compatibility("The VORTEX log could not be read: \(error.localizedDescription)")
    }
    let runtimeBuild = try VXFrameLog.runtimeBuild(in: text)
    let sceneValue = scene?.rawValue ?? "unknown"
    let limitations = [
        "Frame-only report: no per-identity cache snapshot or pipeline manifest was attached.",
        scene == nil ? "Scene was not recorded; this report is not gameplay evidence."
            : "Scene was supplied explicitly as \(sceneValue).",
    ]
    let data = summary.fields.merging([
        "log": path, "recorded": false, "evidence_scope": "frame-only",
        "scene": sceneValue, "runtime_log_build": runtimeBuild ?? NSNull(),
        "cache_identity": NSNull(), "manifest_fingerprint": NSNull(),
        "limitations": limitations,
    ]) { _, new in new }
    return CLIOutcome(data: data, human: (path as NSString).lastPathComponent
        + ": " + summary.report + " · scene \(sceneValue)"
        + (runtimeBuild.map { " · build \($0)" } ?? " · build not printed"))
}
