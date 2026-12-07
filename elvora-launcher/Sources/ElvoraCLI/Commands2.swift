import Darwin
import ElvoraCore
import Foundation

// MARK: - Installation

func installInspect(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "install inspect needs a game ID or title ID")
    let resolved = try resolveGame(context.arguments[0])
    let game = resolved.game, root = resolved.root
    let toolkit = Toolkit.locate()
    let state = installState(of: game, root: root)
    let bundle = Installer.bundle(for: game, root: root)
    let plan = toolkit.map { Installer.plan(game: game, toolkit: $0, root: root) }
    let free = FreeSpace.available(at: root)
    var blockers: [String] = []
    if game.executable == .xbox { blockers.append("Xbox titles are not converted by the PS5 installer; start them with the GUI's VORTEX Play action.") }
    if game.isDecoy { blockers.append("This is a decoy build with no usable executable.") }
    if game.executable == .unreadable { blockers.append("The executable cannot be read.") }
    if toolkit == nil { blockers.append("No unlock toolkit was found.") }
    if let plan, let free, free < plan.needed { blockers.append("Not enough free space: needs \(byteText(plan.needed)), \(byteText(free)) free.") }
    if state.installed && !state.outdated { blockers.append("The game is already installed.") }
    let output = bundle.path
    let data: [String: Any] = [
        "game": gameObject(game, root: root, detailed: true), "toolkit": toolkit.map { ["version": $0.version, "root": $0.root.path] } ?? NSNull(),
        "installation": state.record.map(jsonObject) ?? NSNull(), "installed": state.installed, "outdated": state.outdated, "state": state.state,
        "bundle": output, "bundle_exists": FileManager.default.fileExists(atPath: output),
        "required_space": plan?.needed ?? NSNull(), "required_space_text": plan.map { byteText($0.needed) } ?? NSNull(),
        "free_space": free ?? NSNull(), "free_space_text": free.map(byteText) ?? NSNull(), "blockers": blockers,
    ]
    let human = "\(game.name) [\(game.titleID)]\n  state: \(state.state)\n  output: \(output)\n  toolkit: \(toolkit?.version ?? "none")\n  space: \(plan.map { byteText($0.needed) } ?? "unknown") needed, \(free.map(byteText) ?? "unknown") free" +
        (blockers.isEmpty ? "" : "\n  blockers:\n" + blockers.map { "    \($0)" }.joined(separator: "\n"))
    return CLIOutcome(data: data, human: human)
}

