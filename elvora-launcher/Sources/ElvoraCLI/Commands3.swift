import Darwin
import ElvoraCore
import Foundation

// MARK: - Logs

func logs(context: Context) throws -> CLIOutcome {
    let game = try context.options.value("game").map { try resolveGame($0).game }
    let filter = context.arguments.first ?? context.options.value("filter") ?? context.options.value("search")
    let level = context.options.value("level")
    if let level, !["error", "warn", "info"].contains(level) { throw CLIError.invalidArguments("--level must be error, warn or info") }
    let since = try context.options.value("since").map(parseMoment) ?? nil
    let until = try context.options.value("until").map(parseMoment) ?? nil
    let limit = min(5000, max(1, context.options.int("lines") ?? 100))
    let operationID = context.options.value("operation")
    let operation: CLIOperation?
    if let operationID {
        guard let found = OperationsStore.shared.find(operationID) else { throw CLIError.notFound("Operation not found: \(operationID)") }
        operation = found
    } else {
        operation = nil
    }
    let operationLog = operation?.logFile.map { URL(fileURLWithPath: $0) }
    let pid = context.options.value("pid")
    let errorCode = context.options.value("error-code")
    if context.options.has("follow") {
        return try followLogs(context: context, game: game, filter: filter, level: level, since: since, until: until,
                              operationID: operationID, operationLog: operationLog, pid: pid, errorCode: errorCode)
    }
    var fromOperationLog = false
    var entries: [LogLine]
    if let operation, let operationLog, let text = readLogTail(operationLog) {
        fromOperationLog = true
        entries = text.split(separator: "\n", omittingEmptySubsequences: false).map { line in
            LogLine(source: "operation", file: operationLog.path, titleID: operation.titleID, timestamp: nil, level: "info", message: String(line))
        }.suffix(5000).map { $0 }
    } else {
        entries = LogsService.read(game: game, lines: min(5000, max(limit, limit * 10)), level: level, since: since, until: until, filter: filter)
    }
    entries = applyLogFilters(entries, filter: filter, level: level, since: since, until: until)
    if let pid {
        entries = entries.filter { $0.message.contains("pid \(pid)") || $0.message.contains("pid=\(pid)") || $0.message.contains("PID \(pid)") }
    }
    if let operationID, !fromOperationLog { entries = entries.filter { $0.message.localizedCaseInsensitiveContains(operationID) } }
    if let errorCode { entries = entries.filter { $0.message.localizedCaseInsensitiveContains(errorCode) } }
    if context.options.has("app") || context.options.value("channel") == "app" {
        entries += LogsService.appLogs(since: since, limit: limit, filter: filter)
        entries.sort { ($0.timestamp ?? .distantPast) < ($1.timestamp ?? .distantPast) }
    }
    entries = Array(entries.suffix(limit))
    let data: [String: Any] = ["lines": entries.map(\.object), "count": entries.count, "limit": limit, "game": game?.titleID ?? NSNull(),
                               "operation_id": operationID ?? NSNull(), "source": fromOperationLog ? "operation" : context.options.has("app") ? "game+app" : "game"]
    let human = entries.map { entry in
        let stamp = entry.timestamp.map { ISO8601DateFormatter().string(from: $0) } ?? ""
        return "\(stamp) [\(entry.level)] \(entry.message)"
    }.joined(separator: "\n")
    return CLIOutcome(data: data, human: human.isEmpty ? "No matching log lines." : human)
}

