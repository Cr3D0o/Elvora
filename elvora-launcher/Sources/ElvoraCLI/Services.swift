import Darwin
import ElvoraCore
import Foundation

// MARK: - Library

struct LibraryView {
    var games: [Game]
    var roots: [String: URL]
    var folders: [GameLibrary.FolderStatus]
    var incomplete: [URL]
    var source: String
}

func loadLibrary(directory: URL? = nil) throws -> LibraryView {
    if let directory {
        let folder = directory.standardizedFileURL
        var isFolder: ObjCBool = false
        guard FileManager.default.fileExists(atPath: folder.path, isDirectory: &isFolder), isFolder.boolValue else {
            throw CLIError.notFound("Not a readable folder: \(folder.path)")
        }
        guard FileManager.default.isReadableFile(atPath: folder.path) else {
            throw CLIError.permission("The folder cannot be read: \(folder.path)")
        }
        let survey = GameLibrary.survey(folder)
        return LibraryView(games: survey.games, roots: Dictionary(uniqueKeysWithValues: survey.games.map { ($0.id, folder) }),
                           folders: [GameLibrary.FolderStatus(url: folder, connected: true, games: survey.games.count)],
                           incomplete: survey.incomplete, source: "directory")
    }
    let folders = ElvoraPreferences.libraryFolders().map { URL(fileURLWithPath: $0) }
    let survey = GameLibrary.survey(roots: folders)
    return LibraryView(games: survey.games, roots: survey.roots, folders: survey.folders, incomplete: survey.incomplete, source: "preferences")
}

struct ResolvedGame {
    var game: Game
    var root: URL
}

func resolveGame(_ identifier: String, in library: LibraryView? = nil) throws -> ResolvedGame {
    let view = try library ?? loadLibrary()
    let text = identifier.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !text.isEmpty else { throw CLIError.invalidArguments("a game ID or title ID is required") }
    let path = URL(fileURLWithPath: (text as NSString).expandingTildeInPath).standardizedFileURL.path
    let exact = view.games.filter { $0.id == text || $0.folder.standardizedFileURL.path == path || $0.titleID.caseInsensitiveCompare(text) == .orderedSame }
    if exact.count == 1, let game = exact.first, let root = view.roots[game.id] {
        return ResolvedGame(game: game, root: root)
    }
    if exact.count > 1 {
        throw CLIError("AMBIGUOUS_GAME", "More than one game has title ID \(text); use the stable game ID (its folder path).", exit: 2,
                       details: ["matches": exact.map(\.id).joined(separator: "\n")])
    }
    let folded = text.folding(options: [.caseInsensitive, .diacriticInsensitive], locale: .current)
    let named = view.games.filter { $0.name.folding(options: [.caseInsensitive, .diacriticInsensitive], locale: .current) == folded }
    if named.count == 1, let game = named.first, let root = view.roots[game.id] {
        return ResolvedGame(game: game, root: root)
    }
    throw CLIError("GAME_NOT_FOUND", "The requested game could not be found.", exit: 3, details: ["identifier": identifier])
}

func gameRoot(_ game: Game, in library: LibraryView) -> URL? {
    library.roots[game.id] ?? library.folders.map(\.url).first { game.folder.standardizedFileURL.path.hasPrefix($0.standardizedFileURL.path + "/") }
}

struct GameInstallState {
    var record: InstallRecord?
    var installed: Bool
    var outdated: Bool
    var state: String
}

func installState(of game: Game, root: URL) -> GameInstallState {
    let bundle = Installer.bundle(for: game, root: root)
    let record = Installer.record(of: bundle)
    // A decoy has no executable even if a stale `.Elvora` record exists beside it.
    let installed = !game.isDecoy && record != nil
    let toolkit = Toolkit.locate()
    let outdated = installed && toolkit.map { $0.version != record?.toolkit } ?? false
    let state: String
    if game.executable == .xbox { state = "xbox" }
    else if game.isDecoy { state = "decoy" }
    else if installed { state = outdated ? "installed_outdated" : "installed" }
    else if game.executable == .unreadable { state = "unreadable" }
    else { state = "locked" }
    return GameInstallState(record: record, installed: installed, outdated: outdated, state: state)
}

func executableName(_ executable: Game.Executable) -> String {
    switch executable {
    case .elf: return "elf"
    case .container: return "self"
    case .unreadable: return "unreadable"
    case .xbox: return "xbox"
    case .native: return "native"
    }
}

