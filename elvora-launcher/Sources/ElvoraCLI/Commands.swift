import Darwin
import ElvoraCore
import Foundation

func dispatch(context: inout Context) throws -> CLIOutcome {
    switch context.command {
    case "help":
        return CLIOutcome(data: ["help": helpText()], human: helpText())
    case "commands":
        let names = CLICommandSpec.specs.map(\.name).sorted()
        return CLIOutcome(data: ["commands": names], human: names.joined(separator: "\n"))
    case "version":
        let data = versionData()
        return CLIOutcome(data: data, human: "elvora \(ElvoraCLI.version) (schema \(ElvoraCLI.schemaVersion)); app \(appVersion())")
    case "capabilities":
        return capabilities(context: context)
    case "status":
        return try status(context: context)
    case "health":
        return try health()
    case "inspect":
        return inspectPaths()
    case "games list":
        return try gamesList(context: context)
    case "game info":
        return try gameInfo(context: context)
    case "game status":
        return try gameStatus(context: context)
    case "game launch":
        return try gameLaunch(context: context)
    case "game stop":
        return try gameStop(context: context)
    case "game test":
        return try gameTest(context: context)
    case "gpu-memory status":
        return try gpuMemoryStatus()
    case "gpu-memory self-test":
        return try gpuMemorySelfTest()
    case "gpu-memory benchmark":
        return try gpuMemoryBenchmark()
    case "performance list":
        return performanceList(context: context)
    case "performance compare":
        return try performanceCompare(context: context)
    case "performance inspect":
        return try performanceInspect(context: context)
    case "performance export":
        return try performanceExport(context: context)
    case "performance import":
        return try performanceImport(context: context)
    case "performance frames":
        return try performanceFrames(context: context)
    case "performance record":
        return try performanceRecord(context: context)
    case "performance warm":
        return try performanceWarm(context: context)
    case "performance prebuild":
        return try performancePrebuild(context: context)
    case "performance play":
        return try performancePlay(context: context)
    case "game test-runtime":
        throw CLIError.unsupported("Runtime verification is not available: ARCANE does not expose a reliable game-start milestone for this build. Use `game test`, then `game launch` and observe `game status`.")
    case "library add-directory":
        return try addLibraryDirectory(context: context)
    case "library remove-directory":
        return try removeLibraryDirectory(context: context)
    case "library scan":
        return try libraryScan(context: context)
    case "library status":
        return try libraryStatus()
    case "library incomplete":
        return try libraryIncomplete()
    case "install inspect":
        return try installInspect(context: context)
    case "install":
        return try install(context: context)
    case "install status":
        return try operationStatus(context: context)
    case "processes list":
        return try processesList()
    case "processes inspect":
        return try processInspect(context: context)
    case "operations list":
        return operationsList(context: context)
    case "operations status":
        return try operationStatus(context: context)
    case "operations wait":
        return try operationWait(context: context)
    case "operations cancel":
        return try operationCancel(context: context)
    case "settings list":
        return settingsList()
    case "settings get":
        return try settingsGet(context: context)
    case "settings set":
        return try settingsSet(context: context)
    case "settings reset":
        return try settingsReset(context: context)
    case "settings reset-all":
        return try settingsResetAll(context: context)
    case "config show":
        return configShow()
    case "config validate":
        return configValidate()
    case "config export":
        return try configExport(context: context)
    case "config import":
        return try configImport(context: context)
    case "logs", "logs search":
        return try logs(context: context)
    case "diagnostics health":
        return try diagnosticsHealth()
    case "diagnostics errors":
        return try diagnosticsErrors(context: context)
    case "diagnostics crashes":
        return diagnosticsCrashes()
    case "diagnostics stalls":
        return diagnosticsStalls()
    case "diagnostics collect":
        return try diagnosticsCollect(context: context)
    case "compatibility check":
        return try compatibility(context: context)
    case "engine status", "engine capabilities":
        return try engineStatus()
    case "engine inspect":
        return try engineInspect(context: context)
    case "engine self-test":
        return try engineSelfTest(context: context)
    case "backend unwrap-self":
        return try backendUnwrap(context: context)
    case "backend check-self":
        return try backendCheck(context: context)
    case "backend plan":
        return try backendPlan(context: context)
    case "backend unpack":
        return try backendUnpack(context: context)
    case "backend apply-patches":
        return try backendPatches(context: context, writeResolution: false)
    case "backend resolution-offsets":
        return try backendResolutionOffsets(context: context)
    case "backend write-resolution":
        return try backendPatches(context: context, writeResolution: true)
    case "backend pak-list":
        return try backendPakList(context: context)
    case "backend pak-read":
        return try backendPakRead(context: context)
    case "controller status", "controller devices":
        return try controllerStatus()
    case "controller inspect":
        return try controllerInspect(context: context)
    case "controller sessions":
        return try controllerSessions()
    case "controller start", "controller stop", "controller disconnect":
        throw CLIError.unsupported("Controller lifecycle is owned by the running GUI and is not exposed as a remote command. Use `controller status` to inspect it.")
    case "archives list":
        return try archivesList(context: context)
    case "archives inspect":
        return try archivesInspect(context: context)
    case "archives unpack":
        return try archivesUnpack(context: context)
    case "updates check":
        return try updatesCheck(context: context)
    case "account status":
        return CLIOutcome(data: ["available": false, "signed_in": false, "reason": "Elvora is local-only; it has no account or sign-in capability."],
                          human: "No account: Elvora is local-only.")
    case "self-test":
        return try selfTest(context: context)
    case "test core", "test backend", "test engine", "test game-library", "test all":
        return try runTests(context: context)
    case "test simulation":
        return try simulation(context: context)
    default:
        throw CLIError.unsupported("\(context.command) is not available in this build")
    }
}

