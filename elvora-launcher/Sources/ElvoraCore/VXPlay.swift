import Foundation

/// The VORTEX Xbox play path for an Xbox title: the bundled VIctory runtime (or an
/// explicit/user checkout), started through its own `tools/macos/victory.sh` under CrossOver
/// Wine and Apple's D3DMetal (or VIctory's own D3D12-on-Metal host when that Wine has it
/// installed). The title still runs on VIctory's GPL runtime and Metal; no VIctory code is
/// linked into the Elvora process or app.
/// A verified `VXRuntimeManager` build record lets the script skip Cargo on later launches.
///
/// The launcher owns the lifecycle around the script: one run at a time, a unique log and quit
/// file outside the checkout, the console/profile choice, a memory- and CPU-conscious profile,
/// graceful stop through `VICTORY_QUIT_FILE`, and the user-facing reading of the runtime's log.
public enum VXPlay {
    /// The environment switch a verified `VXRuntimeManager` record sets so the runtime script
    /// skips its own Cargo build. This is still a separate GPL runtime process under Wine.
    public static let runtimeSkipBuildKey = "VICTORY_SKIP_BUILD"
    /// The checkout the launcher drives: an explicit `externalCheckout`; else a built
    /// bundled `elvora-launcher/rust/victory` tree in this repository or `Resources/victory`
    /// in app resources; else a built legacy `~/Documents/victory-4gb`; else the older built
    /// `~/Documents/VIctory-macOS` checkout.
    /// When no checkout is built, the bundled script-only tree is still returned so readiness
    /// can name what is missing. `VICTORY_ROOT` / `ELVORA_VICTORY_ROOT` still wins inside the
    /// Rust backend.
    public static var userCheckout: URL {
        defaultUserCheckout(fileManager: .default)
    }

    /// Resolves a checkout without reading the real repository or user home: explicit
    /// checkout first, then the first runnable bundled candidate (executable runtime script
    /// and built `victory.exe`), then runnable home checkouts. If none is built, the first
    /// bundled script-only candidate is returned for the readiness report, then the home
    /// checkouts.
    static func resolvedUserCheckout(externalCheckout: URL? = nil,
                                     home: URL,
                                     candidates: [URL],
                                     fileManager: FileManager = .default) -> URL {
        if let externalCheckout {
            return externalCheckout
        }
        let fork = home.appendingPathComponent("Documents/victory-4gb", isDirectory: true)
        let legacy = home.appendingPathComponent("Documents/VIctory-macOS", isDirectory: true)
        let homeCheckouts = [fork, legacy]
        if let runnable = candidates.first(where: { isRunnable($0, fileManager: fileManager) }) {
            return runnable
        }
        if let runnable = homeCheckouts.first(where: { isRunnable($0, fileManager: fileManager) }) {
            return runnable
        }
        if let bundled = candidates.first(where: { hasRuntimeScript($0, fileManager: fileManager) }) {
            return bundled
        }
        if hasRuntimeScript(fork, fileManager: fileManager) {
            return fork
        }
        return legacy
    }

    private static func hasRuntimeScript(_ root: URL, fileManager: FileManager) -> Bool {
        fileManager.isExecutableFile(atPath: root.appendingPathComponent("tools/macos/victory.sh").path)
    }

    /// The Windows runtime `victory.sh` builds and readiness checks. A source-only checkout
    /// without it cannot pass Play, so a working configured checkout must win over it.
    private static func isRunnable(_ root: URL, fileManager: FileManager) -> Bool {
        hasRuntimeScript(root, fileManager: fileManager)
            && fileManager.isExecutableFile(atPath: root.appendingPathComponent(
                "target/x86_64-pc-windows-gnullvm/release/victory.exe").path)
    }

    static func addCheckoutCandidates(from start: URL, depth: Int, into candidates: inout [URL]) {
        var current = start.standardizedFileURL
        var seen = Set(candidates.map { $0.standardizedFileURL.path })
        for _ in 0..<depth {
            for relative in [
                "elvora-launcher/rust/victory",
                "Resources/victory",
                "victory",
                "Resources/victory-4gb",
                "victory-4gb",
            ] {
                let candidate = current.appendingPathComponent(relative, isDirectory: true).standardizedFileURL
                if seen.insert(candidate.path).inserted {
                    candidates.append(candidate)
                }
            }
            let parent = current.deletingLastPathComponent()
            if parent.path == current.path || parent.path.isEmpty { break }
            current = parent
        }
    }

    private static func bundledUserCheckoutCandidates(fileManager: FileManager) -> [URL] {
        var candidates: [URL] = []
        if let resources = Bundle.main.resourceURL {
            for relative in ["victory", "victory-4gb"] {
                let candidate = resources.appendingPathComponent(relative, isDirectory: true).standardizedFileURL
                if !candidates.contains(candidate) { candidates.append(candidate) }
            }
        }
        addCheckoutCandidates(from: Bundle.main.bundleURL, depth: 3, into: &candidates)
        if let executable = Bundle.main.executableURL {
            addCheckoutCandidates(from: executable.deletingLastPathComponent(), depth: 5, into: &candidates)
        }
        let source = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
        addCheckoutCandidates(from: source, depth: 5, into: &candidates)
        let working = URL(fileURLWithPath: fileManager.currentDirectoryPath, isDirectory: true)
        addCheckoutCandidates(from: working, depth: 5, into: &candidates)
        return candidates
    }

    static func defaultUserCheckout(fileManager: FileManager = .default) -> URL {
        resolvedUserCheckout(home: fileManager.homeDirectoryForCurrentUser,
                             candidates: bundledUserCheckoutCandidates(fileManager: fileManager),
                             fileManager: fileManager)
    }

    public static let supportedProfiles = ["16gb", "24gb", "m1max", "m5pro", "m5air-16gb", "fps30", "zerocopy"]

    /// GTA VI's Xbox identifier. Its first screen is the account picker, and VORTEX exposes one
    /// offline local user, so the picker has no profile list to choose from. Other titles are
    /// left alone: an unconditional Enter would also confirm a main menu they did not ask about.
    public static let emptyAccountPickerTitleID = "XBXF944C"

