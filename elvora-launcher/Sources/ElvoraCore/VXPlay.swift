import Foundation

/// The VORTEX Xbox play path for an Xbox title: the user's VIctory checkout, started
/// through its own `tools/macos/victory.sh` under CrossOver Wine and Apple's D3DMetal (or
/// VIctory's own D3D12-on-Metal host when that Wine has it installed). The title still runs on
/// VIctory's GPL runtime and Metal; no VIctory code is linked into the Elvora process or app.
/// A verified `VXRuntimeManager` build record lets the script skip Cargo on later launches.
///
/// The launcher owns the lifecycle around the script: one run at a time, a unique log and quit
/// file outside the checkout, the console/profile choice, a memory- and CPU-conscious profile,
/// graceful stop through `VICTORY_QUIT_FILE`, and the user-facing reading of the runtime's log.
public enum VXPlay {
    /// The environment switch a verified `VXRuntimeManager` record sets so the runtime script
    /// skips its own Cargo build. This is still a separate GPL runtime process under Wine.
    public static let runtimeSkipBuildKey = "VICTORY_SKIP_BUILD"
    /// The checkout this user asked the launcher to drive: where the setup instructions clone
    /// VIctory. `VICTORY_ROOT` overrides it; the vendored tree is a fallback for a source
    /// checkout without the external one.
    public static var userCheckout: URL {
        FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Documents/VIctory-macOS", isDirectory: true)
    }

    public static let supportedProfiles = ["16gb", "24gb", "m1max", "m5pro", "m5air-16gb", "fps30", "zerocopy"]

    /// GTA VI's Xbox identifier. Its first screen is the account picker, and VORTEX exposes one
    /// offline local user, so the picker has no profile list to choose from. Other titles are
    /// left alone: an unconditional Enter would also confirm a main menu they did not ask about.
    public static let emptyAccountPickerTitleID = "XBXF944C"

    /// Whether this launch should choose the only local player after the title asks for its
    /// user. Only the known empty-picker title opts in.
    public static func selectsOnlyPlayer(titleID: String?) -> Bool {
        titleID?.uppercased() == emptyAccountPickerTitleID
    }

    public struct Plan: Equatable, Sendable {
        public let root: URL
        /// The checkout that supplied the runtime executable and its build record. It is the
        /// launch root unless a verified vendored target is overlaid on an older external one.
        public let runtimeRoot: URL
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
        if selectsOnlyPlayer(titleID: titleID), memory <= UInt64(8) * 1024 * 1024 * 1024 {
            return .optimised
        }
        return .checkout
    }