func gameObject(_ game: Game, root: URL, detailed: Bool = false) -> [String: Any] {
    let install = installState(of: game, root: root)
    var object: [String: Any] = [
        "id": game.id,
        "title_id": game.titleID,
        "title": game.name,
        "version": game.version,
        "folder": game.folder.path,
        "executable": executableName(game.executable),
        "platform": game.executable == .native ? "native" : (game.executable == .xbox ? "xbox" : "ps5"),
        "state": install.state,
        "installed": install.installed,
        "outdated": install.outdated,
        "decoy": game.isDecoy,
        "addons": game.addons.count,
        "update": game.update?.version ?? NSNull(),
        "icon": game.icon?.path ?? NSNull(),
        "background": game.background?.path ?? NSNull(),
        "music": game.music?.path ?? NSNull(),
    ]
    if let xbox = game.xbox {
        object["xbox"] = ["identifier": xbox.identifier, "title": xbox.titleName, "executable": xbox.executable, "image_base": xbox.imageBase,
                          "entry_rva": xbox.entryRVA, "image_size": xbox.imageSize]
    }
    if let record = install.record {
        let bundlePath: String = Installer.bundle(for: game, root: root).path
        var installation: [String: Any] = ["toolkit": record.toolkit, "date": ISO8601DateFormatter().string(from: record.date),
                                           "source": record.source, "bundle": bundlePath]
        installation["update"] = record.update ?? NSNull()
        object["installation"] = installation
    }
    if detailed {
        object["size_bytes"] = game.decoySizeBytes ?? GameLibrary.size(of: game.folder)
        object["size"] = byteText(game.decoySizeBytes ?? GameLibrary.size(of: game.folder))
        object["age_levels"] = game.ageLevels.map { $0 as Any } ?? [:]
        object["addon_list"] = game.addons.map { ["name": $0.name, "label": $0.label, "folder": $0.folder.path] }
        if let update = game.update { object["update_detail"] = ["version": update.version, "folder": update.folder.path] }
    }
    return object
}

// MARK: - Operations

struct CLIOperation: Codable, Equatable {
    var id: String
    var type: String
    var gameID: String?
    var titleID: String?
    var gameName: String?
    var status: String
    var stage: String?
    var fraction: Double?
    var started: Date
    var updated: Date
    var finished: Date?
    var pid: Int32?
    var exitCode: Int32?
    var errorCode: String?
    var message: String?
    var logFile: String?
    var output: String?

    var isTerminal: Bool { ["completed", "failed", "cancelled", "interrupted"].contains(status) }

    var object: [String: Any] {
        var value: [String: Any] = ["id": id, "type": type, "status": status, "started": ISO8601DateFormatter().string(from: started),
                                     "updated": ISO8601DateFormatter().string(from: updated)]
        if let gameID { value["game_id"] = gameID }
        if let titleID { value["title_id"] = titleID }
        if let gameName { value["game"] = gameName }
        if let stage { value["stage"] = stage }
        if let fraction { value["fraction"] = fraction; value["percent"] = Int((fraction * 100).rounded()) }
        if let finished { value["finished"] = ISO8601DateFormatter().string(from: finished) }
        if let pid { value["pid"] = pid }
        if let exitCode { value["exit_code"] = exitCode }
        if let errorCode { value["error_code"] = errorCode }
        if let message { value["message"] = message }
        if let logFile { value["log_file"] = logFile }
        if let output { value["output"] = output }
        return value
    }
}

final class OperationsStore {
    static let shared = OperationsStore()
    let folder = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support/Elvora/CLI")
    var file: URL { folder.appendingPathComponent("operations.json") }
    private var lockFile: URL { folder.appendingPathComponent("operations.lock") }
    private let lock = NSLock()

    /// The operations file is shared by every CLI process. NSLock only covers this process, so the
    /// read-modify-write is also held under an advisory file lock; concurrent installs or launches
    /// cannot overwrite each other's records.
    private func withFileLock<T>(_ body: () -> T) -> T {
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let fd = open(lockFile.path, O_CREAT | O_RDWR, S_IRUSR | S_IWUSR)
        guard fd >= 0 else { return body() }
        let locked = flock(fd, LOCK_EX) == 0
        defer {
            if locked { flock(fd, LOCK_UN) }
            close(fd)
        }
        return body()
    }

    func all() -> [CLIOperation] {
        lock.lock(); defer { lock.unlock() }
        return withFileLock { read() }
    }

    func find(_ id: String) -> CLIOperation? { all().first { $0.id == id || $0.id.hasPrefix(id) } }

    func begin(type: String, game: Game? = nil, output: String? = nil) -> CLIOperation {
        let now = Date()
        let operation = CLIOperation(id: "op_\(UUID().uuidString.lowercased())", type: type, gameID: game?.id, titleID: game?.titleID,
                                     gameName: game?.name, status: "running", stage: nil, fraction: nil, started: now, updated: now, finished: nil,
                                     pid: getpid(), exitCode: nil, errorCode: nil, message: nil, logFile: nil, output: output)
        lock.lock(); defer { lock.unlock() }
        return withFileLock {
            var values = read()
            values.insert(operation, at: 0)
            write(Array(values.prefix(100)))
            return operation
        }
    }

    @discardableResult
    func update(_ id: String, _ change: (inout CLIOperation) -> Void) -> CLIOperation? {
        lock.lock(); defer { lock.unlock() }
        return withFileLock {
            var values = read()
            guard let index = values.firstIndex(where: { $0.id == id }) else { return nil }
            change(&values[index])
            values[index].updated = Date()
            write(values)
            return values[index]
        }
    }

    func finish(_ id: String, status: String, exit: Int32, stage: String? = nil, message: String? = nil, output: String? = nil, error: String? = nil) {
        _ = update(id) { operation in
            operation.status = status
            operation.finished = Date()
            operation.exitCode = exit
            if let stage { operation.stage = stage }
            if let message { operation.message = message }
            if let output { operation.output = output }
            if let error { operation.errorCode = error }
        }
    }

