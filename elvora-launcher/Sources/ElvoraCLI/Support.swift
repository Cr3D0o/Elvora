import Darwin
import ElvoraCore
import Foundation

public enum ElvoraCLI {
    public static let version = "1.0.0"
    public static let schemaVersion = 1

    /// The public entry point used by both `elvora` and the backward-compatible `elvora-tool`.
    public static func run(arguments: [String] = Array(CommandLine.arguments.dropFirst())) -> Int32 {
        let started = Date()
        var commandName: String?
        do {
            let parsed = try ParsedArguments(arguments)
            if parsed.has("version") || parsed.has("V") { return try runVersion(parsed, started: started) }
            let match = try CLICommandSpec.match(parsed.positionals)
            commandName = match.spec.name
            if parsed.has("help") || parsed.has("h") || match.spec.name == "help" {
                return try printHelp(parsed, match: match, started: started)
            }
            var context = Context(options: parsed, command: match.spec.name, arguments: match.arguments, started: started)
            let outcome = try dispatch(context: &context)
            return try output(outcome, context: context)
        } catch let error as CLIError {
            return output(error: error, command: commandName, started: started)
        } catch {
            return output(error: CLIError("INTERNAL_ERROR", error.localizedDescription, exit: 9), command: commandName, started: started)
        }
    }

    fileprivate static func runVersion(_ parsed: ParsedArguments, started: Date) throws -> Int32 {
        let data = versionData()
        let text = "elvora \(version) (schema \(schemaVersion)); app \(appVersion())"
        if parsed.has("json") {
            let envelope = makeEnvelope(command: "version", data: data, error: nil, started: started, gui: nil, verbose: parsed.has("verbose"))
            if let path = parsed.value("output") { try write(envelope, to: path) } else { printJSON(envelope) }
        } else {
            try emitText(text, parsed)
        }
        return 0
    }

    /// The one human-text path for version/help: `--output` always writes (including `--quiet`),
    /// parents are created, and `--quiet` only suppresses terminal chatter.
    fileprivate static func emitText(_ text: String, _ parsed: ParsedArguments) throws {
        if let path = parsed.value("output") {
            try writeText(text, to: path)
            if !parsed.has("quiet") { print("Wrote \(path)") }
        } else if !parsed.has("quiet") {
            print(text)
        }
    }

    static func printHelp(_ parsed: ParsedArguments, match: CommandMatch, started: Date) throws -> Int32 {
        let requested = match.spec.name == "help" ? match.arguments : match.path
        let text: String
        if requested.isEmpty {
            text = helpText()
        } else if let spec = CLICommandSpec.find(requested) {
            text = spec.help
        } else {
            let error = CLIError("UNKNOWN_COMMAND", "No such command: \(requested.joined(separator: " "))", exit: 2)
            return output(error: error, started: started)
        }
        if parsed.has("json") {
            let envelope = makeEnvelope(command: "help", data: ["help": text], error: nil, started: started, gui: nil, verbose: false)
            if let path = parsed.value("output") { try write(envelope, to: path) } else { printJSON(envelope) }
        } else {
            try emitText(text, parsed)
        }
        return 0
    }
}

// MARK: - Errors and exit codes

public struct CLIError: Error, Sendable {
    public var code: String
    public var message: String
    public var exit: Int32
    public var details: [String: String]?

    public init(_ code: String, _ message: String, exit: Int32 = 1, details: [String: String]? = nil) {
        self.code = code
        self.message = message
        self.exit = exit
        self.details = details
    }

    static let invalidArguments = { (message: String) in CLIError("INVALID_ARGUMENTS", message, exit: 2) }
    static let notFound = { (message: String) in CLIError("RESOURCE_NOT_FOUND", message, exit: 3) }
    static let unsupported = { (message: String) in CLIError("UNSUPPORTED", message, exit: 4) }
    static let permission = { (message: String) in CLIError("PERMISSION_DENIED", message, exit: 5) }
    static let compatibility = { (message: String) in CLIError("COMPATIBILITY_FAILURE", message, exit: 6) }
    /// A bounded runtime job that ran but did not succeed, without a more specific classification.
    /// The exit code is the documented general failure (1), not the compatibility code (6).
    static let jobFailed = { (message: String) in CLIError("JOB_FAILED", message, exit: 1) }
    static let timeout = { (message: String) in CLIError("TIMEOUT", message, exit: 7) }
    static let cancelled = { (message: String) in CLIError("CANCELLED", message, exit: 8) }
    static let internalError = { (message: String) in CLIError("INTERNAL_ERROR", message, exit: 9) }
    static let appUnavailable = { (message: String) in CLIError("APPLICATION_UNAVAILABLE", message, exit: 10) }
    static let stillRunning = { (message: String) in CLIError("OPERATION_STILL_RUNNING", message, exit: 11) }
}

/// A result from a command. `data` is ordinary JSON-serialisable Foundation values; `human` is the
/// concise terminal view. `success` may be false with exit 0 for tests that ran and failed: the
/// report is the result, and the caller gets a non-zero code.
struct CLIOutcome {
    var data: Any?
    var human: String = ""
    var error: CLIError?
    var exit: Int32 = 0
}

// MARK: - Parsing

struct ParsedArguments {
    var positionals: [String] = []
    private var options: [String: String] = [:]

    init(_ arguments: [String]) throws {
        var index = 0
        var literal = false
        while index < arguments.count {
            let argument = arguments[index]
            if literal {
                positionals.append(argument)
                index += 1
                continue
            }
            if argument == "--" {
                literal = true
                index += 1
                continue
            }
            if argument == "-h" { options["h"] = "true"; index += 1; continue }
            if argument == "-V" { options["V"] = "true"; index += 1; continue }
            guard argument.hasPrefix("--") else {
                positionals.append(argument)
                index += 1
                continue
            }
            let body = String(argument.dropFirst(2))
            let pair = body.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false)
            let name = String(pair[0])
            guard !name.isEmpty else { throw CLIError.invalidArguments("empty option") }
            if pair.count == 2 {
                guard let value = String(pair[1]).nilIfEmpty, valueFlag(name) else { throw CLIError.invalidArguments("--\(name) does not take a value") }
                options[name] = value
                index += 1
                continue
            }
            if valueFlag(name) {
                guard index + 1 < arguments.count, !arguments[index + 1].hasPrefix("--") else {
                    throw CLIError.invalidArguments("--\(name) needs a value")
                }
                options[name] = arguments[index + 1]
                index += 2
                continue
            }
            guard boolFlag(name) else { throw CLIError.invalidArguments("unknown option --\(name)") }
            options[name] = "true"
            index += 1
        }
        if let value = options["timeout"], (Double(value) ?? 0) <= 0 { throw CLIError.invalidArguments("--timeout must be a positive number of seconds") }
        for key in ["lines", "limit", "offset", "warmup"] {
            if let value = options[key], (Int(value) ?? -1) < 0 { throw CLIError.invalidArguments("--\(key) must be a non-negative integer") }
        }
    }

    func value(_ key: String) -> String? { options[key] }
    func int(_ key: String) -> Int? { options[key].flatMap(Int.init) }
    func double(_ key: String) -> Double? { options[key].flatMap(Double.init) }
    func has(_ key: String) -> Bool { options[key] != nil }
    var timeout: TimeInterval? { double("timeout") }

    private func valueFlag(_ name: String) -> Bool {
        ["output", "timeout", "limit", "offset", "since", "until", "filter", "search", "level", "lines", "game", "games", "directory", "channel", "file", "into", "destination", "path", "port", "devices", "pid", "operation", "error-code", "warmup", "seconds", "jobs", "lever", "memory-limit", "scene"].contains(name)
    }

    private func boolFlag(_ name: String) -> Bool {
        ["json", "quiet", "verbose", "no-color", "summary", "detailed", "yes", "dry-run", "follow", "app", "start-app", "background", "installed", "help", "version", "hidden", "allow-all", "run", "download", "again", "vx", "record"].contains(name)
    }
}