func followLogs(context: Context, game: Game?, filter: String?, level: String?, since: Date?, until: Date? = nil,
               operationID: String? = nil, operationLog: URL? = nil, pid: String? = nil, errorCode: String? = nil) throws -> CLIOutcome {
    var seen = Set<String>()
    var count = 0
    let json = context.options.has("json")
    let quiet = context.options.has("quiet")
    let initialLimit = min(5000, max(1, context.options.int("lines") ?? 100))
    var firstPoll = true
    let timeout = context.options.timeout
    let deadline = timeout.map { Date().addingTimeInterval($0) }
    // Follow is a stream: when `--output` is present every streamed line and the human stop
    // message go to that file, not to stdout (and not to a final summary envelope).
    var stream: FileHandle?
    if let path = context.options.value("output") {
        let url = URL(fileURLWithPath: (path as NSString).expandingTildeInPath)
        do {
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            FileManager.default.createFile(atPath: url.path, contents: nil)
            guard let handle = try? FileHandle(forWritingTo: url) else { throw CLIError.permission("Could not open the output file: \(url.path)") }
            stream = handle
        } catch let error as CLIError { throw error }
        catch { throw CLIError.permission("Could not write the requested output file: \(url.path)") }
    }
    defer { try? stream?.close() }
    func emit(_ text: String) {
        if let stream { stream.write(Data((text + "\n").utf8)) }
        else if json || !quiet { print(text); fflush(stdout) }
    }
    if !json && stream == nil && !quiet { print("Following Elvora logs; Ctrl-C stops."); fflush(stdout) }

    // Operation logs are append-only. Read the initial bounded tail once, then only the bytes
    // appended since the previous poll, keeping a partial line across polls.
    var operationInitialized = false
    var operationOffset: UInt64 = 0
    var operationBuffer = ""
    var initialSnapshot: [LogLine]?
    while true {
        var entries: [LogLine]
        if let operationLog {
            if !operationInitialized {
                operationOffset = logFileSize(operationLog) ?? 0
                let text = readLogTail(operationLog, maxBytes: 512 * 1024) ?? ""
                let parsed = splitCompleteLogLines(text)
                entries = parsed.lines.map {
                    LogLine(source: "operation", file: operationLog.path, titleID: nil, timestamp: nil, level: "info", message: $0)
                }
                operationBuffer = parsed.remainder
                operationInitialized = true
            } else {
                let appended = readAppendedLogLines(operationLog, offset: operationOffset, buffer: &operationBuffer)
                operationOffset = appended.offset
                entries = appended.lines.map {
                    LogLine(source: "operation", file: operationLog.path, titleID: nil, timestamp: nil, level: "info", message: $0)
                }
            }
        } else {
            entries = LogsService.read(game: game, lines: 1000, level: level, since: since, until: until, filter: filter)
        }
        if context.options.has("app") || context.options.value("channel") == "app" {
            entries += LogsService.appLogs(since: since, limit: 1000, filter: filter)
            entries.sort { ($0.timestamp ?? .distantPast) < ($1.timestamp ?? .distantPast) }
        }
        entries = applyLogFilters(entries, filter: filter, level: level, since: since, until: until)
        // `--lines` bounds the initial snapshot, not new lines that arrive while following. Keep
        // the whole snapshot for deduplication so later polls do not re-emit what was trimmed.
        if firstPoll {
            initialSnapshot = entries
            entries = Array(entries.suffix(initialLimit))
            firstPoll = false
        }
        if let pid {
            entries = entries.filter { $0.message.contains("pid \(pid)") || $0.message.contains("pid=\(pid)") || $0.message.contains("PID \(pid)") }
        }
        if let operationID, operationLog == nil { entries = entries.filter { $0.message.localizedCaseInsensitiveContains(operationID) } }
        if let errorCode { entries = entries.filter { $0.message.localizedCaseInsensitiveContains(errorCode) } }
        for entry in entries {
            // Operation lines already arrive exactly once from the offset reader; only game-log
            // polls need deduplication.
            if operationLog == nil {
                guard seen.insert(logEntryKey(entry)).inserted else { continue }
            }
            count += 1
            if json {
                let envelope = makeEnvelope(command: "logs", data: entry.object, error: nil, started: context.started, gui: nil, verbose: false)
                if let data = try? JSONSerialization.data(withJSONObject: jsonSafe(envelope), options: [.sortedKeys]), let text = String(data: data, encoding: .utf8) {
                    emit(text)
                }
            } else {
                let stamp = entry.timestamp.map { ISO8601DateFormatter().string(from: $0) } ?? ""
                emit("\(stamp) [\(entry.level)] \(entry.message)")
            }
        }
        if let snapshot = initialSnapshot {
            for entry in snapshot { seen.insert(logEntryKey(entry)) }
        }
        if let deadline, Date() >= deadline { break }
        Thread.sleep(forTimeInterval: 1)
    }
    if !json { emit("Stopped following after \(count) line(s).") }
    return CLIOutcome(data: ["followed": true, "lines": count], human: "")
}

func logEntryKey(_ entry: LogLine) -> String {
    "\(entry.file)\u{1f}\(entry.timestamp?.timeIntervalSince1970 ?? 0)\u{1f}\(entry.message)"
}