    private func read() -> [CLIOperation] {
        guard let data = try? Data(contentsOf: file) else { return [] }
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .iso8601
        return (try? decoder.decode([CLIOperation].self, from: data)) ?? []
    }

    private func write(_ values: [CLIOperation]) {
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .iso8601
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        guard let data = try? encoder.encode(values) else { return }
        try? data.write(to: file, options: .atomic)
    }
}

// MARK: - Settings

enum SettingKind: String {
    case string, boolean, integer, number, stringArray, json, choice
}

struct SettingSpec {
    var key: String
    var kind: SettingKind
    var defaultValue: Any?
    var allowed: [String]?
    /// A stored integer with friendly names, such as the theme's LookStyle raw value.
    var choices: [String: Int]?
    var minimum: Double?
    var maximum: Double?
    var restart: Bool = false
    var sensitive: Bool = false
    var description: String
}

enum SettingsCatalogue {
    private static func isBoolean(_ value: Any) -> Bool {
        guard let number = value as? NSNumber else { return false }
        return CFGetTypeID(number) == CFBooleanGetTypeID()
    }

    static let specs: [SettingSpec] = [
        .init(key: "onboarded", kind: .boolean, defaultValue: false, description: "whether the first-run setup has been completed"),
        .init(key: "theme", kind: .choice, defaultValue: 0, choices: ["cosmic": 0, "aurora": 1, "sunset": 2, "glass": 3],
              description: "built-in interface theme (cosmic, aurora, sunset or glass)"),
        .init(key: "accent", kind: .string, defaultValue: nil, allowed: ["blue", "mint", "coral", "violet", "gold", "white", "ice"], description: "accent colour (nil follows the theme)"),
        .init(key: "backdrop", kind: .string, defaultValue: "theme", allowed: ["theme", "image", "video"], description: "home backdrop source"),
        .init(key: "gameArtwork", kind: .boolean, defaultValue: true, description: "show the selected game's artwork"),
        .init(key: "reducedMotion", kind: .boolean, defaultValue: false, description: "reduce interface motion"),
        .init(key: "sounds", kind: .boolean, defaultValue: true, description: "play interface sounds"),
        .init(key: "soundVolume", kind: .integer, defaultValue: nil, minimum: 0, maximum: 100, description: "interface sound volume in percent"),
        .init(key: "musicVolume", kind: .integer, defaultValue: nil, minimum: 0, maximum: 100, description: "menu music volume in percent"),
        .init(key: "launcherVolume", kind: .integer, defaultValue: nil, minimum: 0, maximum: 100, description: "launcher volume in percent"),
        .init(key: "checkUpdates", kind: .boolean, defaultValue: nil, description: "check GitHub for updates (nil follows the default)"),
        .init(key: "updateChannel", kind: .string, defaultValue: nil, allowed: ["stable", "nightly"], description: "update channel (nil is stable)"),
        .init(key: "hideWhilePlaying", kind: .boolean, defaultValue: false, description: "hide the launcher while a game runs"),
        .init(key: "reduceTransparency", kind: .boolean, defaultValue: nil, description: "use solid Glass surfaces"),
        .init(key: "pushToTalk", kind: .boolean, defaultValue: nil, description: "send party voice only while the talk key is held"),
        .init(key: "noiseSuppression", kind: .boolean, defaultValue: nil, description: "use microphone noise suppression"),
        .init(key: "browserPlay", kind: .boolean, defaultValue: nil, description: "enable browser play"),
        .init(key: "browserPlayAlways", kind: .boolean, defaultValue: nil, description: "keep the browser-play server running"),
        .init(key: "phoneServer", kind: .boolean, defaultValue: nil, description: "enable the phone controller server"),
        .init(key: "discordPresence", kind: .boolean, defaultValue: nil, description: "show the running game on Discord"),
        .init(key: "discordJoin", kind: .boolean, defaultValue: nil, description: "show a Join button on Discord"),
        .init(key: "nowPlayingCard", kind: .boolean, defaultValue: nil, description: "show the Now playing card"),
        .init(key: "nowPlayingShare", kind: .boolean, defaultValue: nil, description: "share Now playing with friends"),
        .init(key: "clips", kind: .boolean, defaultValue: nil, description: "keep a replay buffer for clips"),
        .init(key: "clipLength", kind: .integer, defaultValue: nil, minimum: 5, maximum: 300, description: "clip replay length in seconds"),
        .init(key: "saveSync", kind: .boolean, defaultValue: nil, description: "keep saves in sync"),
        .init(key: "syncFolder", kind: .string, defaultValue: nil, sensitive: true, description: "save-sync folder"),
        .init(key: "profileName", kind: .string, defaultValue: nil, sensitive: true, description: "profile display name"),
        .init(key: "screenshotsFolder", kind: .string, defaultValue: nil, sensitive: true, description: "screenshot folder"),
        .init(key: "fontsFolder", kind: .string, defaultValue: nil, sensitive: true, description: "custom system-font folder"),
        .init(key: "alwaysShowHiddenTrophies", kind: .boolean, defaultValue: nil, description: "reveal hidden trophies before they are earned"),
        .init(key: "controllerVibration", kind: .boolean, defaultValue: nil, description: "use controller vibration"),
        .init(key: "controllerLight", kind: .string, defaultValue: nil, description: "controller light-bar colour"),
        .init(key: "confirmCircle", kind: .boolean, defaultValue: nil, description: "use Circle to confirm"),
        .init(key: "stickDeadzone", kind: .integer, defaultValue: nil, minimum: 0, maximum: 50, description: "controller stick dead zone in percent"),
        .init(key: "prepareNewGames", kind: .boolean, defaultValue: nil, description: "prepare new games in the background"),
        .init(key: "fullScreen", kind: .boolean, defaultValue: nil, description: "start the launcher full screen"),
        .init(key: "pauseOnMenu", kind: .boolean, defaultValue: nil, description: "pause the game when the menu opens"),
        .init(key: "glassTransparency", kind: .integer, defaultValue: nil, minimum: 0, maximum: 100, description: "Glass window transparency in percent"),
        .init(key: "glassArtwork", kind: .boolean, defaultValue: nil, description: "show game artwork over the Glass window"),
        .init(key: "menuMusicFile", kind: .string, defaultValue: nil, sensitive: true, description: "custom menu music file"),
        .init(key: "steamGames", kind: .boolean, defaultValue: nil, description: "create Steam shortcuts for games"),
        .init(key: "steamFullscreen", kind: .boolean, defaultValue: nil, description: "start full screen from Steam"),
    ]