func install(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "install needs a game ID or title ID")
    let resolved = try resolveGame(context.arguments[0])
    let game = resolved.game, root = resolved.root
    guard game.executable != .xbox else { throw CLIError.unsupported("Xbox titles are not converted by the PS5 installer; use the GUI's VORTEX Play action.") }
    guard !game.isDecoy else { throw CLIError.compatibility("This is a decoy build and cannot be installed.") }
    guard game.executable != .unreadable else { throw CLIError.compatibility("The game executable cannot be read.") }
    guard let toolkit = Toolkit.locate() else { throw CLIError.compatibility("No unlock toolkit was found; install one in Elvora or set ELVORA_TOOLKIT.") }
    let state = installState(of: game, root: root)
    if state.installed && !state.outdated && state.record?.update == game.update?.version && state.record?.toolkit == toolkit.version {
        throw CLIError("ALREADY_INSTALLED", "The game is already installed with this toolkit and update.", exit: 6,
                       details: ["bundle": Installer.bundle(for: game, root: root).path, "operation_hint": "use install inspect"])
    }
    let plan = Installer.plan(game: game, toolkit: toolkit, root: root)
    let free = FreeSpace.available(at: root)
    if let shortage = plan.shortage(free: free, volume: FreeSpace.volumeName(at: root)) {
        throw CLIError("NOT_ENOUGH_SPACE", shortage.errorDescription ?? "not enough space", exit: 6,
                       details: ["needed": "\(shortage.needed)", "free": "\(shortage.free)", "volume": shortage.volume])
    }
    if context.options.has("dry-run") {
        let data: [String: Any] = ["dry_run": true, "game": gameObject(game, root: root, detailed: true), "toolkit": toolkit.version,
                                   "bundle": Installer.bundle(for: game, root: root).path, "required_space": plan.needed, "free_space": free ?? NSNull()]
        return CLIOutcome(data: data, human: "Would install \(game.name) into \(Installer.bundle(for: game, root: root).path); no files were written.")
    }
    try requireConfirmation(context, "Install \(game.name) with toolkit \(toolkit.version)")
    // A detached worker reuses the operation its parent created (`ELVORA_OPERATION_ID`), so an
    // install started with --background is observable from another CLI process while it runs.
    let inherited = ProcessInfo.processInfo.environment["ELVORA_OPERATION_ID"].flatMap { OperationsStore.shared.find($0) }
    let operation: CLIOperation
    if let inherited {
        operation = inherited
    } else {
        operation = OperationsStore.shared.begin(type: "install", game: game, output: Installer.bundle(for: game, root: root).path)
    }
    let unlockLog = GameLog.unlockFile(titleID: game.titleID)
    if inherited == nil { _ = OperationsStore.shared.update(operation.id) { $0.logFile = unlockLog.path } }
    if context.options.has("background") && inherited == nil {
        do {
            let logFolder = OperationsStore.shared.folder.appendingPathComponent("Logs")
            try FileManager.default.createDirectory(at: logFolder, withIntermediateDirectories: true)
            let workerLog = logFolder.appendingPathComponent("install-\(operation.id).log")
            FileManager.default.createFile(atPath: workerLog.path, contents: nil)
            let executable = Bundle.main.executableURL ?? URL(fileURLWithPath: CommandLine.arguments[0])
            let worker = Process()
            worker.executableURL = executable
            var arguments = ["install", game.id, "--yes"]
            if let timeout = context.options.value("timeout") { arguments += ["--timeout", timeout] }
            worker.arguments = arguments
            worker.environment = ProcessInfo.processInfo.environment.merging(["ELVORA_OPERATION_ID": operation.id]) { $1 }
            worker.standardInput = FileHandle.nullDevice
            let handle = try FileHandle(forWritingTo: workerLog)
            worker.standardOutput = handle
            worker.standardError = handle
            try worker.run()
            let running = OperationsStore.shared.update(operation.id) { value in
                value.pid = worker.processIdentifier
                value.logFile = workerLog.path
                value.stage = "worker_started"
                value.status = "running"
            } ?? operation
            let data: [String: Any] = ["operation": running.object, "background": true, "worker_pid": worker.processIdentifier, "log_file": workerLog.path,
                                       "note": "The install runs in a detached elvora worker. Follow it with `elvora operations status \(operation.id)`."]
            return CLIOutcome(data: data, human: "Install started in the background as \(operation.id). Follow it with `elvora operations status \(operation.id)`.")
        } catch {
            // Any setup failure must close the operation; leaving it running without a worker is a
            // state an agent cannot recover from.
            OperationsStore.shared.finish(operation.id, status: "failed", exit: 9, stage: "worker_start",
                                          message: error.localizedDescription, error: "WORKER_START_FAILED")
            throw CLIError("WORKER_START_FAILED", "The background install worker could not start: \(error.localizedDescription)", exit: 9,
                           details: ["operation_id": operation.id])
        }
    }
    let logs = LogCollector()
    let installer = Installer(game: game, toolkit: toolkit, progress: { step, fraction in
        _ = OperationsStore.shared.update(operation.id) { value in
            value.stage = "\(step)"
            value.fraction = min(1, max(0, fraction))
            value.status = "running"
        }
    }, log: { line in
        logs.append(line)
    })
    installer.background = context.options.has("background")
    let timeout = context.options.timeout ?? 0
    let timedOut = LockedFlag()
    if timeout > 0 {
        DispatchQueue.global().asyncAfter(deadline: .now() + timeout) {
            timedOut.set()
            installer.cancel()
        }
    }
    do {
        let bundle = try installer.run(root: root)
        OperationsStore.shared.finish(operation.id, status: "completed", exit: 0, stage: "finish", message: "installed", output: bundle.path)
        try? GameLog.writeUnlockLog(logs.values, failure: nil, titleID: game.titleID)
        let data: [String: Any] = ["operation": OperationsStore.shared.find(operation.id)?.object ?? NSNull(), "bundle": bundle.path,
                                   "game": gameObject(GameLibrary.inspect(game.folder) ?? game, root: root)]
        return CLIOutcome(data: data, human: "Installed \(game.name) at \(bundle.path)")
    } catch {
        let message = (error as? LocalizedError)?.errorDescription ?? String(describing: error)
        let code: String
        if timedOut.isSet { code = "TIMEOUT" }
        else if error is CancellationError { code = "CANCELLED" }
        else if let tool = error as? ToolFailed { code = "TOOL_FAILED"; _ = tool }
        else if error is SpaceShortage { code = "NOT_ENOUGH_SPACE" }
        else { code = "INSTALL_FAILED" }
        // Keep the stage the installer reached; `failed` alone hides where it stopped.
        let failedStage = OperationsStore.shared.find(operation.id)?.stage ?? "failed"
        OperationsStore.shared.finish(operation.id, status: "failed", exit: timedOut.isSet ? 7 : 1,
                                      stage: failedStage, message: message, error: code)
        try? GameLog.writeUnlockLog(logs.values, failure: message, titleID: game.titleID)
        if timedOut.isSet { throw CLIError("TIMEOUT", message, exit: 7, details: ["operation_id": operation.id, "log": unlockLog.path]) }
        if error is CancellationError { throw CLIError.cancelled(message) }
        if let tool = error as? ToolFailed {
            throw CLIError("TOOL_FAILED", tool.errorDescription ?? tool.reason ?? "The conversion tool failed.", exit: 1,
                           details: ["tool": tool.tool, "tool_exit": "\(tool.code)", "tail": tool.tail.joined(separator: "\n"), "operation_id": operation.id, "log": unlockLog.path])
        }
        throw CLIError("INSTALL_FAILED", message, exit: 1, details: ["operation_id": operation.id, "log": unlockLog.path])
    }
}