// MARK: - Discovery and application

/// A compact output contract for each command. Every command uses the standard envelope; the
/// `data` object's stable keys are listed where the command has a fixed shape.
func commandOutputSchema(_ name: String) -> [String: Any] {
    let keys: [String]
    switch name {
    case "version": keys = ["cli_version", "schema_version", "app_version", "app_bundle", "bundle_identifier"]
    case "help", "commands": keys = [name == "help" ? "help" : "commands"]
    case "status": keys = ["app", "library", "engine", "toolkit", "gui", "gui_connected", "source", "summary"]
    case "health", "diagnostics health": keys = ["healthy", "checks", "issues", "launcher_problem", "game_diagnoses"]
    case "inspect": keys = ["app_bundle", "installed_app_bundle", "app_version", "preferences_file", "preferences_key", "logs_folder", "launcher_health_folder", "application_support", "control_socket", "engine", "backend", "toolkit", "source_root"]
    case "games list": keys = ["games", "total", "returned", "offset", "limit", "folders"]
    case "game info": keys = ["id", "title_id", "title", "version", "folder", "executable", "platform", "state", "installed", "outdated", "decoy", "addons", "update"]
    case "game status": keys = ["game", "execution_state", "running", "starting", "installed", "outdated", "gui_connected", "gui_game_absent", "note", "pid", "process", "progress"]
    case "game launch": keys = ["game_id", "title_id", "launch_method", "engine", "operation_id", "launch_state", "observed_state", "background", "started_at", "pid", "progress", "note"]
    case "game stop": keys = ["game_id", "pid", "stop"]
    case "game test": keys = ["game", "compatible", "tested", "status", "status_label", "checks", "note"]
    case "performance list": keys = ["runs", "count", "detailed", "source", "corrupt_count", "corrupt_files"]
    case "performance compare": keys = ["before_profile", "after_profile", "before_runs", "after_runs", "verdict", "claimable", "reasons", "frame_time_delta_percent", "fps_delta_percent", "before_id", "after_id", "p99_delta_percent", "peak_rss_delta_percent"]
    case "performance inspect": keys = ["schema_version", "format", "run", "raw_frame_samples", "limitations"]
    case "performance export": keys = ["run_id", "schema_version", "format", "file", "raw_frame_samples", "frame_time_basis"]
    case "performance import": keys = ["run_id", "profile", "source", "samples", "schema_version"]
    case "performance record": keys = ["game_id", "title_id", "clean", "manifest_path", "fingerprint", "keys", "truncated", "log", "cache", "seconds"]
    case "performance warm": keys = ["game_id", "title_id", "manifest_fingerprint", "runtime_fingerprint", "requested", "known", "skipped", "made", "bad", "refused", "crashed", "succeeded", "completed", "duration_seconds", "driver_cache_before", "driver_cache_after", "driver_cache_growth", "host_library_before", "host_library_after", "host_pipeline_built", "driver_identity", "manifest_version", "current_fingerprint_bad", "foreign_fingerprint_entries", "malformed_ledger_lines", "ledger_verified", "log"]
    case "performance play": keys = ["game_id", "title_id", "log", "clean", "title_exit", "forced_stop", "scene", "warmup_frames", "duration_actual_seconds", "evidence", "time_to_first_frame_seconds", "first_frame_times_ms", "manifest_fingerprint", "warm_ready", "pipeline_ahead", "driver_cache_bytes", "cache"]
    case "library add-directory": keys = ["added", "folders"]
    case "library remove-directory": keys = ["removed", "folders", "files_deleted", "would_remove"]
    case "library scan", "library refresh": keys = ["games", "discovered", "installed", "duplicates", "incomplete", "folders", "duration_ms", "games_detail"]
    case "library status": keys = ["folders", "games", "incomplete"]
    case "library incomplete": keys = ["incomplete"]
    case "install inspect": keys = ["game", "toolkit", "installation", "installed", "outdated", "state", "bundle", "bundle_exists", "required_space", "required_space_text", "free_space", "free_space_text", "blockers"]
    case "install", "unlock": keys = ["operation", "bundle", "game", "dry_run", "toolkit", "required_space", "free_space", "background", "worker_pid", "log_file"]
    case "install status", "operations status", "operations wait": keys = ["id", "type", "status", "stage", "fraction", "pid", "exit_code", "error_code", "message", "log_file", "output"]
    case "operations list": keys = ["operations", "total", "returned"]
    case "operations cancel": keys = ["operation_id", "status"]
    case "processes list": keys = ["available", "processes", "reason"]
    case "processes inspect": keys = ["game_id", "title_id", "game", "execution_state", "process", "owned_by_elvora"]
    case "settings list": keys = ["settings"]
    case "settings get": keys = ["key", "type", "value", "default", "is_set", "restart_required", "redacted"]
    case "settings set": keys = ["key", "value", "restart_required", "gui_notified"]
    case "settings reset": keys = ["key", "value", "reset"]
    case "settings reset-all": keys = ["reset", "keys", "backup", "preserved"]
    case "config show": keys = ["configuration", "raw_keys"]
    case "config validate": keys = ["valid", "problems"]
    case "config export": keys = ["configuration", "file"]
    case "config import": keys = ["imported", "backup", "keys"]
    case "logs", "logs search": keys = ["lines", "count", "limit", "game", "operation_id", "source"]
    case "diagnostics errors": keys = ["errors", "count", "launcher_problem"]
    case "diagnostics crashes": keys = ["crash_reports", "launcher_problem", "launcher_crashes", "launcher_crash_unconfirmed"]
    case "diagnostics stalls": keys = ["stalls", "launcher_folder"]
    case "diagnostics collect": keys = ["path", "files"]
    case "compatibility check", "compatibility report": keys = ["game", "compatible", "tested", "status", "status_label", "blockers", "warnings", "engine", "engine_capabilities", "execution"]
    case "engine status", "engine capabilities": keys = ["available", "path", "hello"]
    case "engine inspect": keys = ["game", "executable", "exit_code", "output"]
    case "engine self-test": keys = ["exit_code", "passed", "output", "timed_out"]
    case "backend unwrap-self": keys = ["input", "output", "bytes"]
    case "backend check-self": keys = ["file", "bytes", "magic", "elf", "self_container", "type"]
    case "backend plan": keys = ["archive", "files", "size", "strip", "looks_like_game", "refused", "title_id", "version", "problem", "title", "icon_bytes"]
    case "backend unpack": keys = ["archive", "output", "operation"]
    case "backend apply-patches": keys = ["eboot", "patches"]
    case "backend resolution-offsets": keys = ["matches", "width", "height"]
    case "backend write-resolution": keys = ["eboot", "resolution", "written"]
    case "backend pak-list": keys = ["pak", "listing"]
    case "backend pak-read": keys = ["pak", "entry", "output", "bytes", "base64"]
    case "archives list": keys = ["archives", "total", "returned"]
    case "archives inspect": keys = ["path", "files", "size", "strip", "looks_like_game", "refused", "title_id", "version", "problem"]
    case "archives unpack": keys = ["archive", "output", "operation"]
    case "account status", "account": keys = ["available", "signed_in", "reason"]
    case "controller status", "controller devices": keys = ["available", "devices", "count", "reason"]
    case "controller inspect": keys = ["available", "device", "id"]
    case "controller sessions": keys = ["sessions", "available", "reason"]
    case "updates check", "updates": keys = ["current", "channel", "update", "tag", "version", "page", "download", "app_bundle"]
    case "gpu-memory status", "gpu-memory": keys = ["enabled", "device", "physical", "managed", "store", "throughput", "latency", "counters", "liveSession", "sessionUpdatedAt"]
    case "gpu-memory self-test": keys = ["passed", "checks", "storePath", "resources", "bytes", "writeMiBPerSecond", "readMiBPerSecond", "restoreMs"]
    case "gpu-memory benchmark": keys = ["storePath", "noSpill", "withSpill"]
    case "self-test": keys = ["passed", "checks", "failed", "warnings"]
    case "test core", "test backend", "test engine", "test game-library", "test all": keys = ["passed", "groups"]
    case "test simulation": keys = ["simulation_only", "real_game_launch", "description", "run", "exit_code"]
    default: keys = []
    }
    var data: [String: Any] = ["type": "object"]
    if !keys.isEmpty { data["keys"] = keys }
    return ["type": "object", "envelope": "standard", "data": data, "error": "error-envelope"]
}