func splitCompleteLogLines(_ text: String) -> (lines: [String], remainder: String) {
    var parts = text.components(separatedBy: "\n")
    let remainder = parts.removeLast()
    return (parts.filter { !$0.isEmpty }, remainder)
}

func logFileSize(_ url: URL) -> UInt64? {
    guard let attributes = try? FileManager.default.attributesOfItem(atPath: url.path),
          let size = attributes[.size] as? NSNumber else { return nil }
    return size.uint64Value
}

func readAppendedLogLines(_ url: URL, offset: UInt64, buffer: inout String) -> (lines: [String], offset: UInt64) {
    guard let handle = try? FileHandle(forReadingFrom: url) else { return ([], offset) }
    defer { try? handle.close() }
    guard let size = try? handle.seekToEnd() else { return ([], offset) }
    var start = offset
    if start > size { start = 0; buffer = "" }
    guard (try? handle.seek(toOffset: start)) != nil else { return ([], offset) }
    let data = handle.readDataToEndOfFile()
    let newOffset = handle.offsetInFile
    buffer += String(decoding: data, as: UTF8.self)
    var parts = buffer.components(separatedBy: "\n")
    buffer = parts.removeLast()
    return (parts.filter { !$0.isEmpty }, newOffset)
}

/// Apply the same text, level and time filters to operation logs that `LogsService` applies to
/// game logs. Operation lines have no timestamp or severity of their own, so time/level filters
/// honestly exclude them rather than pretending the filters were applied.
func applyLogFilters(_ entries: [LogLine], filter: String?, level: String?, since: Date?, until: Date?) -> [LogLine] {
    entries.filter { entry in
        if let level, entry.level != level { return false }
        if let since {
            guard let stamp = entry.timestamp, stamp >= since else { return false }
        }
        if let until {
            guard let stamp = entry.timestamp, stamp <= until else { return false }
        }
        if let filter, !entry.message.localizedCaseInsensitiveContains(filter) { return false }
        return true
    }
}

/// A bounded tail read, so an operation log several gigabytes long cannot exhaust memory.
func readLogTail(_ url: URL, maxBytes: Int = 2 * 1024 * 1024) -> String? {
    guard let handle = try? FileHandle(forReadingFrom: url) else { return nil }
    defer { try? handle.close() }
    guard let size = try? handle.seekToEnd() else { return nil }
    let start = size > UInt64(maxBytes) ? size - UInt64(maxBytes) : 0
    guard (try? handle.seek(toOffset: start)) != nil else { return nil }
    let text = String(decoding: handle.readDataToEndOfFile(), as: UTF8.self)
    // The tail can start in the middle of a line; drop that fragment.
    if start > 0, let newline = text.firstIndex(of: "\n") { return String(text[text.index(after: newline)...]) }
    return text
}

func parseMoment(_ text: String) throws -> Date {
    if let date = parseDuration(text) { return date }
    let formats = ["yyyy-MM-dd HH:mm:ss", "yyyy-MM-dd"]
    for format in formats {
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.timeZone = .current
        formatter.dateFormat = format
        if let date = formatter.date(from: text) { return date }
    }
    throw CLIError.invalidArguments("timestamp must be a duration (30m, 2h) or ISO-8601")
}

// MARK: - Diagnostics

func diagnosticsHealth() throws -> CLIOutcome {
    let library = try loadLibrary()
    let data = runDiagnosticsHealth(games: library.games)
    return CLIOutcome(data: data, human: (data["healthy"] as? Bool == true) ? "Launcher checks passed." : "Launcher checks found issues.")
}

func diagnosticsErrors(context: Context) throws -> CLIOutcome {
    let game = try context.options.value("game").map { try resolveGame($0).game }
    var entries = LogsService.read(game: game, lines: max(1, context.options.int("lines") ?? 300), level: "error")
    if context.options.has("app") || context.options.value("channel") == "app" { entries += LogsService.appLogs(since: nil, limit: 1000).filter { $0.level == "error" } }
    if let game { entries = entries.filter { $0.titleID == nil || $0.titleID == game.titleID } }
    let launcher = launcherProblem()
    var problems: [[String: Any]] = []
    for entry in entries.suffix(300) { problems.append(entry.object) }
    // A run that ended without quitting is not necessarily an error: Force Quit leaves the same
    // kind of record. Only include a launcher problem when it has a real error or is a hang.
    if let launcher, launcher.confirmedCrash || launcher.kind == .hang {
        problems.append(["source": "launcher", "error": launcher.error ?? launcher.kind.rawValue, "at": ISO8601DateFormatter().string(from: launcher.at),
                         "stalled": launcher.recovered == true ? "recovered" : "not recovered"])
    }
    return CLIOutcome(data: ["errors": problems, "count": problems.count, "launcher_problem": launcher.map(jsonObject) ?? NSNull()],
                      human: problems.isEmpty ? "No recent errors found." : problems.map { "\($0["timestamp"] ?? "") \($0["message"] ?? $0["error"] ?? "")" }.joined(separator: "\n"))
}