final class LogCollector: @unchecked Sendable {
    private let lock = NSLock()
    private var lines: [String] = []
    func append(_ line: String) { lock.lock(); lines.append(line); if lines.count > 2000 { lines.removeFirst(lines.count - 2000) }; lock.unlock() }
    var values: [String] { lock.lock(); defer { lock.unlock() }; return lines }
}

final class LockedFlag: @unchecked Sendable {
    private let lock = NSLock()
    private var value = false
    func set() { lock.lock(); value = true; lock.unlock() }
    var isSet: Bool { lock.lock(); defer { lock.unlock() }; return value }
}

// MARK: - Launch and processes

func gameLaunch(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "game launch needs a game ID or title ID")
    let resolved = try resolveGame(context.arguments[0])
    let game = resolved.game
    guard game.executable != .xbox else { throw CLIError.unsupported("Xbox launch is the GUI's VORTEX path; `game launch` is PlayStation-only.") }
    guard !game.isDecoy else { throw CLIError.compatibility("This decoy build has no executable.") }
    let state = installState(of: game, root: resolved.root)
    guard state.installed else { throw CLIError.compatibility("The game is not installed; run install inspect and install first.") }
    if controlSnapshot() == nil && context.options.has("start-app") {
        try openElvora()
        let deadline = Date().addingTimeInterval(25)
        while Date() < deadline && controlSnapshot() == nil { Thread.sleep(forTimeInterval: 0.25) }
    }
    guard ensureGuiGame(game) != nil else {
        throw CLIError("APPLICATION_UNAVAILABLE", "The launch action belongs to a running Elvora. Open Elvora first, or pass --start-app.", exit: 10,
                       details: ["socket": AppControlProtocol.socket.path])
    }
    let operation = OperationsStore.shared.begin(type: "launch", game: game)
    do {
        let reply = try AppControlClient().send(AppControlRequest(action: .launch, gameID: game.id), timeout: 10)
        let snapshot = reply.snapshot
        // The GUI owns the launch and always answers asynchronously. `--background` promises not to
        // read the observed state; otherwise report only the state the reply actually carries.
        let observed: String
        if context.options.has("background") {
            observed = "request_accepted"
        } else {
            observed = snapshot.map { value -> String in
                if value.running?.gameID == game.id { return "running" }
                if value.startingGameID == game.id { return "starting" }
                return "accepted"
            } ?? "accepted"
        }
        OperationsStore.shared.finish(operation.id, status: "completed", exit: 0, stage: "request_accepted",
                                      message: "launch request accepted; observed state: \(observed)")
        var data: [String: Any] = ["game_id": game.id, "title_id": game.titleID, "launch_method": "elvora-gui", "engine": ArcaneEngine.version.map { $0 as Any } ?? NSNull(),
                                   "operation_id": operation.id, "launch_state": "request_accepted", "observed_state": observed,
                                   "background": context.options.has("background"),
                                   "started_at": ISO8601DateFormatter().string(from: Date()), "pid": NSNull(),
                                   "note": "The request was accepted by Elvora. This is not proof that the game reached a startup screen."]
        if !context.options.has("background"), let snapshot {
            if let running = snapshot.running, running.gameID == game.id {
                data["pid"] = running.pid
            } else if snapshot.startingGameID == game.id || snapshot.startingGameID == game.titleID, let pid = snapshot.startingPID {
                data["pid"] = pid
            }
            if let progress = snapshot.progress.first(where: { $0.gameID == game.id }) { data["progress"] = jsonObject(progress) }
        }
        return CLIOutcome(data: data, human: "Launch request accepted for \(game.name); observed state: \(observed). Use `elvora game status \(game.titleID)` to follow it.")
    } catch {
        let failure = controlFailure(error, fallbackCode: "LAUNCH_REFUSED")
        OperationsStore.shared.finish(operation.id, status: "failed", exit: failure.exit, stage: "refused", message: failure.message, error: failure.code)
        throw CLIError(failure.code, failure.message, exit: failure.exit, details: ["operation_id": operation.id])
    }
}