    /// The persisted `Preferences` fields the GUI decodes. JSONDecoder ignores unknown keys, but a
    /// known key with the wrong JSON type makes `Preferences.load()` fall back to first-start and
    /// can lose every setting. `config import` must reject that before writing.
    private static let documentTypes: [String: String] = [
        "onboarded": "boolean", "theme": "choice", "accent": "string", "customTheme": "string",
        "backdrop": "string", "backdropFile": "string", "menuMusicFile": "string", "gameArtwork": "boolean",
        "glassTransparency": "integer", "glassArtwork": "boolean", "reducedMotion": "boolean", "sounds": "boolean",
        "soundVolume": "integer", "musicVolume": "integer", "launcherVolume": "integer", "checkUpdates": "boolean",
        "updateChannel": "string", "hideWhilePlaying": "boolean", "reduceTransparency": "boolean", "pushToTalk": "boolean",
        "noiseSuppression": "boolean", "talkKey": "object", "friendsJoin": "boolean", "browserPlay": "boolean",
        "phoneServer": "boolean", "browserPlayAlways": "boolean", "togetherServer": "string", "discordPresence": "boolean",
        "discordJoin": "boolean", "nowPlayingCard": "boolean", "nowPlayingShare": "boolean", "clips": "boolean",
        "clipLength": "integer", "saveSync": "boolean", "syncFolder": "string", "syncThrough": "string",
        "profileName": "string", "gamesFolders": "string_array", "gamesFolder": "string", "screenshotsFolder": "string",
        "fontsFolder": "string", "cjkGames": "string_array", "alwaysShowHiddenTrophies": "boolean", "controllerVibration": "boolean",
        "steamUser": "string", "steamGames": "boolean", "steamFullscreen": "boolean", "controllerLight": "string",
        "confirmCircle": "boolean", "stickDeadzone": "integer", "assistPlayerOne": "string", "engine": "string",
        "customToolkit": "string", "prepareNewGames": "boolean", "fullScreen": "boolean", "pauseOnMenu": "boolean",
        "shortcuts": "object", "powerProfiles": "object", "games": "object", "displayDefaults": "object",
        "preferencesVersion": "integer", "lastPlayed": "object",
    ]

    private static func isDictionary(_ value: Any) -> Bool { value is [String: Any] }

    static func documentProblems(in object: [String: Any]) -> [[String: String]] {
        var result: [[String: String]] = []
        for (key, value) in object {
            guard let type = documentTypes[key] else {
                result.append(["key": key, "problem": "unknown top-level preference"])
                continue
            }
            let ok: Bool
            switch type {
            case "boolean": ok = isBoolean(value)
            case "integer": ok = value is Int && !isBoolean(value)
            case "string": ok = value is String
            case "string_array": ok = value is [String]
            case "object": ok = isDictionary(value)
            case "choice": ok = value is Int && !isBoolean(value)
            default: ok = false
            }
            if !ok {
                let noun = type.replacingOccurrences(of: "_", with: " ")
                let article = noun.hasPrefix("object") || noun.hasPrefix("array") ? "an" : "a"
                result.append(["key": key, "problem": "expected \(article) \(noun)"])
            }
        }
        result += SettingsCatalogue.problems(in: object)
        if let games = object["games"] as? [String: Any] {
            for (id, value) in games where !isDictionary(value) {
                result.append(["key": "games.\(id)", "problem": "expected a game-settings object"])
            }
        }
        if let played = object["lastPlayed"] as? [String: Any] {
            for (id, value) in played where !(value is Double) && !(value is Int) {
                result.append(["key": "lastPlayed.\(id)", "problem": "expected a date interval"])
            }
        }
        return result
    }

    static func find(_ key: String) -> SettingSpec? { specs.first { $0.key == key } }

    static func value(_ spec: SettingSpec) -> Any? {
        let object = ElvoraPreferences.dictionary() ?? [:]
        return object[spec.key] ?? spec.defaultValue
    }

    static func isSet(_ spec: SettingSpec) -> Bool { (ElvoraPreferences.dictionary() ?? [:])[spec.key] != nil }