    private static func titlePolicy(titleID: String?, memory: UInt64) -> [String: Any] {
        do {
            let result = try RustBackend.jsonCommand("vx-title-policy", payload: [
                "titleID": titleID ?? NSNull(),
                "memory": NSNumber(value: memory),
            ])
            guard let object = result as? [String: Any] else {
                return ["selectsOnlyPlayer": false,
                        "defaultPerformanceMode": PerformanceMode.checkout.rawValue,
                        "memoryWarning": NSNull()]
            }
            return object
        } catch {
            return ["selectsOnlyPlayer": false,
                    "defaultPerformanceMode": PerformanceMode.checkout.rawValue,
                    "memoryWarning": NSNull()]
        }
    }

    /// Whether this launch should choose the only local player after the title asks for its
    /// user. Only the known empty-picker title opts in.
    public static func selectsOnlyPlayer(titleID: String?) -> Bool {
        titlePolicy(titleID: titleID, memory: 0)["selectsOnlyPlayer"] as? Bool ?? false
    }

    public struct Plan: Equatable, Sendable {
        public let root: URL
        public let script: URL
        public let wine: URL
        public let game: URL
        public let arguments: [String]
        public let environment: [String: String]
        public let workingDirectory: URL
        public let log: URL
        public let quitFile: URL
        public let lockFile: URL
        public let profile: String
        public let console: String
        /// The GPU path and memory budget the run was given. The summary is shown in the panel.
        public let performance: Performance
        /// Identifies this run in the lock, so a delayed handler cannot delete a newer run's lock.
        public let runToken: String
        /// The title's real ID when the caller knows it; the cache context falls back to the
        /// source folder name when it does not.
        public let titleID: String?
        /// What the user says this run measures. Elvora never infers gameplay from a frame rate or
        /// a log tail; an unset scene stays `.unknown` and cannot become an A/B claim.
        public let scene: VXScene
        /// How many runtime report windows the evidence summary excludes as warm-up. The same
        /// value is reported with the run so its summary can be reproduced.
        public let warmupFrames: Int
        /// The untouched source executable. `game` may be a symlink stage for a nested dump.
        public let source: URL?
        /// The per-title, per-identity cache placement and its Windows path.
        public let cache: VXCacheState?
        /// False only while a fault-tracked title has no wide-store lists yet. That first run uses
        /// the Wine prefix so the runtime can seed them; the next planning pass migrates them into
        /// the identity cache and enables the placement.
        public let cacheApplied: Bool
        /// True only for the deliberate clean run that records this title's early pipeline
        /// selection. Ordinary Play must not leave the runtime's pipeline book switched on.
        public let recordPipelines: Bool
        /// The file `VICTORY_KEYS_FILE` points at, when this launch lets a caller type into the
        /// title without the OS input APIs. GTA VI's empty account picker is the first user: the
        /// launcher writes one `Enter` there to choose the only offline player. Nil for runs that
        /// do not ask for it (the CLI, evidence runs and tests).
        public let accountKeys: URL?
        /// True when a verified prebuilt runtime lets this launch skip Cargo.
        public let runtimePrebuilt: Bool
        /// The verified-build state for diagnostics and for callers that show the runtime build.
        public let runtimeDetail: String
        /// Whether in-run pipeline-ahead work was requested and, if so, whether the prepared
        /// cache gate allowed it. It is evidence for the panel, not a separate launch plan.
        public let pipelineAhead: VXPipelineAheadDecision

        /// The effective pipeline-ahead environment actually handed to the runtime.
        public var pipelineAheadEnvironment: [String: String] { pipelineAhead.environment }
    }

    /// Which side of the VORTEX A/B a run is on: the checkout's own defaults, or the candidate profile.
    /// The candidate remains unproven for frame rate until a real GTA VI comparison is recorded.
    /// One exception is a memory-safety default: GTA VI on an 8 GB Mac starts on the 8 GB ladder,
    /// because the checkout profile's 64 MB texture heaps ran the machine into swap before the
    /// world loaded. An explicit checkout choice still wins.
    public enum PerformanceMode: String, Codable, CaseIterable, Sendable {
        case optimised
        case checkout
    }

    /// The side a launch takes when neither the environment nor the stored setting names one.
    /// Only GTA VI on 8 GB changes from the untouched checkout; other titles and larger Macs
    /// keep the measured baseline. This is a memory-safety choice, not a frame-rate claim.
    public static func defaultPerformanceMode(titleID: String?, memory: UInt64) -> PerformanceMode {
        guard let raw = titlePolicy(titleID: titleID, memory: memory)["defaultPerformanceMode"] as? String,
              let mode = PerformanceMode(rawValue: raw) else { return .checkout }
        return mode
    }

    /// A non-blocking warning for the one measured case that cannot fit: GTA VI on an 8 GB Mac
    /// reached a 13.8 GB footprint and a Metal out-of-memory stop. Readiness still lets the user
    /// try; the row says what to expect instead of discovering it after a black screen.
    public static func memoryWarning(titleID: String?, memory: UInt64) -> String? {
        titlePolicy(titleID: titleID, memory: memory)["memoryWarning"] as? String
    }

    /// The launch profile the launcher applies on top of the checkout. Everything here is a
    /// documented VIctory switch or a conservative budget; it is configuration, not a claim that
    /// the title will reach a given frame rate.
    public struct Performance: Equatable, Sendable {
        /// Physical memory seen by the launcher, rounded down to whole GiB.
        public let memoryGB: Int
        public let profile: String
        public let console: String
        /// `metal` is VIctory's own D3D12 and DXGI on Metal; `d3d12` is D3DMetal's.
        public let host: String
        public let gpuBudgetMB: Int
        /// Whether the low-memory extras (upscaler and pool step-over) were applied.
        public let memorySaver: Bool
        public let mode: PerformanceMode
        /// Whether this launch is the one-run no-draws CPU ceiling diagnostic.
        public let ceilingProbe: Bool
        /// The extra documented switches applied for this Mac, empty on the checkout side.
        public var tuning: VXTuning

        /// A copy with only the effective pipeline-ahead tuning changed. Every other measured
        /// switch is preserved exactly.
        public func withPipelineAhead(_ enabled: Bool) -> Performance {
            var copy = tuning
            copy.pipelineAhead = enabled
            return Performance(memoryGB: memoryGB, profile: profile, console: console, host: host,
                               gpuBudgetMB: gpuBudgetMB, memorySaver: memorySaver, mode: mode,
                               ceilingProbe: ceilingProbe, tuning: copy)
        }