private extension String {
    var nilIfEmpty: String? { isEmpty ? nil : self }
}

// MARK: - Command specifications

struct CLIArgumentSpec: Sendable {
    var name: String
    var type: String
    var required: Bool
    var description: String
}

struct CLIOptionSpec: Sendable {
    var name: String
    var takesValue: Bool
    var description: String
}

struct CLICommandSpec: Sendable {
    var name: String
    var aliases: [String] = []
    var summary: String
    var usage: String
    var arguments: [CLIArgumentSpec] = []
    var options: [CLIOptionSpec] = []
    var readOnly: Bool = true
    var modifies: Bool = false
    var destructive: Bool = false
    var confirmation: Bool = false
    var requiresGUI: Bool = false
    var asynchronous: Bool = false
    var experimental: Bool = false
    var implemented: Bool = true

    var names: [String] { [name] + aliases }

    var help: String {
        var lines = ["elvora \(usage)", "", summary]
        if !arguments.isEmpty {
            lines += ["", "Arguments:"]
            for argument in arguments { lines.append("  \(argument.name)  \(argument.description)" + (argument.required ? " (required)" : "")) }
        }
        let allOptions = options + CLICommandSpec.globalOptions
        if !allOptions.isEmpty {
            lines += ["", "Options:"]
            for option in allOptions {
                let label = option.takesValue ? "--\(option.name) <value>" : "--\(option.name)"
                lines.append("  \(label.padding(toLength: 22, withPad: " ", startingAt: 0)) \(option.description)")
            }
        }
        if requiresGUI { lines += ["", "Requires a running Elvora application."] }
        if !implemented { lines += ["", "Not implemented in this build."] }
        return lines.joined(separator: "\n")
    }

    static let globalOptions: [CLIOptionSpec] = [
        .init(name: "json", takesValue: false, description: "machine-readable response envelope"),
        .init(name: "quiet", takesValue: false, description: "suppress human success output"),
        .init(name: "verbose", takesValue: false, description: "add diagnostic metadata"),
        .init(name: "no-color", takesValue: false, description: "plain text (the CLI uses no colour)"),
        .init(name: "timeout", takesValue: true, description: "stop a bounded operation after this many seconds"),
        .init(name: "output", takesValue: true, description: "write the response to a file"),
    ]

    static let yesOption = CLIOptionSpec(name: "yes", takesValue: false, description: "confirm a modifying or destructive action without prompting")
    static let dryRunOption = CLIOptionSpec(name: "dry-run", takesValue: false, description: "report what would change without writing anything")
    static let backgroundOption = CLIOptionSpec(name: "background", takesValue: false, description: "return after the request is accepted without waiting for an observed state")
    static let summaryOption = CLIOptionSpec(name: "summary", takesValue: false, description: "omit detailed state for a smaller response")
    static let detailedOption = CLIOptionSpec(name: "detailed", takesValue: false, description: "include extended metadata")
    static let fileOption = CLIOptionSpec(name: "file", takesValue: true, description: "write the result to this file")