    /// Known preference keys whose stored JSON type or value is not usable by the GUI.
    static func problems(in object: [String: Any]) -> [[String: String]] {
        var problems: [[String: String]] = []
        for spec in specs {
            guard let value = object[spec.key] else { continue }
            switch spec.kind {
            case .boolean:
                if !isBoolean(value) { problems.append(["key": spec.key, "problem": "expected a boolean"]) }
            case .integer:
                guard let number = value as? Int else { problems.append(["key": spec.key, "problem": "expected an integer"]); continue }
                if let minimum = spec.minimum, Double(number) < minimum { problems.append(["key": spec.key, "problem": "below \(Int(minimum))"]); }
                if let maximum = spec.maximum, Double(number) > maximum { problems.append(["key": spec.key, "problem": "above \(Int(maximum))"]); }
            case .choice:
                guard let number = value as? Int, spec.choices?.values.contains(number) == true else {
                    problems.append(["key": spec.key, "problem": "expected one of \(spec.choices?.keys.sorted().joined(separator: ", ") ?? "the allowed choices")"])
                    continue
                }
            case .string:
                guard let text = value as? String else { problems.append(["key": spec.key, "problem": "expected a string"]); continue }
                if let allowed = spec.allowed, !allowed.contains(text) { problems.append(["key": spec.key, "problem": "expected one of \(allowed.joined(separator: ", "))"]); }
            case .number:
                if !(value is Double) && !(value is Int) { problems.append(["key": spec.key, "problem": "expected a number"]) }
            case .stringArray:
                if !(value is [String]) { problems.append(["key": spec.key, "problem": "expected an array of strings"]) }
            case .json:
                break
            }
        }
        return problems
    }

    static func parse(_ text: String, as spec: SettingSpec) throws -> Any {
        switch spec.kind {
        case .boolean:
            switch text.lowercased() {
            case "true", "1", "yes", "on": return true
            case "false", "0", "no", "off": return false
            default: throw CLIError.invalidArguments("\(spec.key) is a boolean: use true or false")
            }
        case .integer:
            guard let value = Int(text) else { throw CLIError.invalidArguments("\(spec.key) is an integer") }
            if let minimum = spec.minimum, Double(value) < minimum { throw CLIError.invalidArguments("\(spec.key) must be at least \(Int(minimum))") }
            if let maximum = spec.maximum, Double(value) > maximum { throw CLIError.invalidArguments("\(spec.key) must be at most \(Int(maximum))") }
            return value
        case .number:
            guard let value = Double(text) else { throw CLIError.invalidArguments("\(spec.key) is a number") }
            if let minimum = spec.minimum, value < minimum { throw CLIError.invalidArguments("\(spec.key) must be at least \(minimum)") }
            if let maximum = spec.maximum, value > maximum { throw CLIError.invalidArguments("\(spec.key) must be at most \(maximum)") }
            return value
        case .string:
            if let allowed = spec.allowed, !allowed.contains(text) {
                throw CLIError.invalidArguments("\(spec.key) is one of: \(allowed.joined(separator: ", "))")
            }
            return text
        case .choice:
            let names = spec.choices ?? [:]
            if let number = names[text.lowercased()] { return number }
            if let number = Int(text), names.values.contains(number) { return number }
            throw CLIError.invalidArguments("\(spec.key) is one of: \(names.keys.sorted().joined(separator: ", "))")
        case .stringArray:
            guard let data = text.data(using: .utf8), let value = try? JSONSerialization.jsonObject(with: data) as? [String] else {
                throw CLIError.invalidArguments("\(spec.key) is a JSON array of strings")
            }
            return value
        case .json:
            guard let data = text.data(using: .utf8), let value = try? JSONSerialization.jsonObject(with: data) else {
                throw CLIError.invalidArguments("\(spec.key) is JSON")
            }
            return value
        }
    }

    static func object(_ spec: SettingSpec, redact: Bool = false) -> [String: Any] {
        var value: Any = value(spec) ?? NSNull()
        if spec.kind == .choice, let number = value as? Int, let name = spec.choices?.first(where: { $0.value == number })?.key {
            value = name
        }
        if redact, spec.sensitive { value = value is NSNull ? NSNull() : "[redacted]" }
        var object: [String: Any] = [
            "key": spec.key, "type": spec.kind.rawValue, "value": value, "default": spec.defaultValue ?? NSNull(),
            "is_set": isSet(spec), "restart_required": spec.restart, "description": spec.description,
        ]
        if let allowed = spec.allowed { object["allowed"] = allowed }
        if let choices = spec.choices { object["allowed"] = choices.keys.sorted(); object["stored_values"] = choices }
        if let minimum = spec.minimum { object["minimum"] = minimum }
        if let maximum = spec.maximum { object["maximum"] = maximum }
        if redact, spec.sensitive { object["redacted"] = true }
        return object
    }
}

// MARK: - Logs

struct LogLine {
    var source: String
    var file: String
    var titleID: String?
    var timestamp: Date?
    var level: String
    var message: String

    var object: [String: Any] {
        var value: [String: Any] = ["source": source, "file": file, "level": level, "message": message]
        if let titleID { value["title_id"] = titleID }
        if let timestamp { value["timestamp"] = ISO8601DateFormatter().string(from: timestamp) }
        return value
    }
}