func capabilities(context: Context) -> CLIOutcome {
    let specs = CLICommandSpec.specs.map { spec -> [String: Any] in
        var value: [String: Any] = [
            "command": spec.name, "summary": spec.summary, "usage": spec.usage,
            "read_only": spec.readOnly, "modifies_user_data": spec.modifies, "destructive": spec.destructive,
            "confirmation_required": spec.confirmation, "requires_gui": spec.requiresGUI, "asynchronous": spec.asynchronous,
            "experimental": spec.experimental, "supported": spec.implemented,
            "arguments": spec.arguments.map { ["name": $0.name, "type": $0.type, "required": $0.required, "description": $0.description] },
            "options": (spec.options + CLICommandSpec.globalOptions).map { ["name": $0.name, "takes_value": $0.takesValue, "description": $0.description] },
            "output_schema": commandOutputSchema(spec.name),
        ]
        if !spec.aliases.isEmpty { value["aliases"] = spec.aliases }
        return value
    }
    let groups = Dictionary(grouping: CLICommandSpec.specs) { $0.name.split(separator: " ").first.map(String.init) ?? $0.name }
    let data: [String: Any] = [
        "cli_version": ElvoraCLI.version,
        "schema_version": ElvoraCLI.schemaVersion,
        "response_envelope": ["success": "bool", "command": "string", "data": "object|null", "error": "object|null", "metadata": ["cli_version": "string", "schema_version": "int"]],
        "error_envelope": ["code": "string", "message": "string", "details": "object<string,string>|absent"],
        "exit_codes": [0: "success", 1: "general failure", 2: "invalid arguments", 3: "resource not found", 4: "unsupported", 5: "permission denied", 6: "compatibility failure", 7: "timeout", 8: "cancelled", 9: "internal error", 10: "application unavailable", 11: "operation still running"],
        "groups": groups.keys.sorted(),
        "commands": specs,
        "global_options": CLICommandSpec.globalOptions.map { ["name": $0.name, "takes_value": $0.takesValue, "description": $0.description] },
        "application": ["name": "Elvora", "bundle_identifier": ElvoraPreferences.bundleIdentifier, "gui_required_for": ["game launch", "game stop", "processes", "controller", "game test-runtime"]],
        "notes": ["run is not reported as running until Elvora observes a process", "simulation is available only as `test simulation` through elvora-tool remote", "Xbox titles can be launched through the Elvora GUI's VORTEX path; `game launch` is the PlayStation path"],
    ]
    if context.options.has("json") { return CLIOutcome(data: data, human: "") }
    var text = "Elvora CLI \(ElvoraCLI.version), schema \(ElvoraCLI.schemaVersion)\n\n"
    for group in groups.keys.sorted() {
        text += "\(group):\n"
        for spec in groups[group]!.sorted(by: { $0.name < $1.name }) {
            text += "  \(spec.usage)\n      \(spec.summary)\(spec.implemented ? "" : " (not implemented)")\n"
        }
        text += "\n"
    }
    return CLIOutcome(data: data, human: text.trimmingCharacters(in: .whitespacesAndNewlines))
}