        public var summary: String {
            let gpu = host == "metal" ? "VIctory Metal host" : "D3DMetal"
            if mode == .checkout {
                return "checkout default · \(console) · \(memoryGB) GB Mac · \(gpu)"
            }
            let extras = memorySaver ? " · low-memory switches" : ""
            let ladder = tuning.summary.isEmpty ? "" : " · \(tuning.summary)"
            let probe = ceilingProbe ? " · CPU ceiling probe (no draws)" : ""
            return "\(profile) · \(console) · \(memoryGB) GB Mac · \(gpu) · GPU budget \(gpuBudgetMB) MB\(extras)\(ladder)\(probe)"
        }
    }

    public struct Session: @unchecked Sendable {
        public let plan: Plan
        public let process: Process
    }

    /// How long after a title asks for its user the account picker has to be interactive before
    /// the launcher types Enter. The picker is the title's first screen, but it arrives a few
    /// seconds after `XUserAddAsync`; on the measured GTA VI run the picker accepted A 19 s later.
    public static let accountPickerConfirmDelay: TimeInterval = 20

    /// What the runtime's own log says so far. `tail` is the last lines, for a failure.
    public struct Status: Equatable, Sendable {
        public var build: String?
        public var console: String?
        /// The GPU backend the runtime itself selected: `d3d12` is Apple's D3DMetal, `metal` is
        /// VIctory's own D3D12-on-Metal host. Nil until the runtime says which.
        public var host: String?
        public var titleDLLs: [String] = []
        public var missingDLLs: [String] = []
        public var titleExit: String?
        /// The runtime's host GPU failed. The title then exits without its own exit line, so a
        /// plain "session stopped" report would hide the cause.
        public var gpuFailure: VXGPUFailure?
        public var tail: [String] = []

        public init(build: String? = nil, console: String? = nil, host: String? = nil,
                    titleDLLs: [String] = [], missingDLLs: [String] = [], titleExit: String? = nil,
                    gpuFailure: VXGPUFailure? = nil, tail: [String] = []) {
            self.build = build
            self.console = console
            self.host = host
            self.titleDLLs = titleDLLs
            self.missingDLLs = missingDLLs
            self.titleExit = titleExit
            self.gpuFailure = gpuFailure
            self.tail = tail
        }

        /// `GPU d3d12`, when the runtime named a backend.
        private var gpuLabel: String { host.map { "GPU \($0)" } ?? "" }

        public var summary: String {
            if let gpuFailure { return gpuFailure.summary }
            if let titleExit {
                let gpu = gpuLabel.isEmpty ? "" : " \(gpuLabel)."
                return "The title exited (\(titleExit)).\(gpu)"
            }
            if let build {
                let console = console.map { " · \($0)" } ?? ""
                let gpu = gpuLabel.isEmpty ? "" : " · \(gpuLabel)"
                let dlls = titleDLLs.isEmpty ? "" : " · \(titleDLLs.count) title DLL(s)"
                let missing = missingDLLs.isEmpty ? "" : " · missing: \(missingDLLs.joined(separator: ", "))"
                return "build \(build)\(console)\(gpu)\(dlls)\(missing)"
            }
            if !missingDLLs.isEmpty { return "Missing DLLs: \(missingDLLs.joined(separator: ", "))" }
            return "Starting the VIctory runtime… (a cold first run can take minutes)"
        }

    }

    public struct StopOutcome: Equatable, Sendable {
        public let forced: Bool
        public let exited: Bool
        public let quitWritten: Bool
        public init(forced: Bool, exited: Bool, quitWritten: Bool) {
            self.forced = forced
            self.exited = exited
            self.quitWritten = quitWritten
        }
    }

    public struct Failure: LocalizedError, Equatable, Sendable {
        public let title: String
        public let message: String
        public init(_ title: String, _ message: String) {
            self.title = title
            self.message = message
        }
        public var errorDescription: String? { "\(title). \(message)" }
    }

    /// One installation/readiness check, with the path or reason the panel should show.
    public struct Readiness: Equatable, Sendable {
        public enum Requirement: String, CaseIterable, Sendable {
            case script, wine, wineserver, d3dMetal, victory, profile, title, packages, prefix, storage

            public var title: String {
                switch self {
                case .script: return "VIctory runtime script"
                case .wine: return "Wine"
                case .wineserver: return "wineserver"
                case .d3dMetal: return "D3DMetal"
                case .victory: return "victory.exe"
                case .profile: return "VORTEX profile"
                case .title: return "Game executable"
                case .packages: return "Flat game packages"
                case .prefix: return "Wine prefix"
                case .storage: return "Game storage"
                }
            }
        }

        public struct Item: Equatable, Sendable {
            public let requirement: Requirement
            public let ready: Bool
            public let detail: String
        }

        public let items: [Item]
        /// The identity the plan would use, when the runtime, profile and title were readable.
        public let cache: VXCacheState?
        /// A non-blocking warning, such as the 8 GB memory warning. The panel shows it even when
        /// every item is ready.
        public let warning: String?

        public init(items: [Item], cache: VXCacheState? = nil, warning: String? = nil) {
            self.items = items
            self.cache = cache
            self.warning = warning
        }

        public var isReady: Bool { items.allSatisfy(\.ready) }
        public var missing: [Item] { items.filter { !$0.ready } }
        /// A network volume is shown as a warning but does not refuse a Play: the runtime's
        /// DirectStorage workers are documented for a share, and the user chose the dump.
        public var blocksPlay: Bool { missing.allSatisfy { $0.requirement == .storage } }
        public var summary: String {
            if isReady { return warning ?? "All VIctory runtime prerequisites are ready." }
            return missing.map { "\($0.requirement.title): \($0.detail)" }.joined(separator: "\n")
        }
    }

    /// The cache stage used to expose a nested dump as VIctory's flat package layout. The path
    /// includes a stable hash of the source executable so two dumps with the same folder name
    /// cannot share or overwrite each other's stage. A symlink stage copies no game bytes.
    public static func stageRoot(for executable: URL,
                                 home: URL = FileManager.default.homeDirectoryForCurrentUser) -> URL {
        let folder = executable.deletingLastPathComponent().lastPathComponent
        let name = folder.isEmpty ? "game" : folder
        var hash: UInt64 = 0xcbf29ce484222325
        for byte in executable.standardizedFileURL.path.utf8 {
            hash ^= UInt64(byte)
            hash = hash &* 0x100000001b3
        }
        return home.appendingPathComponent("Library/Caches/Elvora/Victory/\(name)-\(String(hash, radix: 16))-stage",
                                           isDirectory: true)
    }