/// A running Elvora may have started before its library was scanned (for example while onboarding,
/// or after the CLI changed a folder). Ask it to rescan once and wait briefly for the game, rather
/// than refusing a game the shared library clearly contains.
func ensureGuiGame(_ game: Game, timeout: TimeInterval = 10) -> AppControlSnapshot? {
    guard var snapshot = controlSnapshot() else { return nil }
    if snapshot.games.contains(where: { $0.id == game.id || $0.titleID == game.titleID }) { return snapshot }
    _ = try? AppControlClient().send(AppControlRequest(action: .rescan), timeout: 5)
    let deadline = Date().addingTimeInterval(timeout)
    while Date() < deadline {
        Thread.sleep(forTimeInterval: 0.25)
        guard let fresh = controlSnapshot() else { continue }
        snapshot = fresh
        if snapshot.games.contains(where: { $0.id == game.id || $0.titleID == game.titleID }) { return snapshot }
    }
    return snapshot
}

/// The GUI can refuse a launch for a reason that is not a connection failure. Keep the distinction
/// so an agent can tell "Elvora is closed" from "this game is not installed" without guessing.
func controlFailure(_ error: Error, fallbackCode: String) -> CLIError {
    if let control = error as? AppControlError {
        switch control {
        case .unavailable, .protocolMismatch, .malformed:
            return CLIError("APPLICATION_UNAVAILABLE", control.errorDescription ?? "Elvora's control channel is unavailable.", exit: 10)
        case .refused(let reason):
            if reason == "GAME_NOT_FOUND" { return CLIError("GAME_NOT_FOUND", "The requested game is not in Elvora's live library.", exit: 3) }
            if reason.localizedCaseInsensitiveContains("not installed") { return CLIError.compatibility(reason) }
            if reason.localizedCaseInsensitiveContains("another game") || reason.localizedCaseInsensitiveContains("already running") { return CLIError.compatibility(reason) }
            return CLIError(fallbackCode, reason, exit: 1)
        }
    }
    return CLIError(fallbackCode, (error as? LocalizedError)?.errorDescription ?? String(describing: error), exit: 1)
}