func status(context: Context) throws -> CLIOutcome {
    let gui = controlSnapshot()
    let detailed = context.options.has("detailed")
    let summary = context.options.has("summary")
    let app: [String: Any] = ["version": gui?.appVersion ?? appVersion(), "cli_version": ElvoraCLI.version,
                              "bundle_identifier": ElvoraPreferences.bundleIdentifier,
                              "running": gui != nil, "pid": gui?.pid ?? NSNull()]
    let engineData: [String: Any] = ["version": ArcaneEngine.version ?? NSNull(), "available": ArcaneEngine.locate() != nil]
    let toolkitData: [String: Any] = ["version": Toolkit.locate()?.version ?? NSNull(), "available": Toolkit.locate() != nil]
    let running: String
    if let gui, let active = gui.running { running = "\(active.name) (pid \(active.pid))" }
    else if gui?.startingGameID != nil { running = "starting" }
    else { running = "idle" }

    // Summary mode is the cheapest useful call. While the GUI is open its live snapshot already
    // carries the library; while it is closed the library is not scanned at all.
    if summary && !detailed {
        var libraryData: [String: Any]
        if let gui {
            let folders = gui.libraryFolders.map { path -> [String: Any] in
                var isFolder: ObjCBool = false
                let connected = FileManager.default.fileExists(atPath: path, isDirectory: &isFolder) && isFolder.boolValue
                return ["path": path, "connected": connected,
                        "games": gui.games.filter { $0.folder == path || $0.folder.hasPrefix(path + "/") }.count]
            }
            libraryData = ["folders": folders, "games": gui.games.count,
                           "installed": gui.games.filter { $0.installed && !$0.decoy }.count,
                           "incomplete": NSNull(), "selected_game_id": gui.selectedGameID ?? NSNull(), "source": "gui"]
        } else {
            let folders = ElvoraPreferences.libraryFolders().map { path -> [String: Any] in
                var isFolder: ObjCBool = false
                let connected = FileManager.default.fileExists(atPath: path, isDirectory: &isFolder) && isFolder.boolValue
                return ["path": path, "connected": connected, "games": NSNull()]
            }
            libraryData = ["folders": folders, "games": NSNull(), "installed": NSNull(), "incomplete": NSNull(),
                           "selected_game_id": NSNull(), "source": "not_scanned",
                           "note": "summary mode does not scan the library while the GUI is closed; run `elvora library status` or `elvora status --detailed`"]
        }
        let data: [String: Any] = ["app": app, "library": libraryData, "engine": engineData, "toolkit": toolkitData,
                                   "gui_connected": gui != nil, "source": gui == nil ? "cli" : "gui", "summary": true]
        let games = libraryData["games"] as? Int
        let installed = libraryData["installed"] as? Int
        let libraryText = games.map { "\($0) games" + (installed.map { " (\($0) installed)" } ?? "") } ?? "library not scanned"
        let label = gui.map { "Elvora \($0.appVersion)" } ?? (ownAppBundle() == nil ? "Elvora CLI \(ElvoraCLI.version)" : "Elvora \(appVersion())")
        return CLIOutcome(data: data, human: "\(label) · \(gui == nil ? "GUI closed" : "GUI connected") · \(libraryText) · \(running)")
    }

    let library = try loadLibrary()
    let installed = library.games.filter { game in gameRoot(game, in: library).map { root in installState(of: game, root: root).installed } ?? false }.count
    let incomplete = library.incomplete.count
    let folders = library.folders.map { ["path": $0.url.path, "connected": $0.connected, "games": $0.games] }
    var libraryData: [String: Any] = ["folders": folders, "games": library.games.count, "installed": installed, "incomplete": incomplete,
                                      "selected_game_id": gui?.selectedGameID ?? NSNull(), "source": "preferences"]
    var engine = engineData
    var toolkit = toolkitData
    if detailed {
        libraryData["game_ids"] = library.games.map(\.id)
        libraryData["incomplete_paths"] = library.incomplete.map(\.path)
        engine["path"] = ArcaneEngine.locate()?.path ?? NSNull()
        toolkit["path"] = Toolkit.locate()?.root.path ?? NSNull()
    }
    var guiSummary: Any = NSNull()
    if let gui {
        guiSummary = ["pid": gui.pid, "running": gui.running.map { ["game_id": $0.gameID, "title_id": $0.titleID, "name": $0.name, "pid": $0.pid] } ?? NSNull(),
                      "starting_game_id": gui.startingGameID ?? NSNull(), "selected_game_id": gui.selectedGameID ?? NSNull(),
                      "scanning": gui.scanning, "controller_count": gui.controllers.count]
    }
    var data: [String: Any] = [
        "app": app,
        "library": libraryData,
        "engine": engine,
        "toolkit": toolkit,
        "gui": detailed ? (gui.map(jsonObject) ?? NSNull()) : guiSummary,
        "gui_connected": gui != nil,
        "source": gui == nil ? "cli" : "gui",
    ]
    if detailed { data["control_socket"] = AppControlProtocol.socket.path }
    let label = gui.map { "Elvora \($0.appVersion)" } ?? (ownAppBundle() == nil ? "Elvora CLI \(ElvoraCLI.version)" : "Elvora \(appVersion())")
    let human = "\(label) · \(gui == nil ? "GUI closed" : "GUI connected") · \(library.games.count) games (\(installed) installed) · \(running)"
    return CLIOutcome(data: data, human: human)
}