    /// The pre-hash stage name. It is recognized only after the symlinks are verified, so an old
    /// or unrelated stage cannot be launched for a different source.
    private static func legacyStageRoot(for executable: URL,
                                        home: URL) -> URL {
        let name = executable.deletingLastPathComponent().lastPathComponent
        return home.appendingPathComponent("Library/Caches/Elvora/Victory/\(name)-stage", isDirectory: true)
    }

    private static func verifiedStage(_ stage: URL, for executable: URL,
                                      fileManager: FileManager) -> URL? {
        let folder = executable.deletingLastPathComponent().standardizedFileURL
        let candidate = stage.appendingPathComponent(executable.lastPathComponent)
        let sourceRPF = folder.appendingPathComponent("Game/appdata0.rpf")
        guard fileManager.fileExists(atPath: stage.appendingPathComponent("appdata0.rpf").path),
              fileManager.fileExists(atPath: candidate.path),
              candidate.resolvingSymlinksInPath().standardizedFileURL
                == executable.resolvingSymlinksInPath().standardizedFileURL,
              stage.appendingPathComponent("appdata0.rpf").resolvingSymlinksInPath().standardizedFileURL
                == sourceRPF.resolvingSymlinksInPath().standardizedFileURL,
              let entries = try? fileManager.contentsOfDirectory(at: stage, includingPropertiesForKeys: [.isSymbolicLinkKey],
                                                                  options: []),
              !entries.isEmpty else { return nil }
        // Every link must stay inside this dump. A stale legacy stage can have the right
        // executable and appdata0 while a data/ or pack/ link points at another copy.
        let folderPrefix = folder.path.hasSuffix("/") ? folder.path : folder.path + "/"
        for entry in entries {
            guard (try? entry.resourceValues(forKeys: [.isSymbolicLinkKey]).isSymbolicLink) == true else { return nil }
            let target = entry.resolvingSymlinksInPath().standardizedFileURL.path
            guard target == folder.path || target.hasPrefix(folderPrefix) else { return nil }
        }
        return candidate
    }

    /// The staged executable when a verified stage for this exact dump exists, otherwise nil.
    public static func stagedExecutable(for executable: URL,
                                        home: URL = FileManager.default.homeDirectoryForCurrentUser,
                                        fileManager: FileManager = .default) -> URL? {
        for stage in [stageRoot(for: executable, home: home), legacyStageRoot(for: executable, home: home)] {
            if let candidate = verifiedStage(stage, for: executable, fileManager: fileManager) {
                return candidate
            }
        }
        return nil
    }

    /// A stage directory this implementation may replace: it contains only symlinks, never a copy
    /// of a game file.
    private static func isSymlinkOnlyDirectory(_ stage: URL, fileManager: FileManager) -> Bool {
        guard let entries = try? fileManager.contentsOfDirectory(at: stage, includingPropertiesForKeys: [.isSymbolicLinkKey],
                                                                 options: []) else { return false }
        return !entries.isEmpty && entries.allSatisfy { entry in
            (try? entry.resourceValues(forKeys: [.isSymbolicLinkKey]).isSymbolicLink) == true
        }
    }

    /// Makes a flat APFS symlink view of a nested dump. The executable and every file directly
    /// under `Game/` are linked into the stage; `data/` and `pack/` remain directory symlinks, so
    /// their original relative paths keep working. No game bytes are copied.
    public static func stageGameFiles(for executable: URL,
                                      home: URL = FileManager.default.homeDirectoryForCurrentUser,
                                      fileManager: FileManager = .default) throws -> URL {
        let folder = executable.deletingLastPathComponent()
        if fileManager.fileExists(atPath: folder.appendingPathComponent("appdata0.rpf").path) {
            return executable
        }
        let nested = folder.appendingPathComponent("Game", isDirectory: true)
        guard fileManager.fileExists(atPath: nested.appendingPathComponent("appdata0.rpf").path) else {
            throw Failure("The game packages are not flat",
                          "No appdata0.rpf was found beside \(executable.path) or in \(nested.path).")
        }
        if let existing = stagedExecutable(for: executable, home: home, fileManager: fileManager) {
            return existing
        }
        let stage = stageRoot(for: executable, home: home)
        if fileManager.fileExists(atPath: stage.path) {
            guard isSymlinkOnlyDirectory(stage, fileManager: fileManager) else {
                throw Failure("The staging folder is incomplete",
                              "\(stage.path) exists and is not only symlinks; remove that staging folder and try again.")
            }
            try fileManager.removeItem(at: stage)
        }
        let temporary = stage.deletingLastPathComponent()
            .appendingPathComponent(".\(stage.lastPathComponent)-\(UUID().uuidString)", isDirectory: true)
        try fileManager.createDirectory(at: temporary, withIntermediateDirectories: true)
        do {
            let stagedExecutable = temporary.appendingPathComponent(executable.lastPathComponent)
            try fileManager.createSymbolicLink(at: stagedExecutable, withDestinationURL: executable)
            for item in try fileManager.contentsOfDirectory(at: nested, includingPropertiesForKeys: nil,
                                                            options: [.skipsHiddenFiles]) {
                try fileManager.createSymbolicLink(at: temporary.appendingPathComponent(item.lastPathComponent),
                                                   withDestinationURL: item)
            }
            try fileManager.moveItem(at: temporary, to: stage)
            return stage.appendingPathComponent(executable.lastPathComponent)
        } catch {
            try? fileManager.removeItem(at: temporary)
            throw error
        }
    }