func openElvora() throws {
    let result = try runProcess(URL(fileURLWithPath: "/usr/bin/open"), ["-b", ElvoraPreferences.bundleIdentifier], timeout: 10)
    guard result.status == 0 else {
        throw CLIError("APPLICATION_UNAVAILABLE", "Elvora could not be opened: \(result.stderr)", exit: 10)
    }
}

func gameStop(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "game stop needs a game ID or title ID")
    let resolved = try resolveGame(context.arguments[0])
    guard let gui = controlSnapshot() else {
        throw CLIError("APPLICATION_UNAVAILABLE", "Stopping a game belongs to the running Elvora application.", exit: 10)
    }
    let running = gui.running.flatMap { $0.gameID == resolved.game.id || $0.titleID == resolved.game.titleID ? $0 : nil }
    let starting = gui.startingGameID == resolved.game.id || gui.startingGameID == resolved.game.titleID
    guard running != nil || starting else { throw CLIError.notFound("That game is not running or starting.") }
    try requireConfirmation(context, "Stop \(running?.name ?? resolved.game.name)")
    do {
        // Closing a game that is still starting waits for the GUI's cancel path, which can take
        // several seconds; give it room rather than reporting a false transport timeout.
        _ = try AppControlClient().send(AppControlRequest(action: .stop), timeout: 30)
        return CLIOutcome(data: ["game_id": resolved.game.id, "pid": (running?.pid ?? gui.startingPID).map { $0 as Any } ?? NSNull(), "stop": "requested"],
                          human: "Stop requested for \(running?.name ?? resolved.game.name).")
    } catch {
        throw CLIError("STOP_REFUSED", (error as? LocalizedError)?.errorDescription ?? String(describing: error), exit: 1)
    }
}

func processesList() throws -> CLIOutcome {
    guard let gui = controlSnapshot() else {
        return CLIOutcome(data: ["available": false, "processes": [], "reason": "Elvora is not running; process ownership is only visible while it runs."],
                          human: "Elvora is not running; no owned game processes are visible.")
    }
    var list: [[String: Any]] = []
    if let running = gui.running {
        var value: [String: Any] = ["pid": running.pid, "game_id": running.gameID, "title_id": running.titleID, "game": running.name,
                                    "execution_state": running.stopping ? "stopping" : "running", "engine": gui.engineVersion ?? NSNull(), "owned_by_elvora": true]
        if let info = processInfo(pid: running.pid) { value["process"] = info }
        list.append(value)
    }
    if let starting = gui.startingGameID, gui.running?.gameID != starting, let game = gui.games.first(where: { $0.id == starting }) {
        var value: [String: Any] = ["pid": gui.startingPID.map { $0 as Any } ?? NSNull(), "game_id": game.id, "title_id": game.titleID,
                                    "game": game.name, "execution_state": "starting", "owned_by_elvora": true]
        if let pid = gui.startingPID, let info = processInfo(pid: pid) { value["process"] = info }
        list.append(value)
    }
    return CLIOutcome(data: ["available": true, "processes": list], human: list.isEmpty ? "No game process is running." : list.map { "\($0["game"] ?? "?") · pid \($0["pid"] ?? "-") · \($0["execution_state"] ?? "?")" }.joined(separator: "\n"))
}

func processInspect(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "processes inspect needs a pid")
    guard let pid = Int32(context.arguments[0]), pid > 0 else { throw CLIError.invalidArguments("pid must be a positive integer") }
    guard let gui = controlSnapshot() else { throw CLIError("APPLICATION_UNAVAILABLE", "Elvora is not running.", exit: 10) }
    let game: AppControlGame?
    let state: String
    if let running = gui.running, running.pid == pid {
        game = gui.games.first { $0.id == running.gameID || $0.titleID == running.titleID }
        state = running.stopping ? "stopping" : "running"
    } else if gui.startingPID == pid, let id = gui.startingGameID {
        game = gui.games.first { $0.id == id || $0.titleID == id }
        state = "starting"
    } else {
        throw CLIError.notFound("No Elvora-owned process has pid \(pid).")
    }
    guard let game, let info = processInfo(pid: pid) else { throw CLIError.notFound("Process \(pid) is no longer running.") }
    let data: [String: Any] = ["game_id": game.id, "title_id": game.titleID, "game": game.name, "execution_state": state,
                               "process": info, "owned_by_elvora": true]
    return CLIOutcome(data: data, human: "\(game.name) · pid \(pid) · \(state)\n" + info.map { "  \($0.key): \($0.value)" }.sorted().joined(separator: "\n"))
}

