import Darwin
import Foundation

/// The bounded driver-cache warm. It runs `victory.sh warm --selection` in the same checkout
/// and environment as a VORTEX run, but it never starts the title and never calls the host-library
/// prebuild path.
public enum VXPrepareRunner {
    public static let defaultTimeout: TimeInterval = 30 * 60

    /// The manifest mode for this exact launch side. A ceiling probe changes what the title draws,
    /// so its selection is not a normal manifest.
    public static func mode(_ plan: VXPlay.Plan) -> String {
        plan.performance.mode.rawValue
            + (plan.performance.tuning.lowDetail ? "-lowdetail" : "")
    }

    /// The exact argv for a plan. Keeping this pure makes the command and the Windows path
    /// testable without launching Wine.
    public static func arguments(manifestURL: URL, jobs: Int, limit: Int, again: Bool = false) -> [String] {
        var arguments = [
            "warm",
            "--selection", windowsPath(manifestURL),
            "--jobs", String(min(max(1, jobs), VXWarmPolicy.maximumWorkers)),
            "--limit", String(min(max(1, limit), VXWarmPolicy.firstPassKeyLimit)),
        ]
        if again { arguments.append("--again") }
        return arguments
    }

    public static func windowsPath(_ url: URL) -> String {
        "Z:" + url.standardizedFileURL.path.replacingOccurrences(of: "/", with: "\\")
    }