    /// Collects every prerequisite instead of throwing the first one, so the panel can show a
    /// complete checklist before Play. `plan` remains the strict gate and repeats the checks it
    /// needs before starting the script.
    public static func readiness(executable original: URL,
                                 source: URL? = nil,
                                 titleID: String? = nil,
                                 build: String? = nil,
                                 environment: [String: String] = ProcessInfo.processInfo.environment,
                                 script: URL? = nil,
                                 physicalMemory: UInt64? = nil,
                                 home: URL? = nil,
                                 fileManager: FileManager = .default,
                                 driverCacheURL: URL? = nil,
                                 externalCheckout: URL? = nil) -> Readiness {
        let home = home ?? fileManager.homeDirectoryForCurrentUser
        let memory = physicalMemory ?? ProcessInfo.processInfo.physicalMemory
        let payload: [String: Any] = [
            "executable": original.path,
            "source": source?.path ?? NSNull(),
            "titleID": titleID ?? NSNull(),
            "build": build ?? NSNull(),
            "environment": environment,
            "script": script?.path ?? NSNull(),
            "physicalMemory": NSNumber(value: memory),
            "home": home.path,
            "driverCacheURL": driverCacheURL?.path ?? NSNull(),
            "externalCheckout": (externalCheckout ?? resolvedUserCheckout(
                home: home,
                candidates: bundledUserCheckoutCandidates(fileManager: fileManager),
                fileManager: fileManager)).path,
        ]
        guard let raw = try? RustBackend.jsonCommand("vx-readiness", payload: payload),
              let object = raw as? [String: Any],
              let rawItems = object["items"] as? [[String: Any]] else {
            let failed = Readiness.Requirement.allCases.map {
                Readiness.Item(requirement: $0, ready: false,
                               detail: "VORTEX readiness could not be checked.")
            }
            return Readiness(items: failed)
        }
        let items: [Readiness.Item] = rawItems.compactMap { rawItem in
            guard let rawRequirement = rawItem["requirement"] as? String,
                  let requirement = Readiness.Requirement(rawValue: rawRequirement),
                  let ready = rawItem["ready"] as? Bool else { return nil }
            return Readiness.Item(requirement: requirement, ready: ready,
                                  detail: rawItem["detail"] as? String ?? "")
        }
        let cache: VXCacheState? = VXCacheState.decode(object["cache"])
        let warning = object["warning"] as? String
        return Readiness(items: items, cache: cache, warning: warning)
    }

    /// The checkout's setup.sh, when it is there, for the launcher's explicit setup button.
    public static func setupScript(environment: [String: String] = ProcessInfo.processInfo.environment,
                                   fileManager: FileManager = .default) -> URL? {
        let home = fileManager.homeDirectoryForCurrentUser
        let checkout = resolvedUserCheckout(home: home,
                                            candidates: bundledUserCheckoutCandidates(fileManager: fileManager),
                                            fileManager: fileManager)
        guard let raw = try? RustBackend.jsonCommand("vx-setup-script", payload: [
            "environment": environment,
            "externalCheckout": checkout.path,
            "home": home.path,
        ]),
        let object = raw as? [String: Any],
        let path = object["path"] as? String else { return nil }
        return URL(fileURLWithPath: path)
    }

    /// Builds the plan without launching anything. `script`, `log`, `lock` and `quit` exist for
    /// tests and for a caller that keeps those paths elsewhere.
    public static func plan(executable: URL,
                            environment: [String: String] = ProcessInfo.processInfo.environment,
                            script: URL? = nil,
                            log: URL? = nil,
                            lock: URL? = nil,
                            quit: URL? = nil,
                            profile: String? = nil,
                            console: String? = nil,
                            physicalMemory: UInt64? = nil,
                            home: URL? = nil,
                            fileManager: FileManager = .default,
                            tuning: VXTuningState = .none,
                            titleID: String? = nil,
                            source: URL? = nil,
                            build: String? = nil,
                            scene: VXScene = .unknown,
                            cacheContext: VXCacheState? = nil,
                            recordPipelines: Bool = false,
                            accountKeys: URL? = nil,
                            lever: VXMemoryLever? = nil,
                            requirePreparedPipelineAhead: Bool = true,
                            manifestStore: VXManifestStore = VXManifestStore(),
                            warmStore: VXWarmStore = VXWarmStore(),
                            externalCheckout: URL? = nil) throws -> Plan {
        let manager = fileManager
        let home = home ?? manager.homeDirectoryForCurrentUser
        let externalCheckout = externalCheckout ?? resolvedUserCheckout(
            home: home,
            candidates: bundledUserCheckoutCandidates(fileManager: manager),
            fileManager: manager)
        let plannedLog = log ?? home
            .appendingPathComponent("Library/Logs/Elvora/Victory/run-\(UUID().uuidString).log")
        let plannedQuit = quit ?? URL(fileURLWithPath: "/tmp/victory-quit-\(UUID().uuidString)")
        let plannedLock = lock ?? home
            .appendingPathComponent("Library/Application Support/Elvora/victory-run.lock")
        let memory = physicalMemory ?? ProcessInfo.processInfo.physicalMemory
        let tuningObject: [String: Any] = [
            "gpuBudgetMB": tuning.gpuBudgetMB.map { NSNumber(value: $0) } ?? NSNull(),
            "renderScale": tuning.renderScale.map { NSNumber(value: $0) } ?? NSNull(),
            "mode": tuning.mode ?? NSNull(),
            "lowDetail": tuning.lowDetail,
            "ceilingProbe": tuning.ceilingProbe,
            "pipelineAheadEnabled": tuning.pipelineAheadEnabled,
            "selectedLever": tuning.selectedLever?.rawValue ?? NSNull(),
            "ramLow": tuning.ramLow.map { NSNumber(value: $0) } ?? NSNull(),
            "ramFree": tuning.ramFree.map { NSNumber(value: $0) } ?? NSNull(),
            "warmupFrames": NSNumber(value: tuning.warmupFrames),
        ]
        let cacheObject: Any = cacheContext.map { VXCacheState.encodedObject($0) } ?? NSNull()
        let payload: [String: Any] = [
            "executable": executable.path,
            "environment": environment,
            "script": script?.path ?? NSNull(),
            "log": plannedLog.path,
            "lock": plannedLock.path,
            "quit": plannedQuit.path,
            "profile": profile ?? NSNull(),
            "console": console ?? NSNull(),
            "physicalMemory": NSNumber(value: memory),
            "home": home.path,
            "tuning": tuningObject,
            "titleID": titleID ?? NSNull(),
            "source": source?.path ?? NSNull(),
            "build": build ?? NSNull(),
            "cacheContext": cacheObject,
            "recordPipelines": recordPipelines,
            "accountKeys": accountKeys?.path ?? NSNull(),
            "lever": lever?.rawValue ?? NSNull(),
            "requirePreparedPipelineAhead": requirePreparedPipelineAhead,
            "manifestStoreRoot": manifestStore.root.path,
            "warmStoreFolder": warmStore.folder.path,
            "externalCheckout": externalCheckout.path,
            "driverCacheURL": NSNull(),
        ]
        let result: [String: Any]
        do {
            let raw = try RustBackend.jsonCommand("vx-launch-plan", payload: payload)
            guard let object = raw as? [String: Any] else {
                throw Failure("VORTEX launch planning failed",
                              "The Rust VORTEX backend returned an invalid launch plan.")
            }
            result = object
        } catch let failure as RustBackend.JSONCommandFailure {
            if failure.object["error"] as? String == "failure" {
                throw Failure(failure.object["title"] as? String ?? "VORTEX launch planning failed",
                              failure.object["message"] as? String ?? "The Rust VORTEX backend could not plan this launch.")
            }
            if failure.object["error"] as? String == "cacheIdentity" {
                let path = failure.object["path"] as? String ?? ""
                switch failure.object["kind"] as? String {
                case "missingTitle": throw VXCacheIdentityError.missingTitle
                case "unreadable": throw VXCacheIdentityError.unreadable(path)
                case "notAFile": throw VXCacheIdentityError.notAFile(path)
                default: break
                }
            }
            throw Failure("VORTEX launch planning failed",
                          "The Rust VORTEX backend could not plan this launch.")
        }
        func url(_ key: String) -> URL? {
            (result[key] as? String).map { URL(fileURLWithPath: $0) }
        }
        guard let root = url("root"), let plannedScript = url("script"), let wine = url("wine"),
              let game = url("game"), let arguments = result["arguments"] as? [String],
              let rawEnvironment = result["environment"] as? [String: Any],
              let workingDirectory = url("workingDirectory"),
              let plannedLogURL = url("log"), let quitFile = url("quitFile"),
              let lockFile = url("lockFile"),
              let plannedProfile = result["profile"] as? String,
              let plannedConsole = result["console"] as? String,
              let performanceObject = result["performance"] as? [String: Any],
              let performance = Self.performance(from: performanceObject),
              let plannedTitleID = result["titleID"] as? String,
              let plannedSource = url("source"),
              let cache = VXCacheState.decode(result["cache"]),
              let cacheApplied = result["cacheApplied"] as? Bool,
              let plannedRecordPipelines = result["recordPipelines"] as? Bool,
              let runtimePrebuilt = result["runtimePrebuilt"] as? Bool,
              let runtimeDetail = result["runtimeDetail"] as? String,
              let pipelineObject = result["pipelineAhead"] as? [String: Any],
              let pipelineAhead = Self.pipelineAhead(from: pipelineObject) else {
            throw Failure("VORTEX launch planning failed",
                          "The Rust VORTEX backend returned an incomplete launch plan.")
        }
        let plannedEnvironment = rawEnvironment.compactMapValues { $0 as? String }
        let plannedKeys = (result["accountKeys"] as? String).map { URL(fileURLWithPath: $0) }
        return Plan(root: root, script: plannedScript, wine: wine, game: game,
                    arguments: arguments, environment: plannedEnvironment,
                    workingDirectory: workingDirectory, log: plannedLogURL, quitFile: quitFile,
                    lockFile: lockFile, profile: plannedProfile, console: plannedConsole,
                    performance: performance, runToken: UUID().uuidString,
                    titleID: titleID ?? plannedTitleID, scene: scene,
                    warmupFrames: tuning.warmupFrames, source: plannedSource, cache: cache,
                    cacheApplied: cacheApplied, recordPipelines: plannedRecordPipelines,
                    accountKeys: plannedKeys, runtimePrebuilt: runtimePrebuilt,
                    runtimeDetail: runtimeDetail, pipelineAhead: pipelineAhead)
    }

