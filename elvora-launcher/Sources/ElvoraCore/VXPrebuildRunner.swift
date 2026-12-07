import Darwin
import Foundation

/// The Rank 4 selected host-library prebuild. It invokes the runtime's real
/// `translate --cache --pipeline-selection` path with one verified pack archive, under the same
/// heavy-job lock, memory budget and cancellation used by the driver warm.
public enum VXPrebuildRunner {
    /// The runtime already accepts the one pack as a positional translate path. Passing the
    /// Swift-validated archive that way keeps the recorded cache identity valid for runtimes
    /// that predate the explicit `--pack-root` spelling; the runner never passes a folder or a
    /// second path. Newer runtimes enforce the same single-archive scope themselves.
    public static func arguments(manifestURL: URL, packRoot: URL,
                                 jobs: Int = VXPrebuildPolicy.maximumWorkers) -> [String] {
        [
            "translate",
            "--cache",
            "--pipeline-selection", VXPrepareRunner.windowsPath(manifestURL),
            "--jobs", String(min(max(1, jobs), VXPrebuildPolicy.maximumWorkers)),
            VXPrepareRunner.windowsPath(packRoot),
        ]
    }

    public static func run(plan: VXPlay.Plan,
                           manifest: VXManifest,
                           manifestURL: URL,
                           packRoot explicitPackRoot: URL? = nil,
                           logFolder: URL? = nil,
                           jobs: Int = VXPrebuildPolicy.maximumWorkers,
                           memoryLimitMB: Int = VXPrebuildPolicy.maximumResidentMB,
                           physicalMemoryBytes: UInt64 = ProcessInfo.processInfo.physicalMemory,
                           timeout: TimeInterval = VXPrebuildPolicy.defaultTimeout,
                           shouldCancel: @escaping () -> Bool = { false }) throws -> VXPrebuildResult {
        guard plan.cacheApplied, let cache = plan.cache else { throw VXPrebuildError.noCache }
        guard let source = plan.source else { throw VXPrebuildError.noPackRoot }
        let packRoot = explicitPackRoot ?? VXPrebuildPolicy.packRoot(for: plan)
        guard let packRoot else { throw VXPrebuildError.noPackRoot }
        let mode = VXPrepareRunner.mode(plan)
        let packBytes = try VXPrebuildPolicy.validate(packRoot: packRoot,
                                                       source: source,
                                                       manifest: manifest,
                                                       manifestURL: manifestURL,
                                                       cache: cache,
                                                       mode: mode)
        let pressure = VXMemoryTelemetry.pressureLevel()
        let pressureWorkers = VXPrebuildPolicy.workers(pressureLevel: pressure)
        let jobs = min(max(1, jobs), pressureWorkers)
        let memoryLimitMB = VXPrebuildPolicy.memoryLimitMB(requested: memoryLimitMB,
                                                           physicalMemoryBytes: physicalMemoryBytes)
        let cacheURL = cache.layout.cacheURL
        let started = Date()
        let token = "prebuild-\(UUID().uuidString)"
        try VXHeavyLock.acquire(plan.lockFile, token: token)
        var releaseLock = true
        defer { if releaseLock { VXHeavyLock.release(plan.lockFile, token: token) } }

        let backup: VXPrebuildBackup
        do {
            backup = try VXPrebuildBackupStore.make(cache: cacheURL, manifest: manifest, now: started)
        } catch {
            throw error
        }

        // Settle a pending library before measuring or launching. The runtime promotes
        // host-pipelines.next during startup; doing it here makes that state explicit, verified
        // and included in the backup instead of silently changing libraryBefore mid-run.
        let pendingBeforeRun = cacheURL.appendingPathComponent("pipelines/host-pipelines.next")
        var pendingLibraryPromoted = false
        if FileManager.default.fileExists(atPath: pendingBeforeRun.path) {
            guard VXPrebuildLibrary.verify(pendingBeforeRun) else {
                let rejected = URL(fileURLWithPath: backup.folder)
                    .appendingPathComponent("host-pipelines.next.rejected")
                try? FileManager.default.moveItem(at: pendingBeforeRun, to: rejected)
                throw VXPrebuildError.pendingLibraryInvalid(pendingBeforeRun.path)
            }
            do {
                let host = cacheURL.appendingPathComponent("pipelines/host-pipelines.bin")
                if FileManager.default.fileExists(atPath: host.path) {
                    _ = try FileManager.default.replaceItemAt(host, withItemAt: pendingBeforeRun,
                                                              backupItemName: nil, options: [])
                } else {
                    try FileManager.default.moveItem(at: pendingBeforeRun, to: host)
                }
                pendingLibraryPromoted = true
            } catch {
                throw VXPrebuildError.backupFailed("the verified pending host library could not be promoted: \(error.localizedDescription)")
            }
        }
        let libraryBefore = hostLibraryBytes(cacheURL)

        let folder = logFolder ?? plan.log.deletingLastPathComponent()
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let stamp = ISO8601DateFormatter().string(from: started)
            .replacingOccurrences(of: ":", with: "-")
        let log = folder.appendingPathComponent("prebuild-\(stamp)-\(UUID().uuidString.prefix(8)).log")
        FileManager.default.createFile(atPath: log.path, contents: nil)
        let handle = try FileHandle(forWritingTo: log)
        defer { try? handle.close() }

        let process = Process()
        process.executableURL = plan.script
        process.arguments = arguments(manifestURL: manifestURL, packRoot: packRoot, jobs: jobs)
        var environment = plan.environment
        // The prebuild's selection is the invocation itself. Inherited book/listing switches
        // must not turn this into a full-catalogue scan or a key-only run.
        environment.removeValue(forKey: "VICTORY_PIPELINE_BOOK")
        environment.removeValue(forKey: "VICTORY_PREBUILD_KEYS")
        process.environment = environment
        process.currentDirectoryURL = plan.workingDirectory
        process.standardOutput = handle
        process.standardError = handle

        var failure: String?
        var memory = VXMemorySampler(budgetMB: memoryLimitMB)
        do {
            try process.run()
        } catch {
            failure = "The prebuild process did not start: \(error.localizedDescription)"
        }

        if failure == nil {
            if let snapshot = VXMemoryTelemetry.sample(rootPID: process.processIdentifier) {
                memory.observe(snapshot)
            }
            let deadline = started.addingTimeInterval(max(1, timeout))
            var nextMemorySample = Date()
            while process.isRunning {
                if Date() >= nextMemorySample {
                    if let snapshot = VXMemoryTelemetry.sample(rootPID: process.processIdentifier) {
                        memory.observe(snapshot)
                    }
                    nextMemorySample = Date().addingTimeInterval(1)
                    if let stop = VXPrebuildPolicy.stopReason(memory,
                                                              pressureLevel: VXMemoryTelemetry.pressureLevel()) {
                        failure = stop
                        let survivor = VXPrepareRunner.terminateTree(process)
                        process.waitUntilExit()
                        if let survivor {
                            VXRunLock.write(plan.lockFile, pid: survivor, token: token)
                            releaseLock = false
                            failure = stop + " Process \(survivor) is still alive; the lock was retained."
                        }
                        break
                    }
                }
                if shouldCancel() {
                    failure = "The host prebuild was cancelled."
                    let survivor = VXPrepareRunner.terminateTree(process)
                    process.waitUntilExit()
                    if let survivor {
                        VXRunLock.write(plan.lockFile, pid: survivor, token: token)
                        releaseLock = false
                        failure = "The host prebuild was cancelled but process \(survivor) is still alive; the lock was retained."
                    }
                    break
                }
                if Date() >= deadline {
                    failure = "The host prebuild exceeded \(Int(timeout)) seconds."
                    let survivor = VXPrepareRunner.terminateTree(process)
                    process.waitUntilExit()
                    if let survivor {
                        VXRunLock.write(plan.lockFile, pid: survivor, token: token)
                        releaseLock = false
                        failure = "The host prebuild exceeded \(Int(timeout)) seconds and process \(survivor) is still alive; the lock was retained."
                    }
                    break
                }
                Thread.sleep(forTimeInterval: 0.25)
            }
            if failure == nil { process.waitUntilExit() }
        }
        if let snapshot = VXMemoryTelemetry.sample(rootPID: process.processIdentifier) {
            memory.observe(snapshot)
        }
        if failure == nil,
           let stop = VXPrebuildPolicy.stopReason(memory,
                                                 pressureLevel: VXMemoryTelemetry.pressureLevel()) {
            failure = stop + " The process had already exited."
        }
        if failure == nil, memory.sampleCount == 0 {
            failure = "The host prebuild finished without a memory sample; its budget is unverified."
        }

        let finished = Date()
        try? handle.synchronize()
        let text = (try? String(contentsOf: log, encoding: .utf8)) ?? ""
        let parsed = VXPrebuildParser.parse(text)
        let prebuiltIndex = cacheURL.appendingPathComponent("pipelines/prebuilt-pipelines.txt")
        let prebuiltIndexBytes = fileBytes(prebuiltIndex)
        // The runtime's index describes the whole host library, which may contain pipelines from
        // earlier manifests. Report only keys selected by this exact manifest.
        let selectedKeys = Set(manifest.keys.map { $0.lowercased() })
        let successfulKeyList = VXPrebuildIndex.keys(at: prebuiltIndex)
            .filter(selectedKeys.contains)
        let successfulKeys = successfulKeyList.count
        let status = process.terminationStatus
        if failure == nil, status != 0 {
            failure = "The host prebuild exited with status \(status)."
        }
        if failure == nil, parsed == nil {
            failure = VXPrebuildError.noOutput(log.path).localizedDescription
        }
        if failure == nil, let parsed, parsed.matched == 0 {
            failure = VXPrebuildError.noMatchedPipelines.localizedDescription
        }

        // The runtime maps its library and cannot rename over it, so it leaves the complete
        // replacement beside it as host-pipelines.next. Promote that file here only after the
        // process exited successfully and its seal/checksum verifies. A failed run's pending
        // file is moved into the verified backup folder so the next start cannot load it.
        let pending = cacheURL.appendingPathComponent("pipelines/host-pipelines.next")
        if FileManager.default.fileExists(atPath: pending.path) {
            if failure == nil, status == 0, parsed != nil, successfulKeys > 0,
               VXPrebuildLibrary.verify(pending) {
                do {
                    let host = cacheURL.appendingPathComponent("pipelines/host-pipelines.bin")
                    if FileManager.default.fileExists(atPath: host.path) {
                        _ = try FileManager.default.replaceItemAt(host, withItemAt: pending,
                                                                  backupItemName: nil, options: [])
                    } else {
                        try FileManager.default.moveItem(at: pending, to: host)
                    }
                    pendingLibraryPromoted = true
                } catch {
                    failure = "The verified pending host library could not be promoted: \(error.localizedDescription)"
                }
            } else {
                if failure == nil {
                    failure = VXPrebuildError.pendingLibraryInvalid(pending.path).localizedDescription
                }
                let rejected = URL(fileURLWithPath: backup.folder)
                    .appendingPathComponent("host-pipelines.next.rejected")
                try? FileManager.default.moveItem(at: pending, to: rejected)
            }
        }
        let libraryAfter = hostLibraryBytes(cacheURL)
        let succeeded = failure == nil && status == 0 && parsed != nil
            && (parsed?.matched ?? 0) > 0 && (parsed?.refused ?? 0) == 0
            && successfulKeys >= (parsed?.matched ?? 0)
            && memory.sampleCount > 0 && !memory.overBudget
        return VXPrebuildResult(
            manifestFingerprint: manifest.fingerprint,
            mode: mode,
            titleID: cache.identity.titleID,
            cacheIdentity: cache.identity.digest,
            packRoot: packRoot.path,
            packBytes: packBytes,
            selectedKeys: manifest.keys.count,
            requestedKeys: parsed?.requested ?? 0,
            matchedKeys: parsed?.matched ?? 0,
            unmatchedKeys: parsed?.unmatched ?? 0,
            alreadyPrebuilt: parsed?.alreadyPrebuilt ?? 0,
            loaded: parsed?.loaded ?? 0,
            newlyBuilt: parsed?.newlyBuilt ?? 0,
            refused: parsed?.refused ?? 0,
            excluded: parsed?.excluded ?? 0,
            duplicates: parsed?.duplicates ?? 0,
            unkeyable: parsed?.unkeyable ?? 0,
            libraryBytesBefore: libraryBefore,
            libraryBytesAfter: libraryAfter,
            prebuiltIndexBytes: prebuiltIndexBytes,
            successfulKeys: successfulKeys,
            successfulKeyList: successfulKeyList,
            prebuiltIndexPath: prebuiltIndex.path,
            pendingLibraryPromoted: pendingLibraryPromoted,
            backupPath: backup.folder,
            backupVerified: true,
            durationSeconds: parsed?.durationSeconds ?? finished.timeIntervalSince(started),
            peakResidentMB: memory.sampleCount > 0 ? memory.peakResidentMB : nil,
            peakFootprintMB: memory.sampleCount > 0 ? memory.peakFootprintMB : nil,
            peakSystemSwapUsedMB: memory.sampleCount > 0 ? memory.peakSystemSwapUsedMB : nil,
            pressureEvents: memory.sampleCount > 0 ? memory.pressureEvents : nil,
            memorySamples: memory.sampleCount > 0 ? memory.sampleCount : nil,
            memoryBudgetMB: memory.budgetMB,
            workerLimit: jobs,
            logPath: log.path,
            startedAt: started,
            finishedAt: finished,
            succeeded: succeeded,
            completed: parsed != nil,
            failure: failure
        )
    }

    private static func hostLibraryBytes(_ cache: URL) -> Int64? {
        fileBytes(cache.appendingPathComponent("pipelines/host-pipelines.bin"))
    }

    private static func fileBytes(_ url: URL) -> Int64? {
        guard let values = try? url.resourceValues(forKeys: [.fileSizeKey]),
              let size = values.fileSize else { return nil }
        return Int64(size)
    }
}