    /// Run the warm synchronously. The process's stdout and stderr go to one log; the parser
    /// reads that log after exit. The lock is the same `plan.lockFile` used by Play, so a live
    /// title and a warm cannot overlap.
    public static func run(plan: VXPlay.Plan,
                           manifest: VXManifest,
                           manifestURL: URL,
                           driverCacheURL: URL? = nil,
                           logFolder: URL? = nil,
                           jobs: Int = VXWarmPolicy.maximumWorkers,
                           limit: Int? = nil,
                           again: Bool = false,
                           memoryLimitMB: Int = VXWarmPolicy.maximumWarmResidentMB,
                           physicalMemoryBytes: UInt64 = ProcessInfo.processInfo.physicalMemory,
                           timeout: TimeInterval = VXPrepareRunner.defaultTimeout,
                           shouldCancel: @escaping () -> Bool = { false }) throws -> VXWarmResult {
        try VXWarmPolicy.validate(manifest)
        guard plan.cacheApplied, let cache = plan.cache else {
            throw VXManifestError.cacheNotActive
        }
        let mode = Self.mode(plan)
        try VXWarmPolicy.validate(manifest, cache: cache, manifestURL: manifestURL, mode: mode)
        let cacheURL = cache.layout.cacheURL
        let jobs = jobs.clamped(to: 1...VXWarmPolicy.maximumWorkers)
        let memoryLimitMB = VXWarmPolicy.memoryLimitMB(requested: memoryLimitMB,
                                                       physicalMemoryBytes: physicalMemoryBytes)
        let limit = min(limit ?? VXWarmPolicy.limit(for: manifest), VXWarmPolicy.firstPassKeyLimit)
        let driver = driverCacheURL ?? cache.layout.driverCacheURL

        let before = VXCache.report(cache: cacheURL, driver: driver)
        let hostBefore = hostLibraryBytes(cacheURL)
        let started = Date()
        let token = "warm-\(UUID().uuidString)"
        try VXHeavyLock.acquire(plan.lockFile, token: token, kind: "warm")
        var releaseLock = true
        var lockPID = getpid()
        defer {
            if releaseLock { VXHeavyLock.release(plan.lockFile, pid: lockPID, token: token) }
        }

        let folder = logFolder ?? plan.log.deletingLastPathComponent()
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        // Bound the warm-log history by the same two-week age policy as run logs. This removes
        // old text logs only; it never touches a cache, a host pipeline library or a game file.
        VXSessionHygiene.pruneWarmLogs(in: folder)
        let stamp = ISO8601DateFormatter().string(from: started)
            .replacingOccurrences(of: ":", with: "-")
        let log = folder.appendingPathComponent("warm-\(stamp)-\(UUID().uuidString.prefix(8)).log")
        FileManager.default.createFile(atPath: log.path, contents: nil)
        let handle = try FileHandle(forWritingTo: log)
        defer { try? handle.close() }

        let process = Process()
        process.executableURL = plan.script
        process.arguments = arguments(manifestURL: manifestURL, jobs: jobs, limit: limit, again: again)
        var environment = plan.environment
        // Under Wine the Windows adapter version is zero; the runtime needs the launcher's
        // D3DMetal/host identity to scope its warm ledger to the actual driver boundary.
        environment["VICTORY_DRIVER_ID"] = cache.identity.driverIdentity
        process.environment = environment
        process.currentDirectoryURL = plan.workingDirectory
        process.standardOutput = handle
        process.standardError = handle
        var failure: String?
        var launched = false
        let initialPressureLevel = VXMemoryTelemetry.pressureLevel()
        var memory = VXMemorySampler(budgetMB: memoryLimitMB)
        do {
            try process.run()
            launched = true
            // Name the process that owns the cache, not just the launcher. If the launcher is
            // killed, the child and its descendants still keep the lock during a warm.
            lockPID = process.processIdentifier
            VXRunLock.write(plan.lockFile, pid: lockPID, token: token, kind: "warm")
        } catch {
            failure = "The warm process did not start: \(error.localizedDescription)"
        }

        if failure == nil {
            // Take one sample before the loop so a warm that finishes inside the first second still
            // has at least one real measurement for its budget decision.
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
                    if let stop = VXMemoryControl.shouldStop(memory,
                                                              pressureLevel: VXMemoryTelemetry.pressureLevel(),
                                                              initialPressureLevel: initialPressureLevel) {
                        failure = stop
                        let survivor = terminateTree(process)
                        process.waitUntilExit()
                        if let survivor {
                            lockPID = survivor
                            VXRunLock.write(plan.lockFile, pid: survivor, token: token, kind: "warm")
                            releaseLock = false
                            failure = stop + " Process \(survivor) is still alive; the lock was retained."
                        }
                        break
                    }
                }
                if shouldCancel() {
                    failure = "The warm was cancelled."
                    let survivor = terminateTree(process)
                    process.waitUntilExit()
                    if let survivor {
                        // Do not release the lock while a descendant can still write the cache.
                        // Name the survivor so the next warm refuses instead of starting beside it.
                        lockPID = survivor
                        VXRunLock.write(plan.lockFile, pid: survivor, token: token, kind: "warm")
                        releaseLock = false
                        failure = "The warm was cancelled but process \(survivor) is still alive; the lock was retained. Stop it before warming again."
                    }
                    break
                }
                if Date() >= deadline {
                    failure = "The warm exceeded \(Int(timeout)) seconds."
                    let survivor = terminateTree(process)
                    process.waitUntilExit()
                    if let survivor {
                        lockPID = survivor
                        VXRunLock.write(plan.lockFile, pid: survivor, token: token, kind: "warm")
                        releaseLock = false
                        failure = "The warm exceeded \(Int(timeout)) seconds and process \(survivor) is still alive; the lock was retained. Stop it before warming again."
                    }
                    break
                }
                Thread.sleep(forTimeInterval: 0.25)
            }
            if failure == nil { process.waitUntilExit() }
        }
        if launched, let snapshot = VXMemoryTelemetry.sample(rootPID: process.processIdentifier) {
            memory.observe(snapshot)
        }
        // A short or just-finished warm still has to obey the same final budget. Do not report
        // success just because the process exited before the next one-second loop check.
        if failure == nil,
           let stop = VXMemoryControl.shouldStop(memory,
                                                 pressureLevel: VXMemoryTelemetry.pressureLevel(),
                                                 initialPressureLevel: initialPressureLevel) {
            failure = stop + " The process had already exited."
        }
        if failure == nil, memory.sampleCount == 0 {
            failure = "The warm finished without a memory sample; its budget is unverified."
        }
        let finished = Date()
        // Make sure the log is flushed before parsing it.
        try? handle.synchronize()
        let text = (try? String(contentsOf: log, encoding: .utf8)) ?? ""
        let parsed = parseOutput(text)
        let after = VXCache.report(cache: cacheURL, driver: driver)
        let hostAfter = hostLibraryBytes(cacheURL)
        // Foundation raises an Objective-C exception when terminationStatus is read before a
        // failed launch. A missing or non-executable script must return a failed result instead
        // of aborting the launcher and leaving its lock behind.
        let status = Self.exitStatus(process, launched: launched)
        let ledger = parsed?.runtimeFingerprint.map {
            VXWarmLedger.read(cache: cacheURL, fingerprint: $0)
        }
        if failure == nil, let capability = Self.runtimeCapabilityFailure(parsed) {
            failure = capability
        }
        if failure == nil, let ledger, ledger.unreadable {
            failure = "The warm ledger exists but could not be read as text."
        }
        // A bad entry for a key outside this manifest belongs to another selection. It is
        // evidence, but it must not poison an otherwise complete warm for the keys we asked for.
        let selectedKeys = Set(manifest.keys.map { $0.lowercased() })
        let currentBad = ledger.map { $0.badKeys.intersection(selectedKeys).count }
        if failure == nil, let currentBad, currentBad > 0 {
            failure = "\(currentBad) selected pipeline(s) are recorded bad for this runtime fingerprint."
        }
        // A successful process that reports work but leaves no current done entry is not a
        // usable warm: an old runtime's legacy ledger, or a failed ledger write, must fail closed
        // instead of looking prepared on the next launch. A repeat warm that made nothing is
        // valid only when this fingerprint already has done entries.
        if failure == nil, let parsed {
            let done = ledger?.currentDone ?? 0
            if parsed.made ?? 0 > 0, done == 0 {
                failure = "The warm made \(parsed.made ?? 0) pipeline(s) but recorded no scoped done entries."
            } else if parsed.made == 0, parsed.requested ?? 0 > 0, done == 0 {
                failure = "The warm made no pipelines and recorded none for this fingerprint; "
                    + "the runtime may predate warm-ledger v\(Self.runtimeLedgerVersion)."
            }
        }
        let succeeded = failure == nil && status == 0 && parsed?.completed == true
            && memory.sampleCount > 0 && !memory.overBudget
            && parsed?.runtimeFingerprint?.isEmpty == false
            && (currentBad ?? 0) == 0
        let result = VXWarmResult(
            manifestFingerprint: manifest.fingerprint,
            runtimeFingerprint: parsed?.runtimeFingerprint,
            // A process stopped before it printed its selection did not request a measured set;
            // do not turn the command-line cap into an invented request count.
            requestedKeys: parsed?.requested ?? 0,
            knownKeys: parsed?.known ?? 0,
            skippedKeys: parsed?.skipped ?? 0,
            made: parsed?.made ?? 0,
            bad: currentBad ?? 0,
            refused: parsed?.refused ?? 0,
            crashed: parsed?.crashed ?? 0,
            durationSeconds: parsed?.durationSeconds ?? finished.timeIntervalSince(started),
            driverCacheBytesBefore: before.driverBytes,
            driverCacheBytesAfter: after.driverBytes,
            hostLibraryBytesBefore: hostBefore,
            hostLibraryBytesAfter: hostAfter,
            hostPipelineBuilt: hostBefore != hostAfter,
            logPath: log.path,
            startedAt: started,
            finishedAt: finished,
            succeeded: succeeded,
            completed: parsed?.completed == true,
            failure: failure ?? (status == 0 ? nil : "warm exited with status \(status)"),
            peakResidentMB: memory.sampleCount > 0 ? memory.peakResidentMB : nil,
            peakFootprintMB: memory.footprintSamples > 0 ? memory.peakFootprintMB : nil,
            peakSwapUsedMB: memory.sampleCount > 0 ? memory.peakSystemSwapUsedMB : nil,
            pressureEvents: memory.sampleCount > 0 ? memory.pressureEvents : nil,
            memorySamples: memory.sampleCount > 0 ? memory.sampleCount : nil,
            memoryBudgetMB: memory.budgetMB,
            workerLimit: jobs,
            driverIdentity: cache.identity.driverIdentity,
            manifestVersion: manifest.version,
            currentFingerprintBad: currentBad,
            foreignFingerprintEntries: ledger.map { $0.foreign },
            malformedLedgerLines: ledger.map { $0.malformed },
            ledgerVerified: ledger.map { !$0.unreadable }
        )
        return result
    }

    /// The runtime's two stable summary forms, plus the Rank 2 selection line:
    /// `N pipelines known, M made before (fp), B bad; T to make, J processes`
    /// `selection R requested, K known, S skipped`
    /// `M made in D s (R have no host pipeline, C ended their process); ...`
    public struct Output: Equatable, Sendable {
        public var ledgerVersion: Int?
        public var runtimeFingerprint: String?
        public var requested: Int?
        public var known: Int?
        public var skipped: Int?
        public var made: Int?
        public var bad: Int?
        public var refused: Int?
        public var crashed: Int?
        public var durationSeconds: Double?
        public var completed: Bool { made != nil && durationSeconds != nil }
    }

    public static func parseOutput(_ text: String) -> Output? {
        var output = Output()
        for line in text.split(whereSeparator: \.isNewline).map(String.init) {
            if let values = captures(#"^warm-ledger v(\d+)$"#, in: line) {
                output.ledgerVersion = Int(values[0])
            } else if let values = captures(#"^(\d+) pipelines known, (\d+) made before \(([^)]+)\), (\d+) bad; (\d+) to make, (\d+) processes$"#, in: line) {
                // The first number is every pipeline in the book, not the selected count. The
                // selection line below is the only source for `known`; do not overwrite it here.
                output.bad = Int(values[3])
                output.runtimeFingerprint = values[2]
            } else if let values = captures(#"^selection (\d+) requested, (\d+) known, (\d+) skipped$"#, in: line) {
                output.requested = Int(values[0])
                output.known = Int(values[1])
                output.skipped = Int(values[2])
            } else if let values = captures(#"^(\d+) made in ([\d.]+) s \((\d+) have no host pipeline, (\d+) ended their process\)"#, in: line) {
                output.made = Int(values[0])
                output.durationSeconds = Double(values[1])
                output.refused = Int(values[2])
                output.crashed = Int(values[3])
            }
        }
        return output.completed ? output : nil
    }

    /// The only runtime ledger contract Rank 7 accepts. Older external runtimes write
    /// unscoped bad lines and silently no-op on a missing shader book, so they fail closed.
    public static let runtimeLedgerVersion = 2

    /// Validate the runtime capability before trusting anything else in its summary. This is
    /// deliberately separate so an old external runtime has one clear, testable refusal instead
    /// of silently producing a warm-looking result.
    static func runtimeCapabilityFailure(_ output: Output?) -> String? {
        guard let output else { return "The warm exited without a complete runtime summary." }
        guard output.ledgerVersion == runtimeLedgerVersion else {
            return "The VIctory runtime did not report warm-ledger v\(runtimeLedgerVersion); "
                + "update the runtime before warming again."
        }
        return nil
    }

    /// Read a Process's exit status only after a successful launch. Foundation aborts the
    /// process if `terminationStatus` is read for a task that never launched.
    public static func exitStatus(_ process: Process, launched: Bool) -> Int32 {
        launched ? process.terminationStatus : -1
    }

    private static func captures(_ pattern: String, in line: String) -> [String]? {
        guard let regex = try? NSRegularExpression(pattern: pattern) else { return nil }
        let range = NSRange(line.startIndex..<line.endIndex, in: line)
        guard let match = regex.firstMatch(in: line, range: range), match.numberOfRanges > 1 else { return nil }
        return (1..<match.numberOfRanges).compactMap { index in
            guard let range = Range(match.range(at: index), in: line) else { return nil }
            return String(line[range])
        }
    }

    private static func hostLibraryBytes(_ cache: URL) -> Int64? {
        let file = cache.appendingPathComponent("pipelines/host-pipelines.bin")
        return (try? file.resourceValues(forKeys: [.fileSizeKey]).fileSize).map(Int64.init)
    }

    /// Kills the script and its descendants, waits for them, and returns a survivor when one
    /// could not be reaped. The caller keeps the lock in that case.
    static func terminateTree(_ process: Process) -> pid_t? {
        let pid = process.processIdentifier
        guard pid > 0 else { return nil }
        // Collect descendants before killing the parent, then signal leaves first. This mirrors
        // the launcher's stop path without owning VXPlay's private process-tree helper.
        let children = descendants(of: pid)
        for child in children.reversed() { kill(child, SIGTERM) }
        kill(pid, SIGTERM)
        usleep(250_000)
        let all = children + [pid]
        for child in children.reversed() where isAlive(child) { kill(child, SIGKILL) }
        if isAlive(pid) { kill(pid, SIGKILL) }
        let deadline = Date().addingTimeInterval(2)
        while Date() < deadline, all.contains(where: isAlive) {
            usleep(100_000)
        }
        return all.first(where: isAlive)
    }

    private static func isAlive(_ pid: pid_t) -> Bool {
        guard pid > 0 else { return false }
        if kill(pid, 0) == 0 { return true }
        return errno == EPERM
    }

    private static func descendants(of pid: pid_t) -> [pid_t] {
        let task = Process()
        task.executableURL = URL(fileURLWithPath: "/bin/ps")
        task.arguments = ["-axo", "pid=,ppid="]
        let pipe = Pipe()
        task.standardOutput = pipe
        task.standardError = FileHandle.nullDevice
        guard (try? task.run()) != nil else { return [] }
        task.waitUntilExit()
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        let text = String(decoding: data, as: UTF8.self)
        var parent: [pid_t: [pid_t]] = [:]
        for line in text.split(whereSeparator: \.isNewline) {
            let fields = line.split(whereSeparator: \.isWhitespace).compactMap { pid_t($0) }
            guard fields.count >= 2 else { continue }
            parent[fields[1], default: []].append(fields[0])
        }
        var found: [pid_t] = []
        var pending = parent[pid] ?? []
        while let child = pending.popLast() {
            found.append(child)
            pending.append(contentsOf: parent[child] ?? [])
        }
        return found
    }
}

/// The shared lock file, with warm's own error wording.
struct VXHeavyLock {
    static func acquire(_ url: URL, token: String, kind: String? = nil) throws {
        do {
            try VXRunLock.acquire(url, token: token, kind: kind)
        } catch {
            throw VXPrepareError.locked(url)
        }
    }

    static func release(_ url: URL, token: String) {
        VXRunLock.releaseIfOwned(url, pid: getpid(), token: token)
    }

    static func release(_ url: URL, pid: Int32, token: String) {
        VXRunLock.releaseIfOwned(url, pid: pid, token: token)
    }
}

public enum VXPrepareError: LocalizedError, Equatable, Sendable {
    case locked(URL)
    case noCache

    public var errorDescription: String? {
        switch self {
        case .locked(let url):
            return "Another VORTEX heavy job holds \(url.path); stop the title or warm first."
        case .noCache:
            return "No VORTEX cache is available for the warm."
        }
    }
}

private extension Int {
    func clamped(to range: ClosedRange<Int>) -> Int {
        Swift.min(Swift.max(self, range.lowerBound), range.upperBound)
    }
}

private extension pid_t {
    init?(_ text: Substring) {
        guard let value = Int32(String(text)) else { return nil }
        self = value
    }
}