    static let specs: [CLICommandSpec] = [
        .init(name: "help", aliases: ["--help"], summary: "Show help for the CLI or one command.", usage: "help [command]",
              arguments: [.init(name: "command", type: "string", required: false, description: "command path, such as games list")]),
        .init(name: "commands", summary: "List command paths.", usage: "commands"),
        .init(name: "version", summary: "Show the CLI, schema and application versions.", usage: "version"),
        .init(name: "capabilities", summary: "Describe every supported operation, schema and side effect.", usage: "capabilities"),
        .init(name: "status", summary: "Show application, library, engine and running-state summary.", usage: "status [--summary|--detailed]",
              options: [.init(name: "summary", takesValue: false, description: "omit detailed state and, with the GUI closed, do not scan the library"),
                        .init(name: "detailed", takesValue: false, description: "include game IDs, paths and the full GUI snapshot")]),
        .init(name: "health", summary: "Check the app, backend, engine, toolkit, logging and library paths.", usage: "health"),
        .init(name: "inspect", summary: "Show where Elvora keeps its app, settings, logs and support data.", usage: "inspect"),

        .init(name: "games list", aliases: ["games"], summary: "List games with installed, decoy, add-on and platform metadata.", usage: "games list [--search <text>] [--limit <n>] [--offset <n>] [--installed]",
              options: [.init(name: "search", takesValue: true, description: "filter by title, title ID or path"),
                        .init(name: "limit", takesValue: true, description: "maximum games to return"),
                        .init(name: "offset", takesValue: true, description: "skip this many games"),
                        .init(name: "installed", takesValue: false, description: "only games with a recorded installation")]),
        .init(name: "game info", aliases: ["game inspect"], summary: "Show all available metadata for one game.", usage: "game info <game-id|title-id>",
              arguments: [.init(name: "game-id", type: "string", required: true, description: "stable game ID (folder path) or unambiguous title ID")]),
        .init(name: "game status", summary: "Show whether a game is installed, starting, running or stopped.", usage: "game status <game-id|title-id>",
              arguments: [.init(name: "game-id", type: "string", required: true, description: "stable game ID or title ID")]),
        .init(name: "game launch", aliases: ["launch"], summary: "Ask a running Elvora to launch an installed game.", usage: "game launch <game-id> [--start-app] [--background]",
              arguments: [.init(name: "game-id", type: "string", required: true, description: "stable game ID or title ID")],
              options: [.init(name: "start-app", takesValue: false, description: "open Elvora first and wait for its control channel"),
                        .init(name: "background", takesValue: false, description: "return after the GUI accepts the request without reading the observed state")],
              readOnly: false, modifies: true, requiresGUI: true, asynchronous: true),
        .init(name: "game stop", summary: "Ask Elvora to close a running or starting game.", usage: "game stop <game-id> --yes",
              arguments: [.init(name: "game-id", type: "string", required: true, description: "stable game ID or title ID")],
              options: [CLICommandSpec.yesOption],
              readOnly: false, modifies: true, destructive: true, confirmation: true, requiresGUI: true),
        .init(name: "game test", summary: "Run preflight checks for a game without launching it.", usage: "game test <game-id>",
              arguments: [.init(name: "game-id", type: "string", required: true, description: "stable game ID or title ID")]),
        .init(name: "game test-runtime", summary: "Runtime verification is not available in this build.", usage: "game test-runtime <game-id>",
              arguments: [.init(name: "game-id", type: "string", required: true, description: "stable game ID or title ID")],
              readOnly: false, requiresGUI: true, experimental: true, implemented: false),

        .init(name: "performance list", summary: "List real or imported performance-lab runs, or VORTEX evidence runs with --vx.", usage: "performance list [--detailed] [--vx]",
              options: [CLICommandSpec.detailedOption,
                        .init(name: "vx", takesValue: false, description: "list VORTEX evidence runs and their metrics instead of PerformanceStore runs")],
              readOnly: true),
        .init(name: "performance compare", summary: "Compare three-or-more recorded runs from two profiles, or two VORTEX evidence runs with --vx.",
              usage: "performance compare <before-profile> <after-profile> [--vx]",
              arguments: [.init(name: "before-profile", type: "string", required: true, description: "baseline profile, or a VORTEX run ID with --vx"),
                          .init(name: "after-profile", type: "string", required: true, description: "candidate profile, or a VORTEX run ID with --vx")],
              options: [.init(name: "vx", takesValue: false, description: "treat both arguments as VORTEX evidence run IDs")],
              readOnly: true),
        .init(name: "gpu-memory status", aliases: ["gpu-memory"], summary: "Show unified memory, active Metal resources, the Samsung T7 GPU spill store and spill measurements.", usage: "gpu-memory status", readOnly: true),
        .init(name: "gpu-memory self-test", summary: "Spill real Metal buffers to the Samsung T7 store, restore them and compare every byte.", usage: "gpu-memory self-test", readOnly: false, modifies: true),
        .init(name: "gpu-memory benchmark", summary: "Measure one Metal workload kept in memory and the same workload spilled through the Samsung T7 store.", usage: "gpu-memory benchmark", readOnly: false, modifies: true),
        .init(name: "performance inspect", summary: "Inspect one VORTEX evidence run, including raw report windows and limitations.",
              usage: "performance inspect <run-id>",
              arguments: [.init(name: "run-id", type: "string", required: true, description: "VORTEX evidence run UUID or unique prefix")],
              readOnly: true),
        .init(name: "performance export", summary: "Write one complete VORTEX evidence document as structured JSON.",
              usage: "performance export <run-id> --file <path>",
              arguments: [.init(name: "run-id", type: "string", required: true, description: "VORTEX evidence run UUID or unique prefix")],
              options: [.init(name: "file", takesValue: true, description: "destination .json file")],
              readOnly: false, modifies: true),
        .init(name: "performance frames", summary: "Summarize the host frame lines a finished VORTEX log carries, without recording a run.", usage: "performance frames <log>",
              arguments: [.init(name: "log", type: "path", required: true, description: "finished VIctory runtime log")],
              options: [.init(name: "warmup", takesValue: true, description: "frames to drop before summarising (default \(VXFrameLog.defaultWarmupFrames))"),
                        .init(name: "scene", takesValue: true, description: "gameplay, menu, loading, benchmark, other or unknown; unrecorded stays unknown")],
              readOnly: true),
        .init(name: "performance import", summary: "Copy a PerformanceRun JSON file into the local performance store.", usage: "performance import <file> --yes",
              arguments: [.init(name: "file", type: "path", required: true, description: "PerformanceRun JSON document")],
              options: [CLICommandSpec.yesOption], readOnly: false, modifies: true, confirmation: true),
        .init(name: "performance record", summary: "Run GTA VI once with VORTEX pipeline booking on and archive its early pipeline selection.",
              usage: "performance record <game-id> [--seconds <n>] --yes",
              arguments: [.init(name: "game-id", type: "string", required: true, description: "installed Xbox title")],
              options: [.init(name: "seconds", takesValue: true, description: "seconds to keep the title alive after launch (default 35)"),
                        CLICommandSpec.yesOption],
              readOnly: false, modifies: true, confirmation: true),
        .init(name: "performance warm", summary: "Warm only the recorded VORTEX pipeline selection, bounded to 2,000 keys, two workers and a 4,096 MB RSS budget.",
              usage: "performance warm <game-id> [--limit <n>] [--jobs <n>] [--memory-limit <mb>] [--again] --yes",
              arguments: [.init(name: "game-id", type: "string", required: true, description: "installed Xbox title with a recorded manifest")],
              options: [.init(name: "limit", takesValue: true, description: "selected keys to make (maximum 2,000)"),
                        .init(name: "jobs", takesValue: true, description: "warm workers (pressure-capped at one)"),
                        .init(name: "memory-limit", takesValue: true, description: "warm process-tree budget in MB (512-8,192; capped at half physical RAM, 4,096 MB on 8 GB)"),
                        .init(name: "again", takesValue: false, description: "remake keys already recorded as done"),
                        CLICommandSpec.yesOption],
              readOnly: false, modifies: true, confirmation: true),
        .init(name: "performance prebuild", summary: "Prebuild only the recorded VORTEX selection into host-pipelines.bin from one verified shader archive.",
              usage: "performance prebuild <game-id> [--jobs <n>] [--memory-limit <mb>] --yes",
              arguments: [.init(name: "game-id", type: "string", required: true, description: "installed Xbox title with a recorded manifest")],
              options: [.init(name: "jobs", takesValue: true, description: "prebuild workers (1-2; one after memory pressure)"),
                        .init(name: "memory-limit", takesValue: true, description: "prebuild process-tree budget in MB (512-8,192; capped at half physical RAM)"),
                        CLICommandSpec.yesOption],
              readOnly: false, modifies: true, confirmation: true),
        .init(name: "performance play", summary: "Launch a VORTEX title, read its first-frame and warm evidence, and optionally archive the full run evidence.",
              usage: "performance play <game-id> [--seconds <n>] [--lever <name>] [--scene <scene>] --yes",
              arguments: [.init(name: "game-id", type: "string", required: true, description: "installed Xbox title")],
              options: [.init(name: "seconds", takesValue: true, description: "seconds to keep the title alive (default 30)"),
                        .init(name: "lever", takesValue: true, description: "one selectable memory lever: written-cache, idle-release, pipeline-ahead"),
                        .init(name: "scene", takesValue: true, description: "gameplay, menu, loading, benchmark, other or unknown"),
                        .init(name: "record", takesValue: false, description: "archive the full VX evidence document for this run"),
                        CLICommandSpec.yesOption],
              readOnly: false, modifies: true, confirmation: true),

        .init(name: "library add-directory", summary: "Add one or more games folders to the shared library settings.", usage: "library add-directory <path> [<path>...] --yes",
              arguments: [.init(name: "path", type: "path", required: true, description: "existing readable folder")],
              options: [CLICommandSpec.yesOption],
              readOnly: false, modifies: true, confirmation: true),
        .init(name: "library remove-directory", summary: "Remove a library entry without deleting any game file.", usage: "library remove-directory <path> --yes [--dry-run]",
              arguments: [.init(name: "path", type: "path", required: true, description: "folder currently in the library")],
              options: [CLICommandSpec.yesOption, CLICommandSpec.dryRunOption],
              readOnly: false, modifies: true, destructive: true, confirmation: true),
        .init(name: "library scan", aliases: ["library refresh"], summary: "Scan the library and report games, duplicates and incomplete dumps.", usage: "library scan [--directory <path>] [--detailed]",
              options: [.init(name: "directory", takesValue: true, description: "scan one folder without changing the library"), CLICommandSpec.detailedOption], readOnly: true),
        .init(name: "library status", summary: "Show each library folder, connection state and game count.", usage: "library status"),
        .init(name: "library incomplete", summary: "List folders that look like incomplete game dumps.", usage: "library incomplete"),

        .init(name: "install inspect", summary: "Show the toolkit, space and output plan for installing a game.", usage: "install inspect <game-id>",
              arguments: [.init(name: "game-id", type: "string", required: true, description: "stable game ID or title ID")]),
        .init(name: "install", aliases: ["unlock"], summary: "Unlock (convert and install) a PS5 dump using the existing Installer pipeline.", usage: "install <game-id> --yes [--dry-run] [--background]",
              arguments: [.init(name: "game-id", type: "string", required: true, description: "stable game ID or title ID")],
              options: [CLICommandSpec.yesOption, CLICommandSpec.dryRunOption, CLICommandSpec.backgroundOption],
              readOnly: false, modifies: true, destructive: true, confirmation: true, asynchronous: true),
        .init(name: "install status", summary: "Show an install operation by its operation ID.", usage: "install status <operation-id>",
              arguments: [.init(name: "operation-id", type: "string", required: true, description: "operation ID")]),

        .init(name: "processes list", summary: "List game processes Elvora owns and their execution state.", usage: "processes list", requiresGUI: true),
        .init(name: "processes inspect", summary: "Inspect a PID only when Elvora owns it as a running game.", usage: "processes inspect <pid>",
              arguments: [.init(name: "pid", type: "integer", required: true, description: "PID from processes list")], requiresGUI: true),

        .init(name: "operations list", summary: "List CLI operations persisted on this Mac.", usage: "operations list [--game <id>] [--filter <status>] [--limit <n>] [--offset <n>]",
              options: [.init(name: "game", takesValue: true, description: "only operations for this game ID or title ID"),
                        .init(name: "filter", takesValue: true, description: "only operations with this status"),
                        .init(name: "limit", takesValue: true, description: "maximum operations to return"),
                        .init(name: "offset", takesValue: true, description: "skip this many operations")]),
        .init(name: "operations status", summary: "Show one operation.", usage: "operations status <operation-id>",
              arguments: [.init(name: "operation-id", type: "string", required: true, description: "operation ID")]),
        .init(name: "operations wait", summary: "Wait for an operation to finish or the timeout to expire.", usage: "operations wait <operation-id> [--timeout <seconds>]",
              arguments: [.init(name: "operation-id", type: "string", required: true, description: "operation ID")]),
        .init(name: "operations cancel", summary: "Cancel a game process through Elvora; install cancellation is not supported.", usage: "operations cancel <operation-id> --yes",
              arguments: [.init(name: "operation-id", type: "string", required: true, description: "operation ID")],
              options: [CLICommandSpec.yesOption],
              readOnly: false, modifies: true, destructive: true, confirmation: true, requiresGUI: true),

        .init(name: "settings list", summary: "List supported settings, their values, types and defaults.", usage: "settings list"),
        .init(name: "settings get", summary: "Read one supported setting.", usage: "settings get <key>",
              arguments: [.init(name: "key", type: "string", required: true, description: "setting key")]),
        .init(name: "settings set", summary: "Change one setting in the shared preferences store.", usage: "settings set <key> <value>",
              arguments: [.init(name: "key", type: "string", required: true, description: "setting key"), .init(name: "value", type: "json|string|integer|boolean", required: true, description: "new value")],
              readOnly: false, modifies: true),
        .init(name: "settings reset", summary: "Remove one setting so Elvora uses its default.", usage: "settings reset <key>",
              arguments: [.init(name: "key", type: "string", required: true, description: "setting key")], readOnly: false, modifies: true),
        .init(name: "settings reset-all", summary: "Reset every supported setting while preserving the library, game settings and profile.", usage: "settings reset-all --yes",
              options: [CLICommandSpec.yesOption],
              readOnly: false, modifies: true, destructive: true, confirmation: true),
        .init(name: "config show", summary: "Show a redacted view of the shared preferences document.", usage: "config show"),
        .init(name: "config validate", summary: "Validate the preferences JSON and supported setting types.", usage: "config validate"),
        .init(name: "config export", summary: "Export a redacted preferences document to JSON.", usage: "config export [--file <path>]",
              options: [CLICommandSpec.fileOption]),
        .init(name: "config import", summary: "Back up and replace preferences from a JSON file.", usage: "config import <file> --yes",
              arguments: [.init(name: "file", type: "path", required: true, description: "JSON preferences file")],
              options: [CLICommandSpec.yesOption],
              readOnly: false, modifies: true, destructive: true, confirmation: true),

        .init(name: "logs", summary: "Read bounded, filtered game and application logs.", usage: "logs [--lines <n>] [--level <level>] [--since <time>] [--until <time>] [--filter <text>] [--game <id>] [--app] [--follow]",
              options: [.init(name: "lines", takesValue: true, description: "maximum lines (default 100)"),
                        .init(name: "level", takesValue: true, description: "error, warn, or info"),
                        .init(name: "since", takesValue: true, description: "30m, 2h, or an ISO-8601 time"),
                        .init(name: "until", takesValue: true, description: "30m ago, 2h, or an ISO-8601 time"),
                        .init(name: "filter", takesValue: true, description: "case-insensitive text filter"),
                        .init(name: "search", takesValue: true, description: "alias for --filter"),
                        .init(name: "game", takesValue: true, description: "a game ID or title ID"),
                        .init(name: "pid", takesValue: true, description: "only lines that name this process ID"),
                        .init(name: "operation", takesValue: true, description: "read an operation's log, or filter by its ID"),
                        .init(name: "error-code", takesValue: true, description: "only lines that name this error code"),
                        .init(name: "app", takesValue: false, description: "include macOS unified logging for org.elvora.launcher"),
                        .init(name: "follow", takesValue: false, description: "stream new lines until interrupted")]),
        .init(name: "logs search", summary: "Search game and application logs.", usage: "logs search <query> [--lines <n>] [--level <level>] [--game <id>] [--app]",
              arguments: [.init(name: "query", type: "string", required: true, description: "text to search for")],
              options: [.init(name: "lines", takesValue: true, description: "maximum lines (default 100)"),
                        .init(name: "level", takesValue: true, description: "error, warn, or info"),
                        .init(name: "since", takesValue: true, description: "30m, 2h, or an ISO-8601 time"),
                        .init(name: "game", takesValue: true, description: "a game ID or title ID"),
                        .init(name: "pid", takesValue: true, description: "only lines that name this process ID"),
                        .init(name: "operation", takesValue: true, description: "read an operation's log, or filter by its ID"),
                        .init(name: "error-code", takesValue: true, description: "only lines that name this error code"),
                        .init(name: "app", takesValue: false, description: "include macOS unified logging")]),

        .init(name: "diagnostics health", aliases: ["diagnostics"], summary: "Show launcher health, recent game diagnoses and service checks.", usage: "diagnostics health"),
        .init(name: "diagnostics errors", summary: "Collect recent game, engine and launcher errors.", usage: "diagnostics errors [--lines <n>] [--game <id>] [--app]",
              options: [.init(name: "lines", takesValue: true, description: "maximum log lines to inspect"),
                        .init(name: "game", takesValue: true, description: "limit game logs to this game"),
                        .init(name: "app", takesValue: false, description: "include macOS unified logging")]),
        .init(name: "diagnostics crashes", summary: "List crash reports associated with Elvora and its games.", usage: "diagnostics crashes"),
        .init(name: "diagnostics stalls", summary: "Show launcher stalls recorded by the watchdog.", usage: "diagnostics stalls"),
        .init(name: "diagnostics collect", summary: "Write a redacted diagnostic bundle to a folder.", usage: "diagnostics collect [--destination <parent>] [--output <report-folder>]",
              options: [.init(name: "destination", takesValue: true, description: "parent for a timestamped bundle (default: Desktop)"),
                        .init(name: "output", takesValue: true, description: "exact report folder; created when missing")],
              readOnly: false, modifies: true),

        .init(name: "compatibility check", aliases: ["compatibility report"], summary: "Report static compatibility blockers for a game; it does not run the game.", usage: "compatibility check <game-id>",
              arguments: [.init(name: "game-id", type: "string", required: true, description: "stable game ID or title ID")]),
        .init(name: "engine status", aliases: ["engine"], summary: "Show the bundled ARCANE engine and its reported capabilities.", usage: "engine status"),
        .init(name: "engine capabilities", summary: "Show ARCANE's machine-readable hello capabilities.", usage: "engine capabilities"),
        .init(name: "engine inspect", summary: "Inspect an installed game executable with ARCANE.", usage: "engine inspect <game-id>",
              arguments: [.init(name: "game-id", type: "string", required: true, description: "stable game ID or title ID")]),
        .init(name: "engine self-test", summary: "Run ARCANE's bounded synthetic self-test.", usage: "engine self-test"),

        .init(name: "backend unwrap-self", summary: "Unwrap a SELF container through the Rust backend.", usage: "backend unwrap-self <input> <output> --yes",
              arguments: [.init(name: "input", type: "path", required: true, description: "SELF input"), .init(name: "output", type: "path", required: true, description: "ELF output")],
              options: [CLICommandSpec.yesOption], readOnly: false, modifies: true, destructive: true, confirmation: true),
        .init(name: "backend check-self", summary: "Check that a file is a SELF container.", usage: "backend check-self <input>",
              arguments: [.init(name: "input", type: "path", required: true, description: "candidate SELF")]),
        .init(name: "backend plan", summary: "Read an archive plan through the Rust backend.", usage: "backend plan <archive>",
              arguments: [.init(name: "archive", type: "path", required: true, description: "zip or .ffpfsc")]),
        .init(name: "backend unpack", summary: "Unpack an archive through the Rust backend.", usage: "backend unpack <archive> <folder> --yes",
              arguments: [.init(name: "archive", type: "path", required: true, description: "zip or .ffpfsc"), .init(name: "folder", type: "path", required: true, description: "new output folder")],
              options: [CLICommandSpec.yesOption],
              readOnly: false, modifies: true, destructive: true, confirmation: true),
        .init(name: "backend apply-patches", summary: "Apply toolkit patches to an executable.", usage: "backend apply-patches <patches> <eboot> --yes",
              arguments: [.init(name: "patches", type: "path", required: true, description: "patches JSON"), .init(name: "eboot", type: "path", required: true, description: "Mach-O executable")],
              options: [CLICommandSpec.yesOption],
              readOnly: false, modifies: true, destructive: true, confirmation: true),
        .init(name: "backend resolution-offsets", summary: "Read resolution offsets from an executable.", usage: "backend resolution-offsets <patches> <eboot>",
              arguments: [.init(name: "patches", type: "path", required: true, description: "patches JSON"), .init(name: "eboot", type: "path", required: true, description: "Mach-O executable")]),
        .init(name: "backend write-resolution", summary: "Write an output resolution to an executable.", usage: "backend write-resolution <patches> <eboot> <WIDTHxHEIGHT> --yes",
              arguments: [.init(name: "patches", type: "path", required: true, description: "patches JSON"), .init(name: "eboot", type: "path", required: true, description: "Mach-O executable"), .init(name: "resolution", type: "string", required: true, description: "WIDTHxHEIGHT")],
              options: [CLICommandSpec.yesOption],
              readOnly: false, modifies: true, destructive: true, confirmation: true),
        .init(name: "backend pak-list", summary: "List an Unreal .pak's version, mount and paths.", usage: "backend pak-list <archive>",
              arguments: [.init(name: "archive", type: "path", required: true, description: "Unreal .pak")]),
        .init(name: "backend pak-read", summary: "Extract one Unreal .pak entry.", usage: "backend pak-read <archive> --path <entry> --file <output>",
              arguments: [.init(name: "archive", type: "path", required: true, description: "Unreal .pak")],
              options: [.init(name: "path", takesValue: true, description: "entry path"), .init(name: "file", takesValue: true, description: "output file (alias of --output)")],
              readOnly: false, modifies: true),

        .init(name: "controller status", aliases: ["controller devices"], summary: "Show controllers the running Elvora sees.", usage: "controller status", requiresGUI: true),
        .init(name: "controller inspect", summary: "Inspect one connected controller.", usage: "controller inspect <device-id>",
              arguments: [.init(name: "device-id", type: "string", required: true, description: "controller ID")], requiresGUI: true),
        .init(name: "controller sessions", summary: "Show live controller/phone sessions known to Elvora.", usage: "controller sessions", requiresGUI: true),
        .init(name: "controller start", summary: "Controller start is owned by the GUI lifecycle and is not exposed remotely.", usage: "controller start",
              readOnly: false, modifies: true, requiresGUI: true, implemented: false),
        .init(name: "controller stop", summary: "Controller stop is owned by the GUI lifecycle and is not exposed remotely.", usage: "controller stop",
              readOnly: false, modifies: true, destructive: true, requiresGUI: true, implemented: false),
        .init(name: "controller disconnect", summary: "Disconnecting a paired phone is not exposed in this build.", usage: "controller disconnect <session-id>",
              arguments: [.init(name: "session-id", type: "string", required: true, description: "session ID")], readOnly: false, modifies: true, requiresGUI: true, implemented: false),

        .init(name: "archives list", summary: "List archives in the library that have not been unpacked.", usage: "archives list [--directory <path>] [--limit <n>]",
              options: [.init(name: "directory", takesValue: true, description: "list archives in this folder instead of the library"),
                        .init(name: "limit", takesValue: true, description: "maximum archives to return")]),
        .init(name: "archives inspect", summary: "Read an archive's file count, size, safety and game metadata.", usage: "archives inspect <archive>",
              arguments: [.init(name: "archive", type: "path", required: true, description: "zip or .ffpfsc")]),
        .init(name: "archives unpack", summary: "Unpack an archive into a new folder.", usage: "archives unpack <archive> [<folder>] --yes",
              arguments: [.init(name: "archive", type: "path", required: true, description: "zip or .ffpfsc"), .init(name: "folder", type: "path", required: false, description: "new output folder (default: beside the archive)")],
              options: [CLICommandSpec.yesOption, .init(name: "into", takesValue: true, description: "output folder instead of the second argument")],
              readOnly: false, modifies: true, destructive: true, confirmation: true),

        .init(name: "updates check", aliases: ["updates"], summary: "Ask GitHub for a newer signed Elvora release.", usage: "updates check [--channel stable|nightly]",
              options: [.init(name: "channel", takesValue: true, description: "stable (default) or nightly")]),
        .init(name: "account status", aliases: ["account"], summary: "Report account availability; Elvora is local-only.", usage: "account status"),
        .init(name: "self-test", summary: "Run bounded core, backend, engine, logging, IPC and command checks.", usage: "self-test"),
        .init(name: "test core", summary: "Run focused ElvoraCore tests from a source checkout.", usage: "test core"),
        .init(name: "test backend", summary: "Run the Rust workspace tests from a source checkout.", usage: "test backend"),
        .init(name: "test engine", summary: "Run ARCANE and Rust workspace tests from a source checkout.", usage: "test engine"),
        .init(name: "test game-library", summary: "Run focused game-library tests from a source checkout.", usage: "test game-library"),
        .init(name: "test all", summary: "Run Swift and Rust tests from a source checkout.", usage: "test all"),
        .init(name: "test simulation", summary: "Run the explicitly simulated remote interface of elvora-tool.", usage: "test simulation [--run] [--games <folder>] [--port <port>] [--hidden] [--allow-all]",
              options: [.init(name: "run", takesValue: false, description: "start the simulated remote server"),
                        .init(name: "games", takesValue: true, description: "simulated games folder"),
                        .init(name: "port", takesValue: true, description: "server port"),
                        .init(name: "devices", takesValue: true, description: "simulated devices"),
                        .init(name: "hidden", takesValue: false, description: "hide the simulated interface"),
                        .init(name: "allow-all", takesValue: false, description: "accept pairing requests automatically")],
              readOnly: false, experimental: true),
    ]