func diagnosticsCrashes() -> CLIOutcome {
    let launcher = launcherProblem()
    let files = recentCrashFiles()
    let confirmed = launcher?.confirmedCrash == true
    var data: [String: Any] = ["crash_reports": files, "launcher_problem": launcher.map(jsonObject) ?? NSNull()]
    data["launcher_crashes"] = confirmed ? [jsonObject(launcher!)] : []
    data["launcher_crash_unconfirmed"] = launcher?.kind == .crash && !confirmed
    let found = files.count + (confirmed ? 1 : 0)
    return CLIOutcome(data: data, human: found == 0 ? "No recent Elvora crash reports." : "Found \(found) crash report(s).")
}

func diagnosticsStalls() -> CLIOutcome {
    let folder = LauncherHealth.defaultFolder
    let files = (try? FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: [.contentModificationDateKey])) ?? []
    let markers = files.filter { $0.lastPathComponent.hasPrefix("running-") && $0.pathExtension == "json" }
    let problem = launcherProblem()
    var stalls: [[String: Any]] = []
    if let problem, problem.kind == .hang {
        stalls.append(["kind": "hang", "at": ISO8601DateFormatter().string(from: problem.at), "stalled_ms": problem.stalledMs ?? NSNull(),
                       "recovered": problem.recovered ?? false, "version": problem.version, "lines": problem.lines])
    }
    for marker in markers {
        // A marker for a live process is the current run, not a stall. Only a marker left by a
        // process that is gone is evidence of an interrupted run.
        let name = marker.lastPathComponent
        let pidText = String(name.dropFirst("running-".count).dropLast(".json".count))
        if let pid = Int32(pidText), pid == getpid() || kill(pid, 0) == 0 { continue }
        let data = (try? Data(contentsOf: marker)).map { String(decoding: $0, as: UTF8.self) } ?? ""
        stalls.append(["kind": "running_marker", "file": marker.path, "content": String(data.prefix(4000))])
    }
    return CLIOutcome(data: ["stalls": stalls, "launcher_folder": folder.path], human: stalls.isEmpty ? "No stall records found." : "Found \(stalls.count) stall or running record(s).")
}

func diagnosticsCollect(context: Context) throws -> CLIOutcome {
    let library = try loadLibrary()
    // `--output <path>` names the report folder itself; `--destination <parent>` creates the usual
    // timestamped folder inside it. Both create missing folders instead of requiring them first.
    let direct = context.options.value("output")
    let requested = direct ?? context.options.value("destination")
    let target = requested.map { URL(fileURLWithPath: ($0 as NSString).expandingTildeInPath).standardizedFileURL }
        ?? FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Desktop")
    var isFolder: ObjCBool = false
    if FileManager.default.fileExists(atPath: target.path, isDirectory: &isFolder) {
        guard isFolder.boolValue else { throw CLIError.invalidArguments("The report path is not a folder: \(target.path)") }
    } else {
        do { try FileManager.default.createDirectory(at: target, withIntermediateDirectories: true) }
        catch { throw CLIError.permission("The report folder could not be created: \(target.path)") }
    }
    guard FileManager.default.isWritableFile(atPath: target.path) else {
        throw CLIError.permission("The destination is not a writable folder: \(target.path)")
    }
    let result = try makeDiagnosticsBundle(destination: target, games: library.games, library: library, exact: direct != nil)
    return CLIOutcome(data: result, human: "Wrote a redacted diagnostic bundle to \(result["path"]!)")
}

// MARK: - Compatibility and engine