// MARK: - Operations

func operationsList(context: Context) -> CLIOutcome {
    var values = OperationsStore.shared.all()
    if let game = context.options.value("game") { values = values.filter { $0.gameID == game || $0.titleID == game } }
    if let status = context.options.value("filter") { values = values.filter { $0.status == status } }
    let total = values.count
    let offset = max(0, context.options.int("offset") ?? 0)
    let limit = min(500, max(1, context.options.int("limit") ?? 50))
    values = Array(values.dropFirst(offset).prefix(limit))
    let objects = values.map(\.object)
    return CLIOutcome(data: ["operations": objects, "total": total, "returned": objects.count],
                      human: objects.isEmpty ? "No operations recorded." : objects.map { "\($0["id"]!) · \($0["type"]!) · \($0["status"]!)" }.joined(separator: "\n"))
}

func operationStatus(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "an operation ID is required")
    guard var operation = OperationsStore.shared.find(context.arguments[0]) else { throw CLIError.notFound("Operation not found: \(context.arguments[0])") }
    if operation.status == "running", let pid = operation.pid, !processAlive(pid), operation.type != "launch" {
        operation = OperationsStore.shared.update(operation.id) { value in
            value.status = "interrupted"; value.finished = Date(); value.exitCode = 9
            value.message = "the CLI process that owned this operation is no longer running"
        } ?? operation
    }
    return CLIOutcome(data: operation.object, human: "\(operation.id) · \(operation.type) · \(operation.status)" + (operation.stage.map { " · \($0)" } ?? ""))
}

func operationWait(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "an operation ID is required")
    guard var operation = OperationsStore.shared.find(context.arguments[0]) else { throw CLIError.notFound("Operation not found: \(context.arguments[0])") }
    let timeout = context.options.timeout ?? 300
    let deadline = Date().addingTimeInterval(timeout)
    while !operation.isTerminal {
        if operation.status == "running", let pid = operation.pid, !processAlive(pid), operation.type != "launch" {
            operation = OperationsStore.shared.update(operation.id) { value in
                value.status = "interrupted"; value.finished = Date(); value.exitCode = 9
                value.message = "the CLI process that owned this operation is no longer running"
            } ?? operation
            break
        }
        if Date() >= deadline {
            throw CLIError("OPERATION_STILL_RUNNING", "Operation \(operation.id) is still \(operation.status).", exit: 11, details: operation.object.mapValues { "\($0)" })
        }
        Thread.sleep(forTimeInterval: 0.5)
        operation = OperationsStore.shared.find(operation.id) ?? operation
    }
    return CLIOutcome(data: operation.object, human: "\(operation.id) · \(operation.status)", exit: operation.status == "completed" ? 0 : 1)
}