    static func find(_ path: [String]) -> CLICommandSpec? {
        specs.first { spec in spec.names.contains { $0.split(separator: " ").map(String.init) == path } }
    }

    static func match(_ positionals: [String]) throws -> CommandMatch {
        guard !positionals.isEmpty else { return CommandMatch(spec: specs[0], arguments: [], path: []) }
        var best: (spec: CLICommandSpec, name: [String])?
        for spec in specs {
            for name in spec.names {
                let parts = name.split(separator: " ").map(String.init)
                guard positionals.count >= parts.count, Array(positionals.prefix(parts.count)) == parts else { continue }
                if best == nil || parts.count > best!.name.count { best = (spec, parts) }
            }
        }
        guard let best else {
            throw CLIError("UNKNOWN_COMMAND", "No such command: \(positionals.joined(separator: " ")). Run `elvora help`.", exit: 2)
        }
        return CommandMatch(spec: best.spec, arguments: Array(positionals.dropFirst(best.name.count)), path: best.name)
    }
}

struct CommandMatch {
    var spec: CLICommandSpec
    var arguments: [String]
    var path: [String]
}

// MARK: - Output

struct Context {
    var options: ParsedArguments
    var command: String
    var arguments: [String]
    var started: Date
    var timeout: TimeInterval? { options.timeout }
}