func health() throws -> CLIOutcome {
    let library = try loadLibrary()
    let data = runDiagnosticsHealth(games: library.games)
    let healthy = data["healthy"] as? Bool ?? false
    return CLIOutcome(data: data, human: healthy ? "Elvora health checks passed." : "Elvora health checks found issues; run `elvora diagnostics health --json`.", exit: 0)
}

func inspectPaths() -> CLIOutcome {
    let data: [String: Any] = [
        "app_bundle": ownAppBundle()?.path ?? NSNull(),
        "installed_app_bundle": appBundle()?.path ?? NSNull(),
        "app_version": appVersion(),
        "preferences_file": ElvoraPreferences.file.path,
        "preferences_key": ElvoraPreferences.key,
        "logs_folder": GameLog.folder.path,
        "launcher_health_folder": LauncherHealth.defaultFolder.path,
        "application_support": FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support/Elvora").path,
        "control_socket": AppControlProtocol.socket.path,
        "engine": ArcaneEngine.locate()?.path ?? NSNull(),
        "backend": RustBackend.locate()?.path ?? NSNull(),
        "toolkit": Toolkit.locate()?.root.path ?? NSNull(),
        "source_root": sourceRoot()?.path ?? NSNull(),
    ]
    return CLIOutcome(data: data, human: data.map { "\($0.key): \($0.value)" }.sorted().joined(separator: "\n"))
}