    /// A non-blocking warning for the one measured case that cannot fit: GTA VI on an 8 GB Mac
    /// reached a 13.8 GB footprint and a Metal out-of-memory stop. Readiness still lets the user
    /// try; the row says what to expect instead of discovering it after a black screen.
    public static func memoryWarning(titleID: String?, memory: UInt64) -> String? {
        guard selectsOnlyPlayer(titleID: titleID),
              memory <= UInt64(8) * 1024 * 1024 * 1024 else { return nil }
        let gb = max(1, Int(memory / (1 << 30)))
        return "This Mac has \(gb) GB of memory. GTA VI's runtime is documented for 16 GB or more, so it may stop after a black screen."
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
        /// A non-blocking warning, such as an older external runtime that could not use the
        /// mouse-capable vendored target. The panel shows it even when every item is ready.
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
                                 externalCheckout: URL? = nil,
                                 runtimeSource: URL? = nil) -> Readiness {
        let manager = fileManager
        let home = home ?? manager.homeDirectoryForCurrentUser
        let originalFolder = original.deletingLastPathComponent()
        let executable = manager.fileExists(atPath: originalFolder.appendingPathComponent("appdata0.rpf").path)
            ? original
            : (stagedExecutable(for: original, home: home, fileManager: manager) ?? original)
        var roots: [URL] = []
        if let path = environment["VICTORY_ROOT"] ?? environment["ELVORA_VICTORY_ROOT"], !path.isEmpty {
            roots.append(URL(fileURLWithPath: (path as NSString).expandingTildeInPath))
        }
        if let path = environment["ELVORA_VICTORY_SCRIPT"], !path.isEmpty {
            roots.append(URL(fileURLWithPath: (path as NSString).expandingTildeInPath)
                .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent())
        }
        roots.append(externalCheckout ?? userCheckout)
        roots.append(sourceRoot)
        if let resources = Bundle.main.resourceURL {
            roots.append(resources.appendingPathComponent("victory", isDirectory: true))
        }
        let explicitScript = script
        let script = script ?? roots.map { $0.appendingPathComponent("tools/macos/victory.sh") }
            .first { manager.isExecutableFile(atPath: $0.path) }
        let root = script?.deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            ?? roots.first
        let wine: URL? = {
            if let explicit = environment["WINE"], !explicit.isEmpty {
                let url = URL(fileURLWithPath: (explicit as NSString).expandingTildeInPath)
                return manager.isExecutableFile(atPath: url.path) ? url : nil
            }
            guard let root else { return nil }
            let cache = home.appendingPathComponent("Library/Caches/victory-macos/target/wine-cx/bin/wine")
            return [root.appendingPathComponent("target/wine-cx/bin/wine"), cache]
                .first { manager.isExecutableFile(atPath: $0.path) }
        }()
        let wineRoot = wine?.deletingLastPathComponent().deletingLastPathComponent()
        let metal = wineRoot?.appendingPathComponent("lib/external/D3DMetal.framework")
        let metalVersion = metal.flatMap { d3dMetalVersion($0, fileManager: manager) }
        let host: String = {
            guard let wine else { return "d3d12" }
            return resolvedHost(wine: wine, environment: environment, fileManager: manager) ?? "unknown"
        }()
        let explicitRuntime = explicitScript != nil || isExplicitRuntime(environment: environment)
        let runtime: RuntimeSelection? = {
            guard let root, let script else { return nil }
            return chooseRuntimeRoot(launchRoot: root,
                                     script: script,
                                     expectedHost: host,
                                     expectedDiagnostics: environment["VICTORY_DIAGNOSTICS"] == "1",
                                     explicit: explicitRuntime,
                                     runtimeSource: runtimeSource,
                                     fileManager: manager)
        }()
        let runtimeRoot = runtime?.root ?? root
        let victory = runtimeRoot?.appendingPathComponent("target/x86_64-pc-windows-gnullvm/release/victory.exe")
        let profileName: String = {
            if let set = environment["VICTORY_SET"], !set.isEmpty { return set }
            let gb = (physicalMemory ?? ProcessInfo.processInfo.physicalMemory) / (1 << 30)
            switch gb { case 32...: return "m1max"; case 24..<32: return "24gb"; default: return "16gb" }
        }()
        let profile = root?.appendingPathComponent("tools/macos/sets/\(profileName).txt")
        let gameFolder = executable.deletingLastPathComponent()
        let prefix = URL(fileURLWithPath: environment["WINEPREFIX"] ??
                         root?.appendingPathComponent("target/wineprefix-play").path ?? "")
        let hasPrefix = manager.fileExists(atPath: prefix.path)

        var items: [Readiness.Item] = []
        items.append(.init(requirement: .script, ready: script != nil,
                           detail: script?.path ?? "No tools/macos/victory.sh was found. Set VICTORY_ROOT or run setup."))
        items.append(.init(requirement: .wine, ready: wine != nil,
                           detail: wine?.path ?? "No Wine under target/wine-cx. Run ./setup.sh."))
        items.append(.init(requirement: .wineserver,
                           ready: wine.map { manager.isExecutableFile(atPath: $0.deletingLastPathComponent().appendingPathComponent("wineserver").path) } ?? false,
                           detail: wine.map { $0.deletingLastPathComponent().appendingPathComponent("wineserver").path }
                               ?? "wineserver is missing beside Wine."))
        items.append(.init(requirement: .d3dMetal,
                           ready: metalVersion.map(supportsD3DMetal) ?? false,
                           detail: metalVersion.map { "GPTK \($0) at \(metal?.path ?? "")" }
                               ?? "D3DMetal is missing or unreadable. Install Apple's Game Porting Toolkit 4.0 beta 3 or newer."))
        let victoryDetail: String? = victory.map { path in
            runtime.map { $0.detail } ?? path.path
        }
        items.append(.init(requirement: .victory, ready: victory.map { manager.isExecutableFile(atPath: $0.path) } ?? false,
                           detail: victoryDetail ?? "victory.exe is missing. Run ./setup.sh."))
        items.append(.init(requirement: .profile,
                           ready: profile.map { manager.fileExists(atPath: $0.path) && ((try? $0.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0) > 0 } ?? false,
                           detail: profile?.path ?? "No VIctory profile was found."))
        items.append(.init(requirement: .title, ready: manager.isReadableFile(atPath: executable.path),
                           detail: executable.path))
        let flatArchive = gameFolder.appendingPathComponent("appdata0.rpf")
        let nestedArchive = gameFolder.appendingPathComponent("Game/appdata0.rpf")
        items.append(.init(requirement: .packages, ready: manager.fileExists(atPath: flatArchive.path),
                           detail: manager.fileExists(atPath: flatArchive.path) ? flatArchive.path
                               : manager.fileExists(atPath: nestedArchive.path)
                                   ? "appdata0.rpf is nested at \(nestedArchive.path); VIctory needs it beside the executable."
                                   : "appdata0.rpf is missing beside \(gameFolder.path)."))
        items.append(.init(requirement: .prefix,
                           ready: !hasPrefix || manager.fileExists(atPath: prefix.appendingPathComponent("drive_c").path),
                           detail: hasPrefix ? prefix.path : "\(prefix.path) will be created on the first Wine run."))
        // A network volume turns every package read into a wait; a local SSD is what the runtime's
        // streaming assumes. Low free space is named without blocking a run the user chose.
        // Report the dump the user picked, not the local stage: a nested network dump must keep
        // its warning even though the packages are symlinked from a local folder.
        // The cache identity hashes only the title executable, runtime and profile. Readiness
        // still works when one is missing; the storage row then falls back to the old prefix scan.
        let cacheContext: VXCacheState? = {
            guard let victory, let profile, let metalVersion else { return nil }
            return try? VXCacheState.make(titleID: titleID,
                                            build: build,
                                            source: source ?? original,
                                            runtime: victory,
                                            runtimeHash: runtime?.status.verifiedExecutableSHA256,
                                            host: host,
                                            d3dMetalVersion: metalVersion,
                                            profile: profile,
                                            home: home,
                                            fileManager: manager,
                                            driverCacheURL: driverCacheURL)
        }()
        let cacheURL = cacheContext?.layout.cacheURL ?? prefix
        let storage = VXStorage.report(dump: (source ?? original).deletingLastPathComponent(),
                                       cache: cacheURL, fileManager: manager)
        // A cold shader cache explains a slow first launch; the scan is bounded so opening the
        // panel does not walk tens of thousands of files.
        let cacheReport = cacheContext.map {
            VXCache.report(cache: $0.layout.cacheURL, driver: $0.layout.driverCacheURL,
                           limit: 5_000, fileManager: manager)
        } ?? (hasPrefix ? VXCache.report(prefix: prefix, limit: 5_000, fileManager: manager) : nil)
        var storageParts = [storage.summary, cacheReport?.summary].compactMap { $0 }
        if !storage.isReady { storageParts.append("the runtime's VICTORY_DSTORAGE_WORKERS is documented for a share") }
        let storageDetail = storageParts.joined(separator: " · ")
        items.append(.init(requirement: .storage, ready: storage.isReady, detail: storageDetail))
        // A normal launch that has to keep an older external runtime must say so; otherwise the
        // ready checklist looks identical to a successful mouse-runtime overlay.
        let runtimeWarning: String? = {
            guard !explicitRuntime, let root, let runtime,
                  runtime.root.standardizedFileURL == root.standardizedFileURL,
                  !hasMouseRuntime(root: root, fileManager: manager) else { return nil }
            return runtime.detail
        }()
        let lowMemoryWarning = memoryWarning(
            titleID: titleID,
            memory: physicalMemory ?? ProcessInfo.processInfo.physicalMemory)
        let warning = [runtimeWarning, lowMemoryWarning].compactMap { $0 }.joined(separator: "\n")
        return Readiness(items: items, cache: cacheContext, warning: warning.isEmpty ? nil : warning)
    }

    /// The vendored checkout beside this package: a launch-root fallback when no external
    /// checkout exists, and the source of the verified target overlaid on an older external
    /// runtime. It is absent in a shipped app, which is why the build/packaging scripts must
    /// keep a runtime beside the app.
    public static var sourceRoot: URL {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appendingPathComponent("third_party/victory-macos", isDirectory: true)
    }

    /// The checkout's setup.sh, when it is there, for the launcher's explicit setup button.
    public static func setupScript(environment: [String: String] = ProcessInfo.processInfo.environment,
                                   fileManager: FileManager = .default) -> URL? {
        var roots: [URL] = []
        if let path = environment["VICTORY_ROOT"] ?? environment["ELVORA_VICTORY_ROOT"], !path.isEmpty {
            roots.append(URL(fileURLWithPath: (path as NSString).expandingTildeInPath))
        }
        if let path = environment["ELVORA_VICTORY_SCRIPT"], !path.isEmpty {
            roots.append(URL(fileURLWithPath: (path as NSString).expandingTildeInPath)
                .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent())
        }
        roots.append(userCheckout)
        roots.append(sourceRoot)
        return roots.map { $0.appendingPathComponent("setup.sh") }
            .first { fileManager.isExecutableFile(atPath: $0.path) }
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
                            externalCheckout: URL? = nil,
                            runtimeSource: URL? = nil) throws -> Plan {
        let manager = fileManager
        let home = home ?? manager.homeDirectoryForCurrentUser
        let externalCheckout = externalCheckout ?? userCheckout
        let explicitRuntime = script != nil || isExplicitRuntime(environment: environment)
        let root = try resolveRoot(environment: environment, explicitScript: script,
                                   externalCheckout: externalCheckout, fileManager: manager)
        let script = script ?? root.appendingPathComponent("tools/macos/victory.sh")
        guard manager.isExecutableFile(atPath: script.path) else {
            throw Failure("The VIctory runtime is not set up",
                          "\(script.path) is missing or not executable. Run ./setup.sh in \(root.path).")
        }
        let wine = try resolveWine(root: root, environment: environment, home: home, fileManager: manager)
        try checkD3DMetal(wine: wine, root: root, fileManager: manager)
        // The external checkout is the launch, Wine, prefix and profile root. If it predates
        // the mouse runtime, a verified vendored target can be overlaid without changing any
        // of those paths or writing into the external checkout.
        let host = resolvedHost(wine: wine, environment: environment, fileManager: manager) ?? "d3d12"
        let runtime = chooseRuntimeRoot(launchRoot: root,
                                        script: script,
                                        expectedHost: host,
                                        expectedDiagnostics: environment["VICTORY_DIAGNOSTICS"] == "1",
                                        explicit: explicitRuntime,
                                        runtimeSource: runtimeSource,
                                        fileManager: manager)

        guard manager.isReadableFile(atPath: executable.path) else {
            throw Failure("The Xbox title cannot be read",
                          "The executable at \(executable.path) is missing or not readable.")
        }
        let gameFolder = executable.deletingLastPathComponent()
        guard isOutside(executable, root) else {
            throw Failure("The game folder is inside the runtime checkout",
                          "Move the dump outside \(root.path); the runtime refuses paths below its own repository.")
        }
        let victory = runtime.root.appendingPathComponent("target/x86_64-pc-windows-gnullvm/release/victory.exe")
        guard manager.isExecutableFile(atPath: victory.path) else {
            throw Failure("The VIctory runtime is not built",
                          "victory.exe is missing at \(victory.path). Run ./setup.sh in \(root.path).")
        }
        let startup = gameFolder.appendingPathComponent("appdata0.rpf")
        guard manager.fileExists(atPath: startup.path) else {
            let nested = gameFolder.appendingPathComponent("Game/appdata0.rpf")
            let hint = manager.fileExists(atPath: nested.path)
                ? "appdata0.rpf is nested at \(nested.path). VIctory needs every package's files directly beside the executable; use a flat staging folder or move them up."
                : "appdata0.rpf is missing beside \(executable.path)."
            throw Failure("The game packages are not flat", hint)
        }

        var environment = environment
        environment["WINE"] = wine.path
        environment["PATH"] = augmentedPath(environment["PATH"], home: home.path)
        if environment["WINEPREFIX"]?.isEmpty != false {
            environment["WINEPREFIX"] = root.appendingPathComponent("target/wineprefix-play").path
        }
        environment["VICTORY_GAME_DIR"] = gameFolder.path
        environment["VICTORY_RUNTIME_MANIFEST"] = VXRuntimeManager.manifestURL(root: runtime.root).path
        let memory = physicalMemory ?? ProcessInfo.processInfo.physicalMemory
        let profile = try resolveProfile(profile ?? environment["VICTORY_SET"], root: root, memory: memory,
                                         fileManager: manager)
        environment["VICTORY_SET"] = profile
        let console = console ?? (memory < UInt64(32) * 1024 * 1024 * 1024 ? "series-s" : "series-x")
        let mode: PerformanceMode
        if lever != nil {
            // A single-lever run is a candidate-side experiment; the caller cannot accidentally
            // launch the checkout side and believe the lever was applied.
            mode = .optimised
        } else if let raw = environment["VX_PERFORMANCE_MODE"], !raw.isEmpty {
            guard let parsed = PerformanceMode(rawValue: raw) else {
                throw Failure("No such VORTEX performance mode",
                              "VX_PERFORMANCE_MODE is optimised or checkout, not \(raw).")
            }
            mode = parsed
        } else if let stored = tuning.mode, let parsed = PerformanceMode(rawValue: stored) {
            // The panel's persisted side, so the user can alternate checkout and optimised for
            // the five-run A/B without editing the environment. The environment still wins.
            mode = parsed
        } else {
            // GTA VI on 8 GB cannot hold the checkout's texture profile through the world load;
            // use the documented memory ladder there. Every other launch and every explicit
            // checkout choice keeps the untouched baseline for a comparable A/B.
            mode = defaultPerformanceMode(titleID: titleID, memory: memory)
        }
        // GTA VI's normal optimised launch always uses the measured low-detail set. Checkout
        // stays the untouched A/B baseline, and a selected single lever is not mixed with it.
        let lowDetail = lowDetailEnabled(mode: mode, titleID: titleID, state: tuning,
                                         environment: environment, lever: lever)
        var performance = try applyPerformance(profile: profile, console: console, memory: memory,
                                               wine: wine, environment: &environment, mode: mode,
                                               state: tuning, lowDetail: lowDetail,
                                               fileManager: manager, lever: lever)
        // The selected runtime was verified against the same host before it was chosen. Only a
        // verified record may hand victory.sh the skip-build and target-directory switches.
        environment.removeValue(forKey: VXPlay.runtimeSkipBuildKey)
        environment.removeValue(forKey: "VICTORY_RUNTIME_TARGET_DIR")
        for (key, value) in VXRuntimeManager.environment(for: runtime.status) {
            environment[key] = value
        }
        let sourceURL = source ?? executable
        let cache: VXCacheState
        if let cacheContext {
            cache = cacheContext
        } else {
            let wineRoot = wine.deletingLastPathComponent().deletingLastPathComponent()
            let metal = wineRoot.appendingPathComponent("lib/external/D3DMetal.framework")
            let metalVersion = d3dMetalVersion(metal, fileManager: manager) ?? "unknown"
            let profileFile = root.appendingPathComponent("tools/macos/sets/\(profile).txt")
            cache = try VXCacheState.make(titleID: titleID,
                                            build: build,
                                            source: sourceURL,
                                            runtime: victory,
                                            runtimeHash: runtime.status.verifiedExecutableSHA256,
                                            host: performance.host,
                                            d3dMetalVersion: metalVersion,
                                            profile: profileFile,
                                            home: home,
                                            fileManager: manager)
        }
        // A launch that asks for a key file gets one before the title starts. The runtime reads
        // its Windows path, so the environment carries the Z: form while this process writes the
        // Mac file. A caller's own VICTORY_KEYS_FILE wins: its keys are not ours to append to.
        var keyFile = accountKeys
        if keyFile != nil, let existing = environment["VICTORY_KEYS_FILE"], !existing.isEmpty {
            keyFile = nil
        }
        if let keyFile {
            environment["VICTORY_KEYS_FILE"] = windowsPath(keyFile)
        }
        // The runtime's cache is app-owned and outside the Wine prefix. The data directory is
        // intentionally untouched: saves and profiles stay where the runtime put them.
        //
        // Fault tracking reads `<cache>/wide` lists, but `victory.sh` deliberately skips making
        // them when `VICTORY_CACHE_DIR` is set. A pre-identity prefix normally has them; copy them
        // in. If none exist yet, leave the cache directory unset for this run so the runtime's own
        // script can seed the prefix, and try again on the next planning pass.
        var cacheApplied = true
        let profileFile = root.appendingPathComponent("tools/macos/sets/\(profile).txt")
        if let prefixPath = environment["WINEPREFIX"] {
            let prefix = URL(fileURLWithPath: prefixPath)
            if VXLaunchEnvironment.faultTrackingEnabled(profile: profileFile, environment: environment,
                                                         fileManager: manager),
               VXLaunchEnvironment.wideListCount(in: cache.layout.cacheURL, fileManager: manager) == 0 {
                VXLaunchEnvironment.migrateWideLists(prefix: prefix,
                                                     to: cache.layout.cacheURL,
                                                     fileManager: manager)
                cacheApplied = VXLaunchEnvironment.wideListCount(in: cache.layout.cacheURL,
                                                                 fileManager: manager) > 0
            }
            // The prefix's earlier real runs also hold the title's early-pipeline selection.
            // Copy it once (merging, never replacing the prefix) so a new identity cache does
            // not start with an empty selection.
            VXLaunchEnvironment.migratePipelineHistory(prefix: prefix,
                                                       to: cache.layout.cacheURL,
                                                       fileManager: manager)
        }
        if cacheApplied {
            VXLaunchEnvironment.apply(cache, to: &environment)
        } else {
            // Do not leave an inherited path that would trigger the same skipped bootstrap.
            environment.removeValue(forKey: "VICTORY_CACHE_DIR")
        }
        try VXLaunchEnvironment.validate(cache, environment: environment)

        // Pipeline-ahead is only a prepared launch feature. Every path runs the decision; a
        // caller may bypass the decision with `requirePreparedPipelineAhead: false`, but the
        // cleanup below still strips the switch unless the decision is `.enabled`.
        var pipelineAhead = VXPipelineAheadDecision.notRequested()
        let aheadRequested = environment["VICTORY_PIPELINE_AHEAD"] == "1"
        if aheadRequested && mode == .optimised && requirePreparedPipelineAhead {
            let modeString = mode.rawValue + (performance.tuning.lowDetail ? "-lowdetail" : "")
            let manifest = try? manifestStore.load(titleID: cache.identity.titleID,
                                                   identity: cache.identity.digest,
                                                   mode: modeString)
            let warm = manifest.flatMap { current in
                (try? warmStore.load())?.result(for: current)
            }
            let mapped = VXCache.libraryMapped(log: log)
            let report = VXCache.report(cache: cache.layout.cacheURL,
                                        driver: cache.layout.driverCacheURL,
                                        libraryMapped: mapped,
                                        runtimeFingerprint: warm?.runtimeFingerprint)
            pipelineAhead = VXPipelineAheadPolicy.decide(requested: true,
                                                         cacheApplied: cacheApplied,
                                                         manifest: manifest,
                                                         warm: warm,
                                                         cacheReport: report,
                                                         mode: modeString,
                                                         cacheURL: cacheApplied ? cache.layout.cacheURL : nil,
                                                         libraryMapped: mapped)
        } else if aheadRequested && mode == .checkout {
            pipelineAhead = .notApplicable("the checkout side leaves the runtime profile untouched")
        } else if environment["VICTORY_PIPELINE_AHEAD"] == "0" {
            pipelineAhead = .disabled("explicitly disabled by VICTORY_PIPELINE_AHEAD=0")
        } else if aheadRequested {
            pipelineAhead = .notApplicable("this plan did not require a prepared cache")
        }
        // Only an enabled decision may carry the switch to the runtime. Checkout plans, direct
        // `plan` callers and a failed gate must not leave an ungated `VICTORY_PIPELINE_AHEAD=1`
        // behind: the runtime would then compile ahead without the prepared-cache check, the
        // bounded queue or the pause-file control. An explicit `=0` is kept as the user's
        // disable signal; every other non-enabled path strips the ahead switches.
        if pipelineAhead.enabled {
            for (key, value) in pipelineAhead.environment { environment[key] = value }
            performance = performance.withPipelineAhead(true)
        } else {
            if environment["VICTORY_PIPELINE_AHEAD"] == "0" {
                environment["VICTORY_PIPELINE_AHEAD"] = "0"
            } else {
                environment.removeValue(forKey: "VICTORY_PIPELINE_AHEAD")
            }
            environment.removeValue(forKey: "VICTORY_PIPELINE_AHEAD_MAX")
            environment.removeValue(forKey: "VICTORY_PIPELINE_AHEAD_PAUSE_FILE")
            performance = performance.withPipelineAhead(false)
        }
        let quit = quit ?? URL(fileURLWithPath: "/tmp/victory-quit-\(UUID().uuidString)")
        environment["VICTORY_QUIT_FILE"] = quit.path
        // The runtime writes its pipeline book only when this is exactly "1". An inherited value
        // from the caller must not turn every ordinary launch into a recording run.
        if recordPipelines {
            environment["VICTORY_PIPELINE_BOOK"] = "1"
        } else {
            environment.removeValue(forKey: "VICTORY_PIPELINE_BOOK")
        }

        let log = log ?? home
            .appendingPathComponent("Library/Logs/Elvora/Victory/run-\(UUID().uuidString).log")
        let lock = lock ?? home
            .appendingPathComponent("Library/Application Support/Elvora/victory-run.lock")

        return Plan(root: root,
                    runtimeRoot: runtime.root,
                    script: script,
                    wine: wine,
                    game: executable,
                    arguments: ["run", windowsPath(executable), "--console", console, "--execute"],
                    environment: environment,
                    workingDirectory: root,
                    log: log,
                    quitFile: quit,
                    lockFile: lock,
                    profile: profile,
                    console: console,
                    performance: performance,
                    runToken: UUID().uuidString,
                    titleID: titleID ?? cache.identity.titleID,
                    scene: scene,
                    warmupFrames: tuning.warmupFrames,
                    source: sourceURL,
                    cache: cache,
                    cacheApplied: cacheApplied,
                    recordPipelines: recordPipelines,
                    accountKeys: keyFile,
                    runtimePrebuilt: runtime.status.isReady,
                    runtimeDetail: runtime.detail,
                    pipelineAhead: pipelineAhead)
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
                                   externalCheckout: URL? = nil,
                                   runtimeSource: URL? = nil) throws -> Plan {
        let staged = try stageGameFiles(for: executable, home: home, fileManager: fileManager)
        let readiness = readiness(executable: staged, source: executable,
                                  titleID: titleID, build: build,
                                  environment: environment, script: script,
                                  physicalMemory: physicalMemory, home: home,
                                  fileManager: fileManager,
                                  driverCacheURL: driverCacheURL,
                                  externalCheckout: externalCheckout,
                                  runtimeSource: runtimeSource)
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
                                externalCheckout: externalCheckout, runtimeSource: runtimeSource)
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

    /// The last lines the runtime wrote, parsed into the few markers the launcher shows.
    public static func status(for session: Session, tailLines: Int = 40) -> Status {
        status(log: session.plan.log, tailLines: tailLines)
    }

    public static func status(log: URL, tailLines: Int = 40) -> Status {
        let text = readHeadAndTail(log)
        let lines = text.split(separator: "\n", omittingEmptySubsequences: false).map(String.init)
        var status = Status()
        status.tail = Array(lines.suffix(tailLines))
        for line in lines { parse(line, into: &status) }
        return status
    }

    /// The same reading from a memoized head and the lines an incremental tail already holds. The
    /// live poll uses this so it does not re-read a growing log every two seconds.
    public static func status(head: String, tail: [String], tailLines: Int = 40) -> Status {
        var status = Status()
        status.tail = Array(tail.suffix(tailLines))
        for line in head.split(separator: "\n", omittingEmptySubsequences: false).map(String.init) {
            parse(line, into: &status)
        }
        for line in tail { parse(line, into: &status) }
        return status
    }

    private static func parse(_ line: String, into status: inout Status) {
        let trimmed = line.trimmingCharacters(in: .whitespaces)
        if trimmed.hasPrefix("build          ") {
            status.build = String(trimmed.dropFirst("build          ".count))
        } else if trimmed.hasPrefix("console        ") {
            status.console = String(trimmed.dropFirst("console        ".count))
        } else if trimmed.hasPrefix("title dll      ") {
            let name = String(trimmed.dropFirst("title dll      ".count))
            if !name.isEmpty, !status.titleDLLs.contains(name) { status.titleDLLs.append(name) }
        } else if trimmed.hasPrefix("missing dlls   ") {
            let names = String(trimmed.dropFirst("missing dlls   ".count))
                .split(separator: ",")
                .map { $0.trimmingCharacters(in: .whitespaces) }
                .filter { !$0.isEmpty }
            for name in names where !status.missingDLLs.contains(name) { status.missingDLLs.append(name) }
        } else if let failure = VXGPUFailure(logText: trimmed) {
            // The out-of-memory line is the cause; the later "host queue stopped" line is its
            // consequence. Keep the cause when both appear.
            if failure == .outOfMemory || status.gpuFailure == nil { status.gpuFailure = failure }
        } else if trimmed.hasPrefix("title exited with ") {
            status.titleExit = String(trimmed.dropFirst("title exited with ".count))
        } else if status.titleExit == nil, let exit = exitCode(in: trimmed) {
            status.titleExit = exit
        } else if status.host == nil,
                  let backend = hostBackend(in: trimmed) {
            status.host = backend
        }
    }

    /// The runtime's last line ends `…; exiting with 0`, the only exit form a real log carries;
    /// the older `title exited with` form is kept for logs that use it.
    private static func exitCode(in line: String) -> String? {
        guard let range = line.range(of: "exiting with ") else { return nil }
        let value = line[range.upperBound...].prefix { $0.isNumber || $0 == "-" }
        return value.isEmpty ? nil : String(value)
    }

    /// The runtime's own choice, `selected host GPU backend backend="d3d12"`, so the panel can
    /// say which GPU backend is drawing instead of inferring one.
    private static func hostBackend(in line: String) -> String? {
        guard line.contains("selected host GPU backend"), let start = line.range(of: "backend=\"") else { return nil }
        let rest = line[start.upperBound...]
        guard let end = rest.firstIndex(of: "\"") else { return nil }
        let value = rest[..<end]
        return value.isEmpty ? nil : String(value)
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

    // MARK: Paths and prerequisites

    private struct RuntimeSelection {
        let root: URL
        let status: VXRuntimeStatus
        let detail: String
    }

    /// Whether the caller deliberately named the runtime checkout. A deliberate selection keeps
    /// the old precedence exactly; automatic overlay is only for the normal external-first path.
    private static func isExplicitRuntime(environment: [String: String]) -> Bool {
        ["VICTORY_ROOT", "ELVORA_VICTORY_ROOT", "ELVORA_VICTORY_SCRIPT"].contains {
            environment[$0]?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false
        }
    }

    /// A source checkout has the mouse implementation when its HLE module carries both the
    /// switch and the stand-in-pad merge. A binary-only checkout is treated as not capable, which
    /// falls back to the external runtime rather than inferring a capability from a path name.
    private static func hasMouseRuntime(root: URL, fileManager: FileManager) -> Bool {
        let source = root.appendingPathComponent("crates/victory-hle/src/modules/gameinput.rs")
        guard let text = try? String(contentsOf: source, encoding: .utf8) else { return false }
        return text.contains("VICTORY_MOUSE") && text.contains("merge_mouse")
    }

    /// Older checkouts may predate the skip-build protocol; never hand them a trust switch they
    /// do not understand. The bundled external script is checked as text, before launch.
    private static func scriptSupportsRuntimeTarget(_ script: URL, fileManager: FileManager) -> Bool {
        guard let text = try? String(contentsOf: script, encoding: .utf8) else { return false }
        return text.contains("VICTORY_RUNTIME_TARGET_DIR")
    }

    /// Selects the executable/manifest root without moving the launch root. The external
    /// checkout remains authoritative for its script, Wine, prefix, profile and saves; only a
    /// verified vendored target is substituted when the external source predates mouse input.
    private static func chooseRuntimeRoot(launchRoot: URL,
                                          script: URL,
                                          expectedHost: String,
                                          expectedDiagnostics: Bool,
                                          explicit: Bool,
                                          runtimeSource: URL?,
                                          fileManager: FileManager) -> RuntimeSelection {
        func inspect(_ root: URL) -> VXRuntimeStatus {
            VXRuntimeManager.inspect(root: root, expectedHost: expectedHost,
                                     expectedDiagnostics: expectedDiagnostics,
                                     fileManager: fileManager)
        }
        let launchStatus = inspect(launchRoot)
        guard !explicit, !hasMouseRuntime(root: launchRoot, fileManager: fileManager) else {
            return RuntimeSelection(root: launchRoot, status: launchStatus, detail: launchStatus.detail)
        }
        guard scriptSupportsRuntimeTarget(script, fileManager: fileManager) else {
            return RuntimeSelection(
                root: launchRoot,
                status: launchStatus,
                detail: launchStatus.detail
                    + " The external runtime predates mouse support and its victory.sh cannot use a separate runtime target; update it before expecting mouse controls."
            )
        }
        var candidates: [URL] = [runtimeSource ?? sourceRoot]
        if let resources = Bundle.main.resourceURL {
            candidates.append(resources.appendingPathComponent("victory", isDirectory: true))
        }
        for candidate in candidates where candidate.standardizedFileURL != launchRoot.standardizedFileURL {
            guard hasMouseRuntime(root: candidate, fileManager: fileManager) else { continue }
            let status = inspect(candidate)
            guard status.isReady else { continue }
            return RuntimeSelection(
                root: candidate,
                status: status,
                detail: "Using the verified vendored mouse runtime target at \(candidate.path); "
                    + "the external checkout remains the launch, Wine, prefix and profile root. "
                    + status.detail
            )
        }
        return RuntimeSelection(
            root: launchRoot,
            status: launchStatus,
            detail: launchStatus.detail
                + " The external runtime predates mouse support and no verified vendored target was available; build it once with elvora-launcher/scripts/build-victory.sh to enable mouse controls."
        )
    }

    private static func resolveRoot(environment: [String: String],
                                    explicitScript: URL?,
                                    externalCheckout: URL,
                                    fileManager: FileManager) throws -> URL {
        if let explicitScript {
            let root = explicitScript.deletingLastPathComponent()
                .deletingLastPathComponent()
                .deletingLastPathComponent()
            guard fileManager.fileExists(atPath: root.path) else {
                throw Failure("The VIctory runtime is not set up", "The checkout at \(root.path) does not exist.")
            }
            return root
        }
        var roots: [URL] = []
        if let path = environment["VICTORY_ROOT"] ?? environment["ELVORA_VICTORY_ROOT"], !path.isEmpty {
            roots.append(URL(fileURLWithPath: (path as NSString).expandingTildeInPath))
        }
        if let path = environment["ELVORA_VICTORY_SCRIPT"], !path.isEmpty {
            roots.append(URL(fileURLWithPath: (path as NSString).expandingTildeInPath)
                .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent())
        }
        roots.append(externalCheckout)
        roots.append(sourceRoot)
        if let resources = Bundle.main.resourceURL {
            roots.append(resources.appendingPathComponent("victory", isDirectory: true))
        }
        for root in roots where fileManager.isExecutableFile(atPath: root.appendingPathComponent("tools/macos/victory.sh").path) {
            return root
        }
        if let first = roots.first {
            throw Failure("The VIctory runtime is not set up",
                          "No tools/macos/victory.sh was found under \(first.path). Run ./setup.sh there, or set VICTORY_ROOT.")
        }
        throw Failure("The VIctory runtime is not set up", "No VIctory checkout was found. Set VICTORY_ROOT.")
    }

    private static func resolveWine(root: URL,
                                    environment: [String: String],
                                    home: URL,
                                    fileManager: FileManager) throws -> URL {
        if let explicit = environment["WINE"], !explicit.isEmpty {
            let url = URL(fileURLWithPath: (explicit as NSString).expandingTildeInPath)
            guard fileManager.isExecutableFile(atPath: url.path) else {
                throw Failure("The Wine executable was not found",
                              "WINE names \(url.path), but it is not executable. Clear WINE to use VIctory's own Wine.")
            }
            return url
        }
        let cache = home.appendingPathComponent("Library/Caches/victory-macos/target/wine-cx/bin/wine")
        let candidates = [root.appendingPathComponent("target/wine-cx/bin/wine"), cache]
        guard let wine = candidates.first(where: { fileManager.isExecutableFile(atPath: $0.path) }) else {
            throw Failure("The runtime's Wine is not built",
                          "Run ./setup.sh in \(root.path).")
        }
        return wine
    }

    private static func checkD3DMetal(wine: URL, root: URL, fileManager: FileManager) throws {
        let wineRoot = wine.deletingLastPathComponent().deletingLastPathComponent()
        let metal = wineRoot.appendingPathComponent("lib/external/D3DMetal.framework")
        guard fileManager.fileExists(atPath: metal.path) else {
            throw Failure("D3DMetal is missing",
                          "Install Apple's Game Porting Toolkit 4.0 beta 3 or newer and re-run ./setup.sh in \(root.path). "
                          + "Expected \(metal.path).")
        }
        guard let version = d3dMetalVersion(metal, fileManager: fileManager), supportsD3DMetal(version) else {
            throw Failure("D3DMetal is incomplete",
                          "\(metal.path) must contain D3DMetal 4.0 beta 3 or newer with its Info.plist and binary. "
                          + "Re-run ./setup.sh in \(root.path) after installing Apple's current Game Porting Toolkit.")
        }
    }

    private static func d3dMetalVersion(_ framework: URL, fileManager: FileManager) -> String? {
        let candidates = [framework.appendingPathComponent("Versions/A/Resources/Info.plist"),
                          framework.appendingPathComponent("Contents/Info.plist"),
                          framework.appendingPathComponent("Resources/Info.plist")]
        for plist in candidates {
            guard let data = try? Data(contentsOf: plist),
                  let object = try? PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any],
                  let version = object["CFBundleShortVersionString"] as? String else { continue }
            let binary = framework.appendingPathComponent("Versions/A/D3DMetal")
            let top = framework.appendingPathComponent("D3DMetal")
            guard fileManager.isExecutableFile(atPath: binary.path) || fileManager.isExecutableFile(atPath: top.path) else {
                return nil
            }
            return version
        }
        return nil
    }

    private static func supportsD3DMetal(_ version: String) -> Bool {
        let lower = version.lowercased()
        let numbers = lower.split(separator: "b").first?.split(separator: ".").compactMap { Int($0) } ?? []
        guard let major = numbers.first else { return false }
        if major != 4 { return major > 4 }
        let minor = numbers.dropFirst().first ?? 0
        if minor > 0 { return true }
        guard let bIndex = lower.firstIndex(of: "b") else { return true }
        return (Int(lower[lower.index(after: bIndex)...].prefix { $0.isNumber }) ?? 0) >= 3
    }

    /// The effective low-detail policy for one launch. GTA VI's normal optimised launch always
    /// uses the measured set; checkout stays the untouched A/B baseline, and a selected single
    /// lever is not mixed with it. Other titles opt in through the toggle or `VX_LOW_DETAIL=1`.
    private static func lowDetailEnabled(mode: PerformanceMode, titleID: String?,
                                         state: VXTuningState, environment: [String: String],
                                         lever: VXMemoryLever?) -> Bool {
        guard mode == .optimised else { return false }
        let forced = selectsOnlyPlayer(titleID: titleID)
            && lever == nil && state.selectedLever == nil
        return forced || state.lowDetail || environment["VX_LOW_DETAIL"] == "1"
    }

    /// Applies the launcher's performance profile as environment variables. The checkout's own
    /// set remains the base; values already in the caller's environment win. The GPU budget is a
    /// conservative cap for the host GPU heaps, not a measured prediction for the title.
    private static func applyPerformance(profile: String, console: String, memory: UInt64,
                                         wine: URL, environment: inout [String: String],
                                         mode: PerformanceMode, state: VXTuningState,
                                         lowDetail: Bool,
                                         fileManager: FileManager,
                                         lever: VXMemoryLever? = nil) throws -> Performance {
        let memoryGB = max(1, Int(memory / (1 << 30)))
        let host: String
        if let resolved = resolvedHost(wine: wine, environment: environment, fileManager: fileManager) {
            host = resolved
        } else {
            let requested = environment["VICTORY_HOST"]?.trimmingCharacters(in: .whitespaces) ?? ""
            throw Failure("No such VORTEX GPU host",
                          "VICTORY_HOST is metal or d3d12, not \(requested).")
        }

        func setIfUnset(_ key: String, _ value: String) {
            if environment[key]?.trimmingCharacters(in: .whitespaces).isEmpty != false {
                environment[key] = value
            }
        }

        let automaticBudget: Int = {
            let fraction: Double
            switch memoryGB {
            case ...16: fraction = 0.30
            case 17...32: fraction = 0.35
            default: fraction = 0.40
            }
            let raw = Int(Double(memoryGB) * 1024 * fraction)
            // Round up to a whole 512 MiB so the cap does not sit just below a useful heap size,
            // and never start below the floor 2,048 MB is documented to fail.
            return min(49_152, max(VXGPUBudgetLadder.floor, ((raw + 511) / 512) * 512))
        }()
        if mode == .checkout {
            // The baseline side of a VORTEX A/B: leave every checkout value untouched.
            return Performance(memoryGB: memoryGB, profile: "checkout-default", console: console, host: host,
                               gpuBudgetMB: 0, memorySaver: false, mode: mode, ceilingProbe: false,
                               tuning: .baseline)
        }
        let requestedBudget = environment["VICTORY_GPU_BUDGET_MB"].flatMap { Int($0) }
        // The caller's own budget wins, then the ladder the watchdog persisted, then the memory
        // fraction. The ladder only ever moves one documented rung at a time.
        // 2,048 MB is documented to stop this title, so neither a stored budget from an older
        // build nor an environment override may launch below the ladder's floor.
        let gpuBudget = requestedBudget.map { max(VXGPUBudgetLadder.floor, min(49_152, $0)) }
            ?? state.gpuBudgetMB.map { max(VXGPUBudgetLadder.floor, min(49_152, $0)) }
            ?? automaticBudget
        environment["VICTORY_GPU_BUDGET_MB"] = String(gpuBudget)
        setIfUnset("VICTORY_HOST", host)

        // CPU-side switches measured by the runtime's testers (m5pro/24gb sets): Wine sync on
        // Mach semaphores, title queues on a submit thread, and cheaper heap sync/list walks.
        setIfUnset("WINEMSYNC", "1")
        setIfUnset("VICTORY_ASYNC_SUBMIT", "1")
        setIfUnset("VICTORY_QUICK_SYNC", "1")
        setIfUnset("VICTORY_DISJOINT_SPANS", "1")
        setIfUnset("VICTORY_CENSUS_FAST", "1")

        // On the Macs where the runtime has run out of memory, give host textures back sooner
        // and step over the world-load pool trap. The upscaler is the documented workaround for
        // 16 GB Macs that otherwise stop on the FSR4 size check.
        let memorySaver = memoryGB <= 24
        if memorySaver {
            setIfUnset("VICTORY_STEP_OVER", "pool")
            if memoryGB <= 16 { setIfUnset("VICTORY_UPSCALER", "6") }
        }

        // The 8 GB ladder: smaller texture heaps that empty whole, no empty heap kept, unused
        // host copies given up after 30 s, the 420 MiB shader arena, the written-pipeline cache
        // and pipelines started when set. A value the caller set wins over every one of these.
        let tuning = VXTuning.automatic(memoryGB: memoryGB, state: state,
                                        lowDetail: lowDetail, lever: lever)
        for (key, value) in tuning.environment { setIfUnset(key, value) }
        // A one-run diagnostic: no host draws, so the title's own CPU work is the whole frame.
        if state.ceilingProbe { setIfUnset("VICTORY_NO_DRAWS", "1") }

        return Performance(memoryGB: memoryGB, profile: profile, console: console, host: host,
                           gpuBudgetMB: gpuBudget, memorySaver: memorySaver, mode: mode,
                           ceilingProbe: state.ceilingProbe, tuning: tuning)
    }

    /// VIctory's own D3D12/DXGI host needs these Wine DLLs; without them the default D3DMetal
    /// path is the GPU path and no extra switch is set.
    private static func supportsMetalHost(wine: URL, fileManager: FileManager) -> Bool {
        let dlls = wine.deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("lib/wine/x86_64-windows")
        return ["winemetal.dll", "victorymsc.dll"]
            .allSatisfy { fileManager.fileExists(atPath: dlls.appendingPathComponent($0).path) }
    }

    /// The one host decision used by both `plan` and `readiness`: an explicit valid host wins,
    /// otherwise the Wine DLLs decide. Nil means the caller named an invalid host.
    private static func resolvedHost(wine: URL, environment: [String: String],
                                     fileManager: FileManager) -> String? {
        let requested = environment["VICTORY_HOST"]?.trimmingCharacters(in: .whitespaces) ?? ""
        if !requested.isEmpty {
            return requested == "metal" || requested == "d3d12" ? requested : nil
        }
        return supportsMetalHost(wine: wine, fileManager: fileManager) ? "metal" : "d3d12"
    }

    private static func resolveProfile(_ requested: String?, root: URL, memory: UInt64?,
                                       fileManager: FileManager) throws -> String {
        let profile: String
        if let requested, !requested.isEmpty {
            profile = requested
        } else {
            let gb = (memory ?? ProcessInfo.processInfo.physicalMemory) / (1 << 30)
            switch gb {
            case 32...: profile = "m1max"
            case 24..<32: profile = "24gb"
            default: profile = "16gb"
            }
        }
        let file = root.appendingPathComponent("tools/macos/sets/\(profile).txt")
        guard fileManager.fileExists(atPath: file.path) else {
            throw Failure("No such VORTEX profile",
                          "VICTORY_SET=\(profile) has no tools/macos/sets/\(profile).txt. The sets are: "
                          + supportedProfiles.joined(separator: ", ") + ".")
        }
        return profile
    }

    private static func isOutside(_ url: URL, _ root: URL) -> Bool {
        let path = url.standardizedFileURL.path
        let prefix = root.standardizedFileURL.path + "/"
        return !path.hasPrefix(prefix)
    }

    private static func windowsPath(_ url: URL) -> String {
        "Z:" + url.standardizedFileURL.path.replacingOccurrences(of: "/", with: "\\")
    }

    private static func augmentedPath(_ path: String?, home: String) -> String {
        let common = ["\(home)/.cargo/bin", "/opt/homebrew/opt/rustup/bin", "/opt/homebrew/bin", "/usr/local/bin"]
        var parts = (path ?? "").split(separator: ":").map(String.init)
        for entry in common where !parts.contains(entry) { parts.insert(entry, at: 0) }
        return parts.joined(separator: ":")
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

    /// The first 128 KiB keeps the build/console markers even after a long run has pushed the
    /// tail window past them; the last 256 KiB supplies the current failure lines. A short log is
    /// read once, not twice.
    private static func readHeadAndTail(_ url: URL) -> String {
        guard let handle = try? FileHandle(forReadingFrom: url) else { return "" }
        defer { try? handle.close() }
        guard let end = try? handle.seekToEnd() else { return "" }
        if end <= UInt64(128 << 10) {
            try? handle.seek(toOffset: 0)
            return String(decoding: (try? handle.readToEnd()) ?? Data(), as: UTF8.self)
        }
        try? handle.seek(toOffset: 0)
        let head = (try? handle.read(upToCount: 128 << 10)) ?? Data()
        let start = end > UInt64(256 << 10) ? end - UInt64(256 << 10) : 0
        try? handle.seek(toOffset: start)
        let tail = (try? handle.readToEnd()) ?? Data()
        return String(decoding: head, as: UTF8.self) + "\n" + String(decoding: tail, as: UTF8.self)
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