func output(_ outcome: CLIOutcome, context: Context) throws -> Int32 {
    let error = outcome.error
    let data = outcome.data
    // `diagnostics collect --output <folder>` names the bundle folder and `backend pak-read
    // --output <file>` names the extracted payload, not a response file.
    let outputPath = context.options.value("output")
    let outputIsPayload = outputIsPayload(for: context.command, path: outputPath)
    // Follow owns its stream entirely (stdout or the `--output` file), including the human stop
    // message. A final summary envelope or a second write here would corrupt that stream.
    if context.command == "logs", context.options.has("follow") { return error?.exit ?? outcome.exit }
    if context.options.has("json") {
        let envelope = makeEnvelope(command: context.command, data: data, error: error, started: context.started, gui: nil, verbose: context.options.has("verbose"))
        if let path = outputPath, !outputIsPayload {
            try write(envelope, to: path)
        } else {
            printJSON(envelope)
        }
    } else if let error {
        let text = "elvora: \(error.code): \(error.message)\n"
        if let path = outputPath, !outputIsPayload { try? writeText(text, to: path) }
        FileHandle.standardError.write(Data(text.utf8))
    } else {
        let text = outcome.human.isEmpty ? human(data) : outcome.human
        if let path = outputPath, !outputIsPayload {
            try writeText(text, to: path)
            if !context.options.has("quiet") { print("Wrote \(path)") }
        } else if !context.options.has("quiet"), !text.isEmpty {
            print(text)
        }
    }
    return error?.exit ?? outcome.exit
}