// MARK: - Games and library

func gamesList(context: Context) throws -> CLIOutcome {
    let library = try loadLibrary()
    let needle = context.options.value("search")?.lowercased()
    var games = library.games
    if let needle { games = games.filter { $0.name.lowercased().contains(needle) || $0.titleID.lowercased().contains(needle) || $0.folder.path.lowercased().contains(needle) } }
    if context.options.has("installed") { games = games.filter { game in gameRoot(game, in: library).map { root in installState(of: game, root: root).installed } ?? false } }
    let total = games.count
    let offset = context.options.int("offset") ?? 0
    let limit = min(1000, context.options.int("limit") ?? 200)
    games = Array(games.dropFirst(offset).prefix(limit))
    let objects = games.map { gameObject($0, root: gameRoot($0, in: library) ?? $0.folder) }
    let data: [String: Any] = ["games": objects, "total": total, "returned": objects.count, "offset": offset, "limit": limit,
                               "folders": library.folders.map { ["path": $0.url.path, "connected": $0.connected, "games": $0.games] }]
    let human = objects.map { object in
        "\(object["title"] ?? "?") [\(object["title_id"] ?? "?")] · \(object["state"] ?? "?")"
    }.joined(separator: "\n")
    return CLIOutcome(data: data, human: human.isEmpty ? "No games found." : human + "\n\(total) game(s)")
}

func gameInfo(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "game info needs a game ID or title ID")
    let resolved = try resolveGame(context.arguments[0])
    let data = gameObject(resolved.game, root: resolved.root, detailed: true)
    let human = "\(resolved.game.name) [\(resolved.game.titleID)]\n" + data.map { "  \($0.key): \($0.value)" }.sorted().joined(separator: "\n")
    return CLIOutcome(data: data, human: human)
}

func gameStatus(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "game status needs a game ID or title ID")
    let resolved = try resolveGame(context.arguments[0])
    let gui = controlSnapshot()
    if let gui, let game = gui.games.first(where: { $0.id == resolved.game.id || $0.titleID == resolved.game.titleID }) {
        // A decoy is previewable in the GUI but has no executable. Older GUI snapshots may call it
        // installed; the CLI's own state model is authoritative for installed/decoy.
        let stateName = game.decoy ? "decoy" : game.state
        let installed = game.decoy ? false : game.installed
        let starting = !game.decoy && (gui.startingGameID == game.id || gui.startingGameID == game.titleID)
        var gameData = jsonObject(game) as? [String: Any] ?? [:]
        if game.decoy { gameData["state"] = "decoy"; gameData["installed"] = false; gameData["outdated"] = false }
        var data: [String: Any] = ["game": gameData, "execution_state": stateName, "running": stateName == "running",
                                   "starting": starting, "installed": installed, "outdated": game.decoy ? false : game.outdated,
                                   "gui_connected": true, "pid": NSNull()]
        if !game.decoy, let active = gui.running, active.gameID == game.id { data["pid"] = active.pid; data["process"] = processInfo(pid: active.pid) ?? NSNull() }
        if starting, let pid = gui.startingPID { data["pid"] = pid; data["process"] = processInfo(pid: pid) ?? NSNull() }
        if let progress = gui.progress.first(where: { $0.gameID == game.id }) { data["progress"] = jsonObject(progress) }
        return CLIOutcome(data: data, human: "\(game.name): \(stateName)" + (starting ? " (starting)" : ""))
    }
    // The GUI is connected but has not scanned this folder yet. Report the shared installation
    // state anyway, and keep gui_connected true so an agent does not think Elvora is closed.
    let state = installState(of: resolved.game, root: resolved.root)
    var data: [String: Any] = ["game": gameObject(resolved.game, root: resolved.root), "execution_state": state.state, "running": false,
                               "starting": false, "installed": state.installed, "outdated": state.outdated,
                               "gui_connected": gui != nil, "pid": NSNull()]
    if gui != nil {
        data["gui_game_absent"] = true
        data["note"] = "Elvora is running but has not scanned this game; `elvora library refresh` or a GUI rescan updates its live library."
    }
    return CLIOutcome(data: data, human: "\(resolved.game.name): \(state.state)" + (gui == nil ? " (Elvora is not running)" : " (not yet in Elvora's live library)"))
}