    private static func performance(from object: [String: Any]) -> Performance? {
        guard let memoryGB = (object["memoryGB"] as? NSNumber)?.intValue,
              let profile = object["profile"] as? String,
              let console = object["console"] as? String,
              let host = object["host"] as? String,
              let gpuBudgetMB = (object["gpuBudgetMB"] as? NSNumber)?.intValue,
              let memorySaver = object["memorySaver"] as? Bool,
              let modeRaw = object["mode"] as? String,
              let mode = PerformanceMode(rawValue: modeRaw),
              let ceilingProbe = object["ceilingProbe"] as? Bool,
              let tuningObject = object["tuning"] as? [String: Any] else { return nil }
        return Performance(memoryGB: memoryGB, profile: profile, console: console, host: host,
                           gpuBudgetMB: gpuBudgetMB, memorySaver: memorySaver, mode: mode,
                           ceilingProbe: ceilingProbe, tuning: tuning(from: tuningObject))
    }

    private static func tuning(from object: [String: Any]) -> VXTuning {
        let lever = (object["lever"] as? String).flatMap(VXMemoryLever.init(rawValue:))
        return VXTuning(textureHeapMB: (object["textureHeapMB"] as? NSNumber)?.intValue,
                        textureHeapSpare: (object["textureHeapSpare"] as? NSNumber)?.intValue,
                        idleReleaseSeconds: (object["idleReleaseSeconds"] as? NSNumber)?.intValue,
                        shaderArena420MiB: object["shaderArena420MiB"] as? Bool ?? false,
                        writtenCache: object["writtenCache"] as? Bool ?? false,
                        pipelineAhead: object["pipelineAhead"] as? Bool ?? false,
                        renderScale: (object["renderScale"] as? NSNumber)?.doubleValue,
                        lowDetail: object["lowDetail"] as? Bool ?? false,
                        ramLow: (object["ramLow"] as? NSNumber)?.doubleValue,
                        ramFree: (object["ramFree"] as? NSNumber)?.doubleValue,
                        lever: lever)
    }

    private static func pipelineAhead(from object: [String: Any]) -> VXPipelineAheadDecision? {
        guard let statusRaw = object["status"] as? String,
              let status = VXPipelineAheadDecision.Status(rawValue: statusRaw),
              let reason = object["reason"] as? String else { return nil }
        let queueLimit = (object["queueLimit"] as? NSNumber)?.intValue ?? VXPipelineAheadPolicy.queueLimit
        let pauseFile = (object["pauseFile"] as? String).map { URL(fileURLWithPath: $0) }
        let environment = (object["environment"] as? [String: Any])?.compactMapValues { $0 as? String } ?? [:]
        return VXPipelineAheadDecision(status: status, reason: reason, queueLimit: queueLimit,
                                       pauseFile: pauseFile, environment: environment)
    }