func output(error: CLIError, command: String? = nil, started: Date) -> Int32 {
    // A parse failure happens before a Context exists. Honour `--output` and `--json` from the raw
    // arguments so an AI caller can still read the failure from the promised file.
    let outputPath = rawOutputPath()
    let isPayload = outputIsPayload(for: command ?? attemptedCommandName(), path: outputPath)
    if CommandLine.arguments.contains("--json") {
        let envelope = makeEnvelope(command: command, data: nil, error: error, started: started, gui: nil, verbose: false)
        if let outputPath, !isPayload, (try? write(envelope, to: outputPath)) != nil {
            return error.exit
        }
        printJSON(envelope)
    } else {
        let text = "elvora: \(error.code): \(error.message)\n"
        if let outputPath, !isPayload { try? writeText(text, to: outputPath) }
        FileHandle.standardError.write(Data(text.utf8))
    }
    return error.exit
}

func outputIsPayload(for command: String, path: String?) -> Bool {
    path != nil && ["diagnostics collect", "backend pak-read"].contains(command)
}

func rawOutputPath() -> String? {
    let arguments = Array(CommandLine.arguments.dropFirst())
    var index = 0
    var literal = false
    while index < arguments.count {
        let argument = arguments[index]
        if argument == "--" { literal = true; index += 1; continue }
        if literal { index += 1; continue }
        if argument == "--output", index + 1 < arguments.count, !arguments[index + 1].hasPrefix("--") { return arguments[index + 1] }
        if argument.hasPrefix("--output=") { return String(argument.dropFirst("--output=".count)).nilIfEmpty }
        index += 1
    }
    return nil
}