func gameTest(context: Context, library: LibraryView? = nil) throws -> CLIOutcome {
    try requireArguments(context, 1, "game test needs a game ID or title ID")
    let resolved = try resolveGame(context.arguments[0], in: library)
    let game = resolved.game, root = resolved.root
    var checks: [[String: Any]] = []
    func check(_ name: String, _ ok: Bool, _ detail: String, critical: Bool = false) {
        checks.append(["check": name, "ok": ok, "critical": critical, "detail": detail])
    }
    let folder = game.folder
    check("game_directory", FileManager.default.fileExists(atPath: folder.path), folder.path, critical: true)
    check("executable", FileManager.default.isReadableFile(atPath: folder.appendingPathComponent("eboot.bin").path), "eboot.bin", critical: true)
    check("metadata", FileManager.default.fileExists(atPath: folder.appendingPathComponent("sce_sys/param.json").path), "sce_sys/param.json")
    check("executable_format", game.executable != .unreadable, executableName(game.executable), critical: true)
    check("runtime_execution", false, "not run by this command; game test is a static preflight", critical: false)
    let state = installState(of: game, root: root)
    check("installation", state.installed && !state.outdated, state.state, critical: true)
    let toolkit = Toolkit.locate()
    check("toolkit", toolkit != nil, toolkit.map { $0.version } ?? "no toolkit (only needed for install, not launch)")
    check("engine", ArcaneEngine.locate() != nil, ArcaneEngine.version ?? "arcane not found", critical: true)
    let free = FreeSpace.available(at: root)
    let plan = toolkit.map { Installer.plan(game: game, toolkit: $0, root: root) }
    if let plan, let free, free < plan.needed { check("disk_space", false, "needs \(byteText(plan.needed)), \(byteText(free)) free", critical: true) }
    else { check("disk_space", true, free.map(byteText) ?? "not reported") }
    check("decoy", !game.isDecoy, game.isDecoy ? "decoy build has no executable" : "normal build", critical: game.isDecoy)
    let blocked = checks.contains { $0["critical"] as? Bool == true && $0["ok"] as? Bool != true }
    let status: CompatibilityStatus = blocked ? .unsupported : .notTested
    let data: [String: Any] = ["game": gameObject(game, root: root, detailed: true),
                               "compatible": false, "tested": false,
                               "status": status.rawValue, "status_label": status.label, "checks": checks,
                               "note": blocked ? "Preflight found blockers; no game was started." : "Preflight found no blockers; this does not verify that the game starts."]
    return CLIOutcome(data: data, human: "\(game.name): \(status.label) (static preflight; no game was run)\n" + checks.map { "  [\($0["ok"] as? Bool == true ? "ok" : "fail")] \($0["check"]!): \($0["detail"]!)" }.joined(separator: "\n"),
                      exit: blocked ? 6 : 0)
}

func addLibraryDirectory(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "library add-directory needs at least one folder")
    try requireConfirmation(context, "Add \(context.arguments.count) games folder(s)")
    var folders = ElvoraPreferences.libraryFolders()
    var added: [String] = []
    var rejected: [[String: String]] = []
    for path in context.arguments {
        let url = URL(fileURLWithPath: (path as NSString).expandingTildeInPath).standardizedFileURL
        var isFolder: ObjCBool = false
        guard FileManager.default.fileExists(atPath: url.path, isDirectory: &isFolder), isFolder.boolValue else {
            rejected.append(["path": path, "reason": "not a folder"]); continue
        }
        guard FileManager.default.isReadableFile(atPath: url.path) else {
            rejected.append(["path": path, "reason": "not readable"]); continue
        }
        let before = folders.count
        folders = LibraryFolders.adding(url.path, to: folders)
        if folders.count > before { added.append(url.path) }
    }
    if !rejected.isEmpty {
        throw CLIError("INVALID_DIRECTORY", "One or more folders were not added.", exit: 5, details: ["rejected": rejected.map { "\($0["path"]!): \($0["reason"]!)" }.joined(separator: "; ")])
    }
    guard ElvoraPreferences.setLibraryFolders(folders) else { throw CLIError.internalError("could not save the library folders") }
    let data: [String: Any] = ["added": added, "folders": folders]
    return CLIOutcome(data: data, human: added.isEmpty ? "No new folder; already in the library." : "Added:\n" + added.joined(separator: "\n"), exit: 0)
}