    /// The only way to prepare a Play: the dump is staged, then readiness and the plan are built
    /// from that same staged path. `readiness` substitutes a verified stage for a nested dump but
    /// `plan` does not, so deciding the stage at the call site once handed `plan` a nested dump
    /// it refused, before any runtime log existed.
    public static func preparePlay(executable: URL,
                                   environment: [String: String] = ProcessInfo.processInfo.environment,
                                   script: URL? = nil,
                                   log: URL? = nil,
                                   lock: URL? = nil,
                                   quit: URL? = nil,
                                   profile: String? = nil,
                                   console: String? = nil,
                                   physicalMemory: UInt64? = nil,
                                   home: URL = FileManager.default.homeDirectoryForCurrentUser,
                                   fileManager: FileManager = .default,
                                   tuning: VXTuningState = .none,
                                   titleID: String? = nil,
                                   build: String? = nil,
                                   scene: VXScene = .unknown,
                                   driverCacheURL: URL? = nil,
                                   recordPipelines: Bool = false,
                                   accountKeys: URL? = nil,
                                   lever: VXMemoryLever? = nil,
                                   manifestStore: VXManifestStore = VXManifestStore(),
                                   warmStore: VXWarmStore = VXWarmStore(),
                                   externalCheckout: URL? = nil) throws -> Plan {
        let staged = try stageGameFiles(for: executable, home: home, fileManager: fileManager)
        let readiness = readiness(executable: staged, source: executable,
                                  titleID: titleID, build: build,
                                  environment: environment, script: script,
                                  physicalMemory: physicalMemory, home: home,
                                  fileManager: fileManager,
                                  driverCacheURL: driverCacheURL,
                                  externalCheckout: externalCheckout)
        guard readiness.blocksPlay else {
            throw Failure("VORTEX is not ready", readiness.summary)
        }
        let prepared = try plan(executable: staged, environment: environment, script: script, log: log,
                                lock: lock, quit: quit, profile: profile, console: console,
                                physicalMemory: physicalMemory, home: home, fileManager: fileManager,
                                tuning: tuning, titleID: titleID, source: executable, build: build,
                                scene: scene,
                                cacheContext: readiness.cache, recordPipelines: recordPipelines,
                                accountKeys: accountKeys,
                                lever: lever, requirePreparedPipelineAhead: true,
                                manifestStore: manifestStore, warmStore: warmStore,
                                externalCheckout: externalCheckout)
        if let cache = prepared.cache {
            VXPipelineAheadPolicy.clearPause(cacheURL: cache.layout.cacheURL, fileManager: fileManager)
        }
        return prepared
    }

    /// Starts the plan's script with its output appended to the run log. The lock is taken here,
    /// before the script can run `wineserver -k` and kill a previous run.
    public static func start(_ plan: Plan, fileManager: FileManager = .default) throws -> Session {
        try acquireLock(plan.lockFile, token: plan.runToken, fileManager: fileManager)
        do {
            if fileManager.fileExists(atPath: plan.quitFile.path) {
                try fileManager.removeItem(at: plan.quitFile)
            }
            try fileManager.createDirectory(at: plan.log.deletingLastPathComponent(),
                                            withIntermediateDirectories: true)
            // Session hygiene: logs older than two weeks go, the newest run never does. This
            // never touches a game file or a save.
            VXSessionHygiene.pruneLogs(in: plan.log.deletingLastPathComponent(), fileManager: fileManager)
            if !fileManager.fileExists(atPath: plan.log.path) {
                fileManager.createFile(atPath: plan.log.path, contents: nil)
            }
            // The key file starts empty on every run: a line left by an earlier run must not be
            // replayed into this one. Creating it also proves the path is writable before the
            // title can reach its account picker; if it cannot be created, fail the launch rather
            // than leaving the picker blank with no explanation.
            if let keys = plan.accountKeys {
                do {
                    try fileManager.createDirectory(at: keys.deletingLastPathComponent(),
                                                    withIntermediateDirectories: true)
                    if fileManager.fileExists(atPath: keys.path) {
                        try fileManager.removeItem(at: keys)
                    }
                    try Data().write(to: keys)
                } catch {
                    throw Failure("The account picker file could not be created",
                                  "\(keys.path): \(error.localizedDescription)")
                }
            }
            let log = try FileHandle(forWritingTo: plan.log)
            try log.seekToEnd()

            let process = Process()
            process.executableURL = plan.script
            process.arguments = plan.arguments
            process.environment = plan.environment
            process.currentDirectoryURL = plan.workingDirectory
            process.standardOutput = log
            process.standardError = log
            process.terminationHandler = { _ in
                try? log.close()
                finish(plan, pid: process.processIdentifier)
            }
            do {
                try process.run()
            } catch {
                try? log.close()
                releaseLock(plan)
                throw Failure("VIctory could not start", "\(plan.script.path): \(error.localizedDescription)")
            }
            // From here the lock names the Wine process, so a launcher restart can tell a live
            // run from a stale lock. A process that already exited must not leave a lock behind.
            if process.isRunning {
                writeLock(plan.lockFile, pid: process.processIdentifier, token: plan.runToken)
            } else {
                // The script exited before the child PID could be recorded; this run still owns
                // the lock it just acquired, so remove it rather than leaving a launcher-PID lock.
                releaseLock(plan)
            }
            return Session(plan: plan, process: process)
        } catch {
            removeAccountKeys(plan, fileManager: fileManager)
            releaseLock(plan)
            throw error
        }
    }

    /// Creates `VICTORY_QUIT_FILE`, waits for the run to end, and only then falls back to
    /// `wineserver -k`. The quit file and lock are removed in every case.
    public static func stop(_ session: Session, timeout: TimeInterval = 15,
                            fileManager: FileManager = .default) -> StopOutcome {
        var quitWritten = false
        do {
            try Data().write(to: session.plan.quitFile)
            quitWritten = true
        } catch {
            // The clean path was not available; the caller still gets the forced fallback, but
            // the failure is reported rather than hidden.
        }
        let deadline = Date().addingTimeInterval(timeout)
        while session.process.isRunning, Date() < deadline {
            Thread.sleep(forTimeInterval: 0.1)
        }
        var forced = false
        var treeGone = true
        if session.process.isRunning {
            forced = killWineserver(session.plan)
            treeGone = stopProcessTree(session.process)
        }
        let exited = !session.process.isRunning && treeGone
        // Keep the lock while the old run, or any of its build children, is alive. Releasing it
        // would let the next Play start and run `wineserver -k` against this one.
        if exited {
            finish(session.plan, pid: session.process.processIdentifier)
        }
        return StopOutcome(forced: forced, exited: exited, quitWritten: quitWritten)
    }