func writeText(_ text: String, to path: String) throws {
    let url = URL(fileURLWithPath: (path as NSString).expandingTildeInPath)
    do {
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data(text.utf8).write(to: url, options: .atomic)
    } catch {
        throw CLIError.permission("Could not write the requested output file: \(url.path)")
    }
}

func makeEnvelope(command: String?, data: Any?, error: CLIError?, started: Date, gui: Bool?, verbose: Bool) -> [String: Any] {
    var metadata: [String: Any] = ["cli_version": ElvoraCLI.version, "schema_version": ElvoraCLI.schemaVersion]
    metadata["elapsed_ms"] = Int(Date().timeIntervalSince(started) * 1000)
    if let gui { metadata["gui_connected"] = gui }
    if verbose {
        metadata["app_version"] = appVersion()
        metadata["executable"] = CommandLine.arguments.first.map { URL(fileURLWithPath: $0).lastPathComponent } ?? "elvora"
    }
    var object: [String: Any] = [
        "success": error == nil,
        "command": command ?? attemptedCommandName(),
        "data": data ?? NSNull(),
        "error": error.map { value -> [String: Any] in
            var payload: [String: Any] = ["code": value.code, "message": value.message]
            if let details = value.details { payload["details"] = details }
            return payload
        } ?? NSNull(),
        "metadata": metadata,
    ]
    if object["command"] as? String == "" { object["command"] = "help" }
    return object
}

/// A parse failure happens before the command is matched. Report only a known command path, never
/// the raw arguments: an option value or a file path must not be echoed into an error envelope.
func attemptedCommandName() -> String {
    let positionals = Array(CommandLine.arguments.dropFirst().prefix { !$0.hasPrefix("-") })
    var best: [String] = []
    for spec in CLICommandSpec.specs {
        for name in spec.names {
            let parts = name.split(separator: " ").map(String.init)
            guard parts.count > best.count, positionals.count >= parts.count, Array(positionals.prefix(parts.count)) == parts else { continue }
            best = parts
        }
    }
    return best.isEmpty ? "unknown" : best.joined(separator: " ")
}

/// JSONSerialization refuses dates, URLs and dictionaries with non-string keys. Command data is
/// assembled from Foundation models, so convert those to their stable text forms rather than
/// silently dropping a whole response (a failure an AI caller cannot diagnose).
func jsonSafe(_ value: Any) -> Any {
    if value is NSNull { return value }
    // JSONSerialization bridges NSNumber(0) to Bool and would turn an integer zero (the
    // saved theme is 0) into `false`. Keep CFBoolean booleans distinct from numeric values.
    if let number = value as? NSNumber {
        if CFGetTypeID(number) == CFBooleanGetTypeID() { return number.boolValue }
        switch String(cString: number.objCType) {
        case "f", "d": return number.doubleValue.isFinite ? number.doubleValue : String(describing: number.doubleValue)
        default: return number.int64Value
        }
    }
    if let value = value as? String { return value }
    if let value = value as? Bool { return value }
    if let value = value as? Int { return value }
    if let value = value as? Int8 { return Int(value) }
    if let value = value as? Int16 { return Int(value) }
    if let value = value as? Int32 { return Int(value) }
    if let value = value as? Int64 { return value }
    if let value = value as? UInt { return value }
    if let value = value as? UInt8 { return UInt(value) }
    if let value = value as? UInt16 { return UInt(value) }
    if let value = value as? UInt32 { return UInt(value) }
    if let value = value as? UInt64 { return value }
    if let value = value as? Double { return value.isFinite ? value : String(describing: value) }
    if let value = value as? Float { return value.isFinite ? Double(value) : String(describing: value) }
    if let value = value as? Date { return ISO8601DateFormatter().string(from: value) }
    if let value = value as? URL { return value.path }
    if let value = value as? Data { return value.base64EncodedString() }
    if let value = value as? [Any] { return value.map(jsonSafe) }
    if let value = value as? Set<AnyHashable> { return value.map { jsonSafe($0.base) } }
    if let value = value as? [AnyHashable: Any] {
        var result: [String: Any] = [:]
        for (key, entry) in value { result[String(describing: key)] = jsonSafe(entry) }
        return result
    }
    let mirror = Mirror(reflecting: value)
    if mirror.displayStyle == .optional {
        guard let child = mirror.children.first else { return NSNull() }
        return jsonSafe(child.value)
    }
    return String(describing: value)
}

func printJSON(_ object: [String: Any]) {
    let safe = jsonSafe(object)
    guard JSONSerialization.isValidJSONObject(safe), let data = try? JSONSerialization.data(withJSONObject: safe, options: [.sortedKeys]),
          let text = String(data: data, encoding: .utf8) else {
        FileHandle.standardError.write(Data("elvora: could not encode this response as JSON\n".utf8))
        return
    }
    print(text)
}

func write(_ object: [String: Any], to path: String) throws {
    let safe = jsonSafe(object)
    guard JSONSerialization.isValidJSONObject(safe), let data = try? JSONSerialization.data(withJSONObject: safe, options: [.sortedKeys, .prettyPrinted]) else {
        throw CLIError.internalError("could not encode the response")
    }
    let url = URL(fileURLWithPath: (path as NSString).expandingTildeInPath)
    try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
    try data.write(to: url, options: .atomic)
}

func human(_ data: Any?) -> String {
    guard let data else { return "" }
    if let text = data as? String { return text }
    if JSONSerialization.isValidJSONObject(data), let encoded = try? JSONSerialization.data(withJSONObject: data, options: [.prettyPrinted, .sortedKeys]),
       let text = String(data: encoded, encoding: .utf8) { return text }
    return String(describing: data)
}

func jsonObject<T: Encodable>(_ value: T) -> Any {
    let encoder = JSONEncoder()
    encoder.dateEncodingStrategy = .iso8601
    guard let data = try? encoder.encode(value), let object = try? JSONSerialization.jsonObject(with: data) else { return [:] }
    return object
}

// MARK: - Common helpers

func versionData() -> [String: Any] {
    ["cli_version": ElvoraCLI.version, "schema_version": ElvoraCLI.schemaVersion, "app_version": appVersion(),
     "app_bundle": ownAppBundle()?.path ?? NSNull(), "bundle_identifier": ElvoraPreferences.bundleIdentifier]
}

func appVersion() -> String {
    if let value = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String, !value.isEmpty { return value }
    if let app = ownAppBundle() { return appVersion(of: app) }
    return "not_installed"
}