enum LogsService {
    static func gameLogFiles(game: Game? = nil) -> [URL] {
        let files = (try? FileManager.default.contentsOfDirectory(at: GameLog.folder, includingPropertiesForKeys: [.contentModificationDateKey], options: [.skipsHiddenFiles])) ?? []
        var logs = files.filter { $0.pathExtension == "log" || $0.pathExtension == "txt" }
        if let game {
            let prefix = game.titleID + "-"
            logs = logs.filter { $0.lastPathComponent == game.titleID + ".log" || $0.lastPathComponent.hasPrefix(prefix) }
        }
        return logs.sorted {
            let a = (try? $0.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate ?? .distantPast
            let b = (try? $1.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate ?? .distantPast
            return a > b
        }
    }

    static func read(game: Game? = nil, lines limit: Int = 100, level: String? = nil, since: Date? = nil, until: Date? = nil,
                     filter: String? = nil) -> [LogLine] {
        var entries: [LogLine] = []
        let needle = filter?.lowercased()
        for file in gameLogFiles(game: game) {
            let modified = (try? file.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate
            if let since, let modified, modified < since { continue }
            if let until, let modified, modified > until { continue }
            let text = GameLog.tail(file, bytes: 4 << 20)
            let titleID = file.lastPathComponent.split(separator: "-").first.map(String.init)?.replacingOccurrences(of: ".log", with: "")
            var timestamp: Date? = modified
            for line in text.split(separator: "\n", omittingEmptySubsequences: false).map(String.init) {
                if line.hasPrefix(Diagnosis.startMarker) {
                    let parts = line.split(separator: " ").map(String.init)
                    if parts.count >= 3 { timestamp = ISO8601DateFormatter().date(from: parts[2]) ?? timestamp }
                }
                let lower = line.lowercased()
                let lineLevel: String
                if lower.contains("fatal") || lower.contains("error") || lower.contains("failed") || lower.contains("crash") || lower.contains("abort") || lower.contains("unsupported") {
                    lineLevel = "error"
                } else if lower.contains("warning") || lower.contains("warn") || lower.contains("not implemented") {
                    lineLevel = "warn"
                } else {
                    lineLevel = "info"
                }
                if let level, level != lineLevel { continue }
                if let since, let timestamp, timestamp < since { continue }
                if let until, let timestamp, timestamp > until { continue }
                if let needle, !lower.contains(needle) { continue }
                entries.append(LogLine(source: "game", file: file.path, titleID: titleID, timestamp: timestamp, level: lineLevel, message: line))
            }
        }
        return Array(entries.suffix(limit))
    }

    static func appLogs(since: Date?, limit: Int, filter: String? = nil) -> [LogLine] {
        let last = since.map { "\(max(1, Int(Date().timeIntervalSince($0))))s" } ?? "1h"
        guard let result = try? runProcess(URL(fileURLWithPath: "/usr/bin/log"), ["show", "--predicate", "subsystem == \"org.elvora.launcher\"", "--style", "compact", "--last", last], timeout: 20) else { return [] }
        let text = String(decoding: result.stdout, as: UTF8.self)
        let needle = filter?.lowercased()
        return text.split(separator: "\n").compactMap { line -> LogLine? in
            let message = String(line)
            if let needle, !message.lowercased().contains(needle) { return nil }
            let lower = message.lowercased()
            let level = lower.contains("error") || lower.contains("fault") ? "error" : lower.contains("warning") ? "warn" : "info"
            return LogLine(source: "app", file: "unified", titleID: nil, timestamp: nil, level: level, message: message)
        }.suffix(limit)
    }
}

// MARK: - Diagnostics

func launcherProblem() -> LauncherProblem? {
    let file = LauncherHealth.defaultFolder.appendingPathComponent("problem.json")
    guard let data = try? Data(contentsOf: file) else { return nil }
    let decoder = JSONDecoder()
    decoder.dateDecodingStrategy = .iso8601
    return try? decoder.decode(LauncherProblem.self, from: data)
}

func runDiagnosticsHealth(games: [Game] = []) -> [String: Any] {
    var issues: [[String: Any]] = []
    var checks: [[String: Any]] = []
    func add(_ name: String, _ ok: Bool, _ detail: String, warning: Bool = false) {
        checks.append(["check": name, "ok": ok, "detail": detail])
        if !ok && !warning { issues.append(["check": name, "detail": detail]) }
    }
    let gui = controlSnapshot()
    add("control_channel", gui != nil, gui == nil ? "Elvora is not running; headless operations remain available" : "connected", warning: true)
    add("logs_folder", FileManager.default.fileExists(atPath: GameLog.folder.path) || FileManager.default.isWritableFile(atPath: GameLog.folder.deletingLastPathComponent().path), "~/Library/Logs/Elvora")
    add("backend", RustBackend.locate() != nil, RustBackend.locate()?.path ?? "elvora-backend is not built or bundled")
    add("engine", ArcaneEngine.locate() != nil, ArcaneEngine.locate()?.path ?? "arcane is not built or bundled")
    add("toolkit", Toolkit.locate() != nil, Toolkit.locate()?.root.path ?? "no unlock toolkit was found", warning: true)
    let roots = ElvoraPreferences.libraryFolders()
    add("library", !roots.isEmpty, roots.isEmpty ? "no games folders configured" : "\(roots.count) configured folder(s)")
    for folder in roots where !FileManager.default.fileExists(atPath: folder) { issues.append(["check": "library_folder", "detail": "\(folder) is not connected"]) }
    var gameHealth: [[String: Any]] = []
    for game in games {
        let file = GameLog.file(titleID: game.titleID)
        guard let text = try? String(contentsOf: file, encoding: .utf8), !text.isEmpty else { continue }
        if let diagnosis = Diagnosis.read(session: Diagnosis.lastSession(text)) {
            gameHealth.append(["title_id": game.titleID, "title": game.name, "diagnosis": diagnosis.report, "log": file.path])
        }
    }
    let problem = launcherProblem()
    return ["healthy": issues.isEmpty, "checks": checks, "issues": issues, "launcher_problem": problem.map(jsonObject) ?? NSNull(), "game_diagnoses": gameHealth]
}

func recentCrashFiles() -> [[String: Any]] {
    let folders = [FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Logs/DiagnosticReports")]
    var found: [[String: Any]] = []
    for folder in folders {
        let files = (try? FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: [.contentModificationDateKey, .fileSizeKey])) ?? []
        for file in files where file.pathExtension == "ips" || file.pathExtension == "crash" {
            guard file.lastPathComponent.localizedCaseInsensitiveContains("elvora") || file.lastPathComponent.localizedCaseInsensitiveContains("eboot") else { continue }
            let values = try? file.resourceValues(forKeys: [.contentModificationDateKey, .fileSizeKey])
            found.append(["file": file.path, "modified": values?.contentModificationDate.map { ISO8601DateFormatter().string(from: $0) } ?? NSNull(),
                          "size": values?.fileSize ?? 0])
        }
    }
    return Array(found.sorted { ($0["modified"] as? String ?? "") > ($1["modified"] as? String ?? "") }.prefix(100))
}

func makeDiagnosticsBundle(destination: URL, games: [Game], library: LibraryView, exact: Bool = false) throws -> [String: Any] {
    let folder = exact ? destination : destination.appendingPathComponent("Elvora Diagnostics \(ISO8601DateFormatter().string(from: Date()).replacingOccurrences(of: ":", with: "-"))")
    try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
    func writeJSON(_ value: Any, _ name: String) throws {
        // Never return success with a silently missing report file.
        let safe = jsonSafe(value)
        guard JSONSerialization.isValidJSONObject(safe) else {
            throw CLIError.internalError("could not encode \(name) for the diagnostic bundle")
        }
        let data = try JSONSerialization.data(withJSONObject: safe, options: [.prettyPrinted, .sortedKeys])
        try data.write(to: folder.appendingPathComponent(name), options: .atomic)
    }
    try writeJSON(redactedDiagnostic(runDiagnosticsHealth(games: games)), "health.json")
    try writeJSON(["version": versionData(), "macOS": ProcessInfo.processInfo.operatingSystemVersionString,
                   "architecture": hostArchitecture(), "host": "redacted", "app_bundle": ownAppBundle()?.lastPathComponent ?? NSNull()], "system.json")
    try writeJSON(ElvoraPreferences.redacted(ElvoraPreferences.dictionary() ?? [:]), "preferences-redacted.json")
    try writeJSON(["folders": library.folders.map { ["name": $0.url.lastPathComponent, "connected": $0.connected, "games": $0.games] },
                   "incomplete": library.incomplete.map { $0.lastPathComponent },
                   "games": games.map { diagnosticGame($0, root: gameRoot($0, in: library) ?? $0.folder) }], "library.json")
    try writeJSON(["engine": ArcaneEngine.version.map { $0 as Any } ?? NSNull(), "engine_path": ArcaneEngine.locate()?.lastPathComponent as Any? ?? NSNull(),
                   "backend": RustBackend.locate()?.lastPathComponent as Any? ?? NSNull(), "toolkit": Toolkit.locate()?.version as Any? ?? NSNull()], "services.json")
    var load = [Double](repeating: 0, count: 3)
    let loaded = getloadavg(&load, 3)
    let gui = controlSnapshot()
    try writeJSON(["cpu_count": ProcessInfo.processInfo.activeProcessorCount, "physical_memory_bytes": ProcessInfo.processInfo.physicalMemory,
                   "load_average": loaded > 0 ? load : [], "cli_process": redactedProcessInfo(processInfo(pid: getpid())),
                   "gui_process": redactedProcessInfo(gui.flatMap { processInfo(pid: $0.pid) })], "resources.json")
    try writeJSON(redactedDiagnostic(recentCrashFiles()), "crash-files.json")
    let logs = LogsService.read(lines: 500)
    var logText = logs.map { entry in
        let stamp = entry.timestamp.map { ISO8601DateFormatter().string(from: $0) } ?? ""
        return "[\(stamp)] [\(entry.level)] [\(entry.source)] \(entry.message)"
    }.joined(separator: "\n")
    logText = redactedText(logText)
    try logText.write(to: folder.appendingPathComponent("logs.txt"), atomically: true, encoding: .utf8)
    return ["path": folder.path, "files": (try? FileManager.default.contentsOfDirectory(atPath: folder.path).sorted()) ?? []]
}

/// Game metadata without absolute paths, for a report the user may share.
func diagnosticGame(_ game: Game, root: URL) -> [String: Any] {
    var object = gameObject(game, root: root, detailed: true)
    // `id` is the folder path in the shared model. A report keeps the title ID instead.
    object["id"] = game.titleID
    object["folder"] = game.folder.lastPathComponent
    for key in ["icon", "background", "music"] { object[key] = NSNull() }
    if var installation = object["installation"] as? [String: Any] {
        if let bundle = installation["bundle"] as? String { installation["bundle"] = URL(fileURLWithPath: bundle).lastPathComponent }
        if let source = installation["source"] as? String { installation["source"] = URL(fileURLWithPath: source).lastPathComponent }
        object["installation"] = installation
    }
    if var update = object["update_detail"] as? [String: Any] {
        if let folder = update["folder"] as? String { update["folder"] = URL(fileURLWithPath: folder).lastPathComponent }
        object["update_detail"] = update
    }
    if let addons = object["addon_list"] as? [[String: Any]] {
        object["addon_list"] = addons.map { addon -> [String: Any] in
            var clean = addon
            if let folder = clean["folder"] as? String { clean["folder"] = URL(fileURLWithPath: folder).lastPathComponent }
            return clean
        }
    }
    let install = installState(of: game, root: root)
    var blockers: [String] = []
    if game.executable == .xbox { blockers.append("Xbox play is the GUI's VORTEX path, not this PS5 compatibility check.") }
    if game.isDecoy { blockers.append("Decoy build: no game executable.") }
    if !install.installed && game.executable != .xbox && !game.isDecoy { blockers.append("Not installed; the game must be unlocked before launch.") }
    let status = CompatibilityStatus.fromStaticChecks(blockers: blockers)
    object["compatibility"] = ["execution": game.executable == .xbox ? "gui_vx" : install.installed ? "launch_available" : "install_first",
                                "compatible": false, "tested": false,
                                "status": status.rawValue, "status_label": status.label,
                                "blockers": blockers]
    return object
}

/// The kernel's machine name, rather than assuming the host architecture.
func hostArchitecture() -> String {
    var info = utsname()
    guard uname(&info) == 0 else { return "unknown" }
    return withUnsafePointer(to: &info.machine) {
        $0.withMemoryRebound(to: CChar.self, capacity: 256) { String(cString: $0) }
    }
}

/// Remove the two path roots a report should not carry: the home folder and a mounted volume's
/// name. The rest of a path can still identify a game or a failure stage.
func redactedText(_ text: String) -> String {
    var value = text.replacingOccurrences(of: NSHomeDirectory(), with: "~")
    if let regex = try? NSRegularExpression(pattern: "/Volumes/[^/\\n\"']+") {
        let range = NSRange(value.startIndex..<value.endIndex, in: value)
        value = regex.stringByReplacingMatches(in: value, range: range, withTemplate: "<volume>")
    }
    return value
}

func redactedProcessInfo(_ info: [String: Any]?) -> Any {
    guard var info else { return NSNull() }
    // Process usage is useful; the invocation (with its paths and arguments) is not. Keep only the
    // executable name.
    if let command = info["command"] as? String, let executable = command.split(separator: " ").first {
        info["command"] = URL(fileURLWithPath: String(executable)).lastPathComponent
    }
    return info
}

func redactedDiagnostic(_ value: Any) -> Any {
    if let text = value as? String {
        if text.hasPrefix("/") { return "…/\(URL(fileURLWithPath: text).lastPathComponent)" }
        return redactedText(text)
    }
    if let values = value as? [Any] { return values.map(redactedDiagnostic) }
    if let object = value as? [String: Any] {
        return object.mapValues(redactedDiagnostic)
    }
    return value
}

// MARK: - Engine and process helpers

func engineHello() throws -> [String: Any] {
    guard let engine = ArcaneEngine.locate() else { throw CLIError.compatibility("ARCANE is not built or bundled.") }
    let result = try runProcess(engine, ["hello"], timeout: 10)
    guard result.status == 0, let object = try? JSONSerialization.jsonObject(with: result.stdout) as? [String: Any] else {
        throw CLIError.internalError("ARCANE did not answer its hello command: \(result.stderr)")
    }
    return object
}

func processInfo(pid: Int32) -> [String: Any]? {
    guard let result = try? runProcess(URL(fileURLWithPath: "/bin/ps"), ["-o", "pid=,ppid=,etime=,%cpu=,rss=,command=", "-p", "\(pid)"], timeout: 5), result.status == 0 else { return nil }
    let text = String(decoding: result.stdout, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
    guard !text.isEmpty else { return nil }
    let parts = text.split(separator: " ", maxSplits: 5, omittingEmptySubsequences: true).map(String.init)
    guard parts.count >= 6 else { return ["pid": pid, "raw": text] }
    return ["pid": pid, "ppid": Int32(parts[1]) ?? 0, "elapsed": parts[2], "cpu_percent": Double(parts[3]) ?? 0,
            "rss_bytes": (Int64(parts[4]) ?? 0) * 1024, "command": parts[5]]
}

func processAlive(_ pid: Int32) -> Bool {
    kill(pid, 0) == 0
}