    /// Types one Enter into the title through its key file: the account picker's A button. Called
    /// by the launcher after the title's request has been seen long enough for the picker to be
    /// interactive. The runtime consumes the complete line and logs that it asked for the key;
    /// a plan without a key file (the CLI, evidence runs) is left alone.
    @discardableResult
    public static func confirmDefaultPlayer(_ plan: Plan) -> Bool {
        guard let keys = plan.accountKeys else { return false }
        guard let handle = try? FileHandle(forWritingTo: keys) else { return false }
        defer { try? handle.close() }
        do {
            try handle.seekToEnd()
            try handle.write(contentsOf: Data("Enter\n".utf8))
            return true
        } catch {
            return false
        }
    }

    /// The last lines the runtime wrote, parsed in Rust into the few markers the launcher shows.
    public static func status(for session: Session, tailLines: Int = 40) throws -> Status {
        try status(log: session.plan.log, tailLines: tailLines)
    }

    public static func status(log: URL, tailLines: Int = 40) throws -> Status {
        try RustBackend.playStatus(log: log, tailLines: tailLines)
    }

    /// The same reading from a memoized head and the lines an incremental tail already holds. The
    /// live poll uses this so it does not re-read a growing log every two seconds.
    public static func status(head: String, tail: [String], tailLines: Int = 40) throws -> Status {
        try RustBackend.playStatus(head: head, tail: tail, tailLines: tailLines)
    }

    /// The runtime's own crash log under the Wine prefix, when one exists.
    public static func crashLog(prefix: URL, fileManager: FileManager = .default) -> URL? {
        let users = prefix.appendingPathComponent("drive_c/users")
        guard let accounts = try? fileManager.contentsOfDirectory(at: users, includingPropertiesForKeys: nil) else {
            return nil
        }
        var found: [(URL, Date)] = []
        for account in accounts {
            let data = account.appendingPathComponent("AppData/Local/victory/data")
            guard let titles = try? fileManager.contentsOfDirectory(at: data, includingPropertiesForKeys: nil) else { continue }
            for title in titles {
                let crash = title.appendingPathComponent("crashes.log")
                guard fileManager.fileExists(atPath: crash.path) else { continue }
                let date = (try? crash.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate ?? .distantPast
                found.append((crash, date))
            }
        }
        return found.max { $0.1 < $1.1 }?.0
    }

    // MARK: Lock and log

    private static func acquireLock(_ url: URL, token: String, fileManager: FileManager) throws {
        do {
            try VXRunLock.acquire(url, token: token, fileManager: fileManager)
        } catch VXRunLock.Held.held(let pid) {
            let text = pid.map { String($0) } ?? "another process"
            throw Failure("VIctory is already running",
                          "A run is already using this checkout (PID \(text)). Stop it before starting another; "
                          + "victory.sh begins with wineserver -k, which would kill the first run.")
        }
    }

    private static func writeLock(_ url: URL, pid: Int32, token: String) {
        VXRunLock.write(url, pid: pid, token: token)
    }

    private static func releaseLock(_ plan: Plan) {
        VXRunLock.release(plan.lockFile)
    }

    private static func removeAccountKeys(_ plan: Plan, fileManager: FileManager) {
        if let keys = plan.accountKeys { try? fileManager.removeItem(at: keys) }
    }

    /// Removes the quit file and the lock only when the lock still names `pid`. An old process's
    /// delayed termination handler must not delete a newer run's lock.
    private static func finish(_ plan: Plan, pid: Int32) {
        try? FileManager.default.removeItem(at: plan.quitFile)
        removeAccountKeys(plan, fileManager: .default)
        if let lock = lockInfo(plan.lockFile), lock.pid == pid, lock.token == plan.runToken {
            releaseLock(plan)
        }
    }

    private static func lockInfo(_ url: URL) -> (pid: Int32, token: String?)? {
        VXRunLock.info(url)
    }

    private static func isAlive(_ pid: Int32) -> Bool {
        guard pid > 0 else { return false }
        if kill(pid, 0) == 0 { return true }
        return errno == EPERM
    }

    /// Ends the script and the build/runtime children it started. The descendants are collected
    /// before the script is signalled, while the parent links still exist, then waited for; false
    /// means something in the tree is still alive and the caller must keep the run lock.
    private static func stopProcessTree(_ process: Process) -> Bool {
        let root = process.processIdentifier
        var pids = descendantPIDs(of: root)
        pids.append(root)
        for pid in pids.reversed() { kill(pid, SIGTERM) }
        if waitForExit(pids, timeout: 3) { return true }
        for pid in pids.reversed() { kill(pid, SIGKILL) }
        return waitForExit(pids, timeout: 2)
    }

    private static func descendantPIDs(of root: Int32) -> [Int32] {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/ps")
        process.arguments = ["-axo", "pid=,ppid="]
        let output = Pipe()
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        do { try process.run() } catch { return [] }
        let data = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        var children: [Int32: [Int32]] = [:]
        for line in String(decoding: data, as: UTF8.self).split(separator: "\n") {
            let fields = line.split(whereSeparator: { $0 == " " || $0 == "\t" })
            guard fields.count >= 2, let pid = Int32(fields[0]), let parent = Int32(fields[1]) else { continue }
            children[parent, default: []].append(pid)
        }
        var found: [Int32] = []
        var queue = children[root] ?? []
        while let pid = queue.popLast() {
            found.append(pid)
            queue.append(contentsOf: children[pid] ?? [])
        }
        return found
    }

    private static func waitForExit(_ pids: [Int32], timeout: TimeInterval) -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if pids.allSatisfy({ !isAlive($0) }) { return true }
            Thread.sleep(forTimeInterval: 0.1)
        }
        return pids.allSatisfy { !isAlive($0) }
    }

    private static func killWineserver(_ plan: Plan) -> Bool {
        let server = plan.wine.deletingLastPathComponent().appendingPathComponent("wineserver")
        guard FileManager.default.isExecutableFile(atPath: server.path) else { return false }
        let process = Process()
        process.executableURL = server
        process.arguments = ["-k"]
        process.environment = plan.environment
        do {
            try process.run()
        } catch {
            return false
        }
        let deadline = Date().addingTimeInterval(5)
        while process.isRunning, Date() < deadline { Thread.sleep(forTimeInterval: 0.1) }
        if process.isRunning { process.terminate() }
        return true
    }
}