func operationCancel(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "an operation ID is required")
    guard let operation = OperationsStore.shared.find(context.arguments[0]) else { throw CLIError.notFound("Operation not found: \(context.arguments[0])") }
    guard !operation.isTerminal else { throw CLIError.invalidArguments("Operation \(operation.id) already finished as \(operation.status).") }
    try requireConfirmation(context, "Cancel \(operation.type) operation \(operation.id)")
    if operation.type == "launch" {
        guard let gameID = operation.gameID, let gui = controlSnapshot() else {
            throw CLIError("APPLICATION_UNAVAILABLE", "Cancelling a launch needs the running Elvora application.", exit: 10)
        }
        let running = gui.running.flatMap { $0.gameID == gameID || $0.titleID == operation.titleID ? $0 : nil }
        let starting = gui.startingGameID == gameID
        guard running != nil || starting else {
            throw CLIError.unsupported("The launch request has no cancellable running process. Use `game stop <game>` if it is now running.")
        }
        _ = try AppControlClient().send(AppControlRequest(action: .stop), timeout: 30)
        _ = OperationsStore.shared.update(operation.id) { value in value.status = "cancel_requested"; value.message = "stop requested for \(running?.name ?? gameID)" }
        return CLIOutcome(data: ["operation_id": operation.id, "status": "cancel_requested"], human: "Stop requested for \(running?.name ?? gameID).")
    }
    throw CLIError.unsupported("A \(operation.type) operation is owned by another CLI process and cannot be cancelled safely from this one. It continues in that process; `operations wait` can still observe it.")
}

// MARK: - Settings and configuration

func settingsList() -> CLIOutcome {
    // Sensitive values (the profile name, save-sync and artwork folders) are redacted for the same
    // reason `config show` is: a terminal agent should not need personal paths or names.
    let objects = SettingsCatalogue.specs.map { SettingsCatalogue.object($0, redact: true) }
    return CLIOutcome(data: ["settings": objects], human: objects.map { "\($0["key"]!) = \($0["value"]!)" }.joined(separator: "\n"))
}

func settingsGet(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "settings get needs a key")
    guard let spec = SettingsCatalogue.find(context.arguments[0]) else { throw CLIError.notFound("Unknown setting: \(context.arguments[0])") }
    let object = SettingsCatalogue.object(spec, redact: true)
    return CLIOutcome(data: object, human: "\(spec.key) = \(object["value"]!)")
}

func settingsSet(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 2, "settings set needs a key and a value")
    guard let spec = SettingsCatalogue.find(context.arguments[0]) else { throw CLIError.notFound("Unknown setting: \(context.arguments[0])") }
    let value = try SettingsCatalogue.parse(context.arguments[1], as: spec)
    var object = ElvoraPreferences.dictionary() ?? [:]
    object[spec.key] = value
    guard ElvoraPreferences.save(object) else { throw CLIError.internalError("could not save the preference") }
    ElvoraPreferences.notifyChanged()
    return CLIOutcome(data: ["key": spec.key, "value": value, "restart_required": spec.restart, "gui_notified": true],
                      human: "Set \(spec.key) = \(value); the running Elvora reloads it.")
}

func settingsReset(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "settings reset needs a key")
    guard let spec = SettingsCatalogue.find(context.arguments[0]) else { throw CLIError.notFound("Unknown setting: \(context.arguments[0])") }
    var object = ElvoraPreferences.dictionary() ?? [:]
    object.removeValue(forKey: spec.key)
    guard ElvoraPreferences.save(object) else { throw CLIError.internalError("could not save the preference") }
    ElvoraPreferences.notifyChanged()
    return CLIOutcome(data: ["key": spec.key, "value": spec.defaultValue ?? NSNull(), "reset": true], human: "Reset \(spec.key) to its default.")
}

func settingsResetAll(context: Context) throws -> CLIOutcome {
    try requireConfirmation(context, "Reset every supported setting (library folders, game settings and the profile stay)")
    var object = ElvoraPreferences.dictionary() ?? [:]
    let original = object
    for spec in SettingsCatalogue.specs { object.removeValue(forKey: spec.key) }
    let folder = OperationsStore.shared.folder.appendingPathComponent("Config Backups")
    try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
    let backup = folder.appendingPathComponent("preferences-before-reset-\(Int(Date().timeIntervalSince1970)).json")
    if let data = try? JSONSerialization.data(withJSONObject: original, options: [.prettyPrinted, .sortedKeys]) {
        try data.write(to: backup, options: .atomic)
    }
    guard ElvoraPreferences.save(object) else { throw CLIError.internalError("could not save the reset preferences") }
    ElvoraPreferences.notifyChanged()
    return CLIOutcome(data: ["reset": true, "keys": SettingsCatalogue.specs.count, "backup": backup.path, "preserved": ["library folders", "game settings", "last played", "profile"]],
                      human: "Reset \(SettingsCatalogue.specs.count) supported settings; the library and profile were kept. Backup: \(backup.path)")
}