func removeLibraryDirectory(context: Context) throws -> CLIOutcome {
    try requireArguments(context, 1, "library remove-directory needs a folder")
    let path = URL(fileURLWithPath: (context.arguments[0] as NSString).expandingTildeInPath).standardizedFileURL.path
    let folders = ElvoraPreferences.libraryFolders()
    guard let present = folders.first(where: { URL(fileURLWithPath: $0).standardizedFileURL.path == path }) else {
        throw CLIError.notFound("The folder is not in the library: \(path)")
    }
    if context.options.has("dry-run") {
        return CLIOutcome(data: ["would_remove": present, "files_deleted": false], human: "Would remove \(present) from the library; no files would be deleted.")
    }
    try requireConfirmation(context, "Remove \(present) from the library")
    let remaining = LibraryFolders.removing(present, from: folders)
    guard ElvoraPreferences.setLibraryFolders(remaining) else { throw CLIError.internalError("could not save the library folders") }
    return CLIOutcome(data: ["removed": present, "folders": remaining, "files_deleted": false],
                      human: "Removed \(present) from the library. The folder and its games were not deleted.")
}

func libraryScan(context: Context) throws -> CLIOutcome {
    let roots: [URL]
    if let directory = context.options.value("directory") {
        let folder = URL(fileURLWithPath: (directory as NSString).expandingTildeInPath).standardizedFileURL
        var isFolder: ObjCBool = false
        guard FileManager.default.fileExists(atPath: folder.path, isDirectory: &isFolder), isFolder.boolValue else {
            throw CLIError.notFound("Not a folder: \(folder.path)")
        }
        guard FileManager.default.isReadableFile(atPath: folder.path) else {
            throw CLIError.permission("The folder cannot be read: \(folder.path)")
        }
        roots = [folder]
    } else {
        roots = ElvoraPreferences.libraryFolders().map { URL(fileURLWithPath: $0) }
    }
    let started = Date()
    var surveys: [(URL, GameLibrary.Survey?)] = []
    var duplicates: [String: [String]] = [:]
    for root in roots {
        var isFolder: ObjCBool = false
        let there = FileManager.default.fileExists(atPath: root.path, isDirectory: &isFolder) && isFolder.boolValue
        let survey = there ? GameLibrary.survey(root) : nil
        surveys.append((root, survey))
        if let survey { for game in survey.games { duplicates[game.titleID, default: []].append(game.folder.path) } }
    }
    let library = GameLibrary.merge(surveys.map { (root: $0.0, survey: $0.1) })
    let duplicateList = duplicates.filter { $0.value.count > 1 }.map { ["title_id": $0.key, "paths": $0.value] }
    let scanned = LibraryView(games: library.games, roots: library.roots, folders: library.folders, incomplete: library.incomplete, source: "scan")
    let installed = library.games.filter { game in gameRoot(game, in: scanned).map { root in installState(of: game, root: root).installed } ?? false }.count
    var data: [String: Any] = ["games": library.games.count, "discovered": library.games.count, "installed": installed,
                               "duplicates": duplicateList, "incomplete": library.incomplete.map(\.path), "folders": library.folders.map { ["path": $0.url.path, "connected": $0.connected, "games": $0.games] },
                               "duration_ms": Int(Date().timeIntervalSince(started) * 1000)]
    if context.options.has("detailed") { data["games_detail"] = library.games.map { gameObject($0, root: library.roots[$0.id] ?? $0.folder) } }
    return CLIOutcome(data: data, human: "\(library.games.count) game(s) in \(library.folders.count) folder(s); \(duplicateList.count) duplicate title(s), \(library.incomplete.count) incomplete dump(s).")
}

func libraryStatus() throws -> CLIOutcome {
    let library = try loadLibrary()
    let data: [String: Any] = ["folders": library.folders.map { ["path": $0.url.path, "connected": $0.connected, "games": $0.games] },
                               "games": library.games.count, "incomplete": library.incomplete.count]
    let human = library.folders.map { "\($0.connected ? "connected" : "missing"): \($0.url.path) (\($0.games) games)" }.joined(separator: "\n")
    return CLIOutcome(data: data, human: human.isEmpty ? "No library folders configured." : human)
}

func libraryIncomplete() throws -> CLIOutcome {
    let library = try loadLibrary()
    let data = ["incomplete": library.incomplete.map { ["path": $0.path, "detail": "a sce_sys or eboot.bin is present but the dump is not complete"] }]
    return CLIOutcome(data: data, human: library.incomplete.isEmpty ? "No incomplete dumps found." : library.incomplete.map(\.path).joined(separator: "\n"))
}

func requireArguments(_ context: Context, _ count: Int, _ message: String) throws {
    guard context.arguments.count >= count else { throw CLIError.invalidArguments(message) }
}