func appVersion(of app: URL) -> String {
    if let info = NSDictionary(contentsOf: app.appendingPathComponent("Contents/Info.plist")) as? [String: Any],
       let version = info["CFBundleShortVersionString"] as? String { return version }
    return "unknown"
}

/// The app bundle this CLI actually runs from, not an unrelated Elvora in /Applications. A
/// standalone CLI reports `not_installed` for the app rather than borrowing another build's version.
func ownAppBundle() -> URL? {
    let environment = ProcessInfo.processInfo.environment
    var candidates: [URL] = []
    if let path = environment["ELVORA_APP"] { candidates.append(URL(fileURLWithPath: path)) }
    if Bundle.main.bundleURL.pathExtension == "app" { candidates.append(Bundle.main.bundleURL) }
    if let executable = Bundle.main.executableURL {
        var ancestor = executable.deletingLastPathComponent()
        for _ in 0..<6 {
            if ancestor.pathExtension == "app" { candidates.append(ancestor) }
            let parent = ancestor.deletingLastPathComponent()
            if parent.path == ancestor.path { break }
            ancestor = parent
        }
    }
    return candidates.first { $0.pathExtension == "app" && FileManager.default.fileExists(atPath: $0.appendingPathComponent("Contents/Info.plist").path) }
}

/// The bundle this CLI runs from, or an installed app it can control when run standalone.
func appBundle() -> URL? {
    if let own = ownAppBundle() { return own }
    let installed = [URL(fileURLWithPath: "/Applications/Elvora.app"),
                     FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Applications/Elvora.app")]
    return installed.first { $0.pathExtension == "app" && FileManager.default.fileExists(atPath: $0.appendingPathComponent("Contents/Info.plist").path) }
}

func sourceRoot() -> URL? {
    var folder = URL(fileURLWithPath: FileManager.default.currentDirectoryPath)
    for _ in 0..<8 {
        if FileManager.default.fileExists(atPath: folder.appendingPathComponent("Package.swift").path) { return folder }
        let parent = folder.deletingLastPathComponent()
        if parent.path == folder.path { break }
        folder = parent
    }
    if let executable = Bundle.main.executableURL {
        var folder = executable.deletingLastPathComponent()
        for _ in 0..<8 {
            if FileManager.default.fileExists(atPath: folder.appendingPathComponent("Package.swift").path) { return folder }
            let parent = folder.deletingLastPathComponent()
            if parent.path == folder.path { break }
            folder = parent
        }
    }
    return nil
}

func controlSnapshot() -> AppControlSnapshot? {
    do {
        return try AppControlClient().snapshot(timeout: 2)
    } catch {
        if ProcessInfo.processInfo.environment["ELVORA_CONTROL_DEBUG"] != nil {
            FileHandle.standardError.write(Data("control: \(String(describing: error))\n".utf8))
        }
        return nil
    }
}

struct ProcessResult {
    var status: Int32
    var stdout: Data
    var stderr: String
    var timedOut: Bool
}

func runProcess(_ executable: URL, _ arguments: [String], cwd: URL? = nil, timeout: TimeInterval? = nil, environment: [String: String]? = nil) throws -> ProcessResult {
    let folder = FileManager.default.temporaryDirectory.appendingPathComponent("elvora-cli-\(UUID().uuidString)")
    try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: folder) }
    let output = folder.appendingPathComponent("stdout")
    let errors = folder.appendingPathComponent("stderr")
    FileManager.default.createFile(atPath: output.path, contents: nil)
    FileManager.default.createFile(atPath: errors.path, contents: nil)
    let outHandle = try FileHandle(forWritingTo: output)
    let errHandle = try FileHandle(forWritingTo: errors)
    let process = Process()
    process.executableURL = executable
    process.arguments = arguments
    process.currentDirectoryURL = cwd
    if let environment { process.environment = ProcessInfo.processInfo.environment.merging(environment) { $1 } }
    process.standardOutput = outHandle
    process.standardError = errHandle
    try process.run()
    var timedOut = false
    let killer = DispatchWorkItem {
        guard process.isRunning else { return }
        timedOut = true
        process.terminate()
        DispatchQueue.global().asyncAfter(deadline: .now() + 1) {
            if process.isRunning { kill(process.processIdentifier, SIGKILL) }
        }
    }
    if let timeout { DispatchQueue.global().asyncAfter(deadline: .now() + timeout, execute: killer) }
    process.waitUntilExit()
    killer.cancel()
    try? outHandle.close()
    try? errHandle.close()
    let out = (try? Data(contentsOf: output)) ?? Data()
    let err = (try? String(contentsOf: errors, encoding: .utf8)) ?? ""
    if timedOut { throw CLIError.timeout("\(executable.lastPathComponent) did not finish in \(Int(timeout ?? 0)) s") }
    return ProcessResult(status: process.terminationStatus, stdout: out, stderr: err, timedOut: false)
}

func parseDuration(_ text: String, now: Date = Date()) -> Date? {
    let lower = text.lowercased()
    if lower.hasSuffix("m"), let value = Double(lower.dropLast()) { return now.addingTimeInterval(-value * 60) }
    if lower.hasSuffix("h"), let value = Double(lower.dropLast()) { return now.addingTimeInterval(-value * 3600) }
    if lower.hasSuffix("d"), let value = Double(lower.dropLast()) { return now.addingTimeInterval(-value * 86400) }
    if lower.hasSuffix("s"), let value = Double(lower.dropLast()) { return now.addingTimeInterval(-value) }
    return ISO8601DateFormatter().date(from: text) ?? nil
}

func requireConfirmation(_ context: Context, _ action: String) throws {
    guard context.options.has("yes") else {
        if isatty(STDIN_FILENO) == 1 {
            FileHandle.standardError.write(Data("\(action) [y/N] ".utf8))
            let answer = readLine()?.lowercased() ?? ""
            guard answer == "y" || answer == "yes" else { throw CLIError.cancelled("cancelled") }
            return
        }
        throw CLIError.invalidArguments("\(action) needs --yes when no interactive terminal is attached")
    }
}

func byteText(_ bytes: Int64) -> String { ByteCountFormatter.string(fromByteCount: bytes, countStyle: .file) }

func helpText() -> String {
    var lines = [
        "Elvora \(ElvoraCLI.version) — inspect and operate Elvora from a terminal.",
        "",
        "Usage: elvora <group> [command] [arguments] [--json] [options]",
        "",
        "Command groups:",
    ]
    let groups = Dictionary(grouping: CLICommandSpec.specs) { $0.name.split(separator: " ").first.map(String.init) ?? $0.name }
    for group in groups.keys.sorted() {
        let names = groups[group]!.map(\.name).sorted()
        lines.append("  \(group.padding(toLength: 16, withPad: " ", startingAt: 0)) \(names.joined(separator: ", "))")
    }
    lines += ["", "Start with `elvora capabilities --json`, then `elvora status --json`.", "Use `elvora help <command>` for arguments."]
    return lines.joined(separator: "\n")
}