func configShow() -> CLIOutcome {
    let raw = ElvoraPreferences.dictionary() ?? [:]
    let redacted = ElvoraPreferences.redacted(raw)
    let safe = jsonSafe(redacted)
    return CLIOutcome(data: ["configuration": safe, "raw_keys": raw.keys.sorted()],
                      human: (try? JSONSerialization.data(withJSONObject: safe, options: [.prettyPrinted, .sortedKeys])).flatMap { String(data: $0, encoding: .utf8) } ?? "{}")
}

func configValidate() -> CLIOutcome {
    var problems: [[String: String]] = []
    if ElvoraPreferences.data() != nil && ElvoraPreferences.dictionary() == nil {
        problems.append(["key": "*", "problem": "the stored preferences are not a JSON object"])
    }
    let object = ElvoraPreferences.dictionary() ?? [:]
    problems += SettingsCatalogue.documentProblems(in: object)
    return CLIOutcome(data: ["valid": problems.isEmpty, "problems": problems], human: problems.isEmpty ? "Configuration is valid." : "Configuration has \(problems.count) problem(s).", exit: problems.isEmpty ? 0 : 6)
}

func configExport(context: Context) throws -> CLIOutcome {
    let raw = ElvoraPreferences.dictionary() ?? [:]
    var object = raw
    // Folders and a display name are configuration the user needs back after an import. Only
    // credentials are redacted here; `config show` remains the privacy-safe view.
    for key in raw.keys where key.lowercased().contains("token") || key.lowercased().contains("password")
        || key.lowercased().contains("secret") || key.lowercased().contains("apikey") {
        object[key] = "[redacted]"
    }
    guard JSONSerialization.isValidJSONObject(object) else { throw CLIError.internalError("the configuration cannot be exported") }
    let data = try JSONSerialization.data(withJSONObject: object, options: [.prettyPrinted, .sortedKeys])
    let text = String(decoding: data, as: UTF8.self)
    if let path = context.options.value("file") {
        let url = URL(fileURLWithPath: (path as NSString).expandingTildeInPath)
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try data.write(to: url, options: .atomic)
        return CLIOutcome(data: ["configuration": object, "file": url.path], human: "Wrote the configuration (credentials redacted) to \(url.path)")
    }
    return CLIOutcome(data: ["configuration": object], human: text)
}

func configImport(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "config import needs a JSON file")
    let path = (context.arguments[0] as NSString).expandingTildeInPath
    guard let data = FileManager.default.contents(atPath: path), let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
        throw CLIError.invalidArguments("not a readable JSON object: \(path)")
    }
    let problems = SettingsCatalogue.documentProblems(in: object)
    guard problems.isEmpty else {
        throw CLIError("INVALID_CONFIG", "The configuration has invalid known values; nothing was imported.", exit: 2,
                       details: ["problems": problems.map { "\($0["key"] ?? "?"): \($0["problem"] ?? "invalid")" }.joined(separator: "\n")])
    }
    try requireConfirmation(context, "Replace the Elvora configuration with \(path)")
    let folder = OperationsStore.shared.folder.appendingPathComponent("Config Backups")
    try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
    let backup = folder.appendingPathComponent("preferences-\(Int(Date().timeIntervalSince1970)).json")
    if let old = ElvoraPreferences.dictionary(), let oldData = try? JSONSerialization.data(withJSONObject: old, options: [.prettyPrinted, .sortedKeys]) {
        try oldData.write(to: backup, options: .atomic)
    }
    guard ElvoraPreferences.save(object) else { throw CLIError.internalError("could not save the imported configuration") }
    ElvoraPreferences.notifyChanged()
    let backupValue: Any = FileManager.default.fileExists(atPath: backup.path) ? backup.path : NSNull()
    return CLIOutcome(data: ["imported": path, "backup": backupValue, "keys": object.keys.count],
                      human: "Imported \(object.keys.count) keys into Elvora.")
}