func compatibility(context: Context, library: LibraryView? = nil) throws -> CLIOutcome {
    try requireArguments(context, 1, "compatibility check needs a game ID or title ID")
    let resolved = try resolveGame(context.arguments[0], in: library)
    let game = resolved.game, root = resolved.root
    var blockers: [String] = []
    var warnings: [String] = []
    if game.executable == .xbox { blockers.append("Xbox play is the GUI's VORTEX path; this compatibility report has no PS5 launch path.") }
    if game.isDecoy { blockers.append("Decoy build: no game executable.") }
    let state = installState(of: game, root: root)
    if !state.installed { blockers.append("Not installed; the game must be unlocked before launch.") }
    else if state.outdated { warnings.append("The installed bundle was made by another toolkit version.") }
    if Toolkit.locate() == nil { warnings.append("No unlock toolkit is available.") }
    if ArcaneEngine.locate() == nil { blockers.append("ARCANE engine is not available.") }
    var hello: [String: Any]?
    if ArcaneEngine.locate() != nil {
        do { hello = try engineHello() } catch { blockers.append(error.localizedDescription) }
    }
    let capabilities = hello?["capabilities"] as? [String] ?? []
    let status = CompatibilityStatus.fromStaticChecks(blockers: blockers)
    let data: [String: Any] = ["game": gameObject(game, root: root, detailed: true),
                               "compatible": false, "tested": false,
                               "status": status.rawValue, "status_label": status.label,
                               "blockers": blockers, "warnings": warnings, "engine": hello ?? NSNull(), "engine_capabilities": capabilities,
                               "execution": game.executable == .xbox ? "gui_vx" : state.installed ? "launch_available" : "install_first"]
    let human = "\(game.name): \(status.label) (static preflight; no game was run)" +
        (blockers.isEmpty ? "" : "\n" + blockers.map { "  blocker: \($0)" }.joined(separator: "\n")) +
        (warnings.isEmpty ? "" : "\n" + warnings.map { "  warning: \($0)" }.joined(separator: "\n"))
    return CLIOutcome(data: data, human: human, exit: blockers.isEmpty ? 0 : 6)
}

func engineStatus() throws -> CLIOutcome {
    guard let engine = ArcaneEngine.locate() else {
        return CLIOutcome(data: ["available": false, "engine": "ARCANE", "reason": "not built or bundled"], human: "ARCANE is not built or bundled.", exit: 6)
    }
    do {
        let hello = try engineHello()
        let data: [String: Any] = ["available": true, "path": engine.path, "hello": hello]
        let version = (hello["engine"] as? [String: Any])?["version"] as? String ?? "unknown"
        return CLIOutcome(data: data, human: "ARCANE \(version) at \(engine.path)")
    } catch {
        throw CLIError.compatibility("ARCANE did not answer: \(error.localizedDescription)")
    }
}

func engineSelfTest(context: Context) throws -> CLIOutcome {
    guard let engine = ArcaneEngine.locate() else { throw CLIError.compatibility("ARCANE is not built or bundled.") }
    let result = try runProcess(engine, ["selftest"], timeout: context.options.timeout ?? 120)
    let output = String(decoding: result.stdout, as: UTF8.self) + (result.stderr.isEmpty ? "" : "\n" + result.stderr)
    let bounded = String(output.prefix(50000))
    let data: [String: Any] = ["exit_code": result.status, "passed": result.status == 0, "output": bounded, "timed_out": result.timedOut]
    return CLIOutcome(data: data, human: bounded, exit: result.status == 0 ? 0 : 1)
}

func engineInspect(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "engine inspect needs a game ID or titleID")
    let resolved = try resolveGame(context.arguments[0])
    guard let engine = ArcaneEngine.locate() else { throw CLIError.compatibility("ARCANE is not built or bundled.") }
    let bundle = Installer.bundle(for: resolved.game, root: resolved.root)
    let installed = bundle.appendingPathComponent("Contents/MacOS/eboot")
    let source = resolved.game.folder.appendingPathComponent("eboot.bin")
    let input = FileManager.default.fileExists(atPath: installed.path) ? installed : source
    guard FileManager.default.fileExists(atPath: input.path) else { throw CLIError.notFound("No executable to inspect for this game.") }
    let result = try runProcess(engine, ["inspect", input.path], timeout: context.options.timeout ?? 60)
    let output = String(decoding: result.stdout, as: UTF8.self) + (result.stderr.isEmpty ? "" : "\n" + result.stderr)
    let data: [String: Any] = ["game": resolved.game.titleID, "executable": input.path, "exit_code": result.status, "output": String(output.prefix(50000))]
    return CLIOutcome(data: data, human: data["output"] as? String ?? "", exit: result.status == 0 ? 0 : 6)
}