import Foundation

/// The scene a run measured. Elvora never guesses this from a title, a frame rate or a log tail:
/// `unknown` stays unknown and a comparison that needs a known scene stays inconclusive.
public enum VXScene: String, Codable, CaseIterable, Hashable, Sendable {
    case gameplay
    case menu
    case loading
    case benchmark
    case other
    case unknown

    public var title: String {
        switch self {
        case .gameplay: return "Gameplay"
        case .menu: return "Menu"
        case .loading: return "Loading"
        case .benchmark: return "Benchmark"
        case .other: return "Other"
        case .unknown: return "Not recorded"
        }
    }

    public var isKnown: Bool { self != .unknown }

    public static func named(_ raw: String?) -> VXScene? {
        guard let raw else { return nil }
        return VXScene(rawValue: raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased())
    }
}

/// Which cache state a run started in. Cold and warm are different workloads even when the same
/// switches and scene are used; the A/B gates refuse to mix them.
public struct VXCacheEvidence: Codable, Equatable, Sendable {
    public var state: VXCacheCondition
    public var bytes: Int64
    public var files: Int
    public var shadersBytes: Int64
    public var pipelinesBytes: Int64
    public var libraryBytes: Int64
    public var prebuilt: Bool
    public var driverBytes: Int64?
    public var libraryMapped: Bool?
    public var capturedAt: Date

    public init(state: VXCacheCondition, bytes: Int64, files: Int,
                shadersBytes: Int64 = 0, pipelinesBytes: Int64 = 0,
                libraryBytes: Int64 = 0, prebuilt: Bool = false,
                driverBytes: Int64? = nil, libraryMapped: Bool? = nil,
                capturedAt: Date = Date()) {
        self.state = state
        self.bytes = max(0, bytes)
        self.files = max(0, files)
        self.shadersBytes = max(0, shadersBytes)
        self.pipelinesBytes = max(0, pipelinesBytes)
        self.libraryBytes = max(0, libraryBytes)
        self.prebuilt = prebuilt
        self.driverBytes = driverBytes.map { max(0, $0) }
        self.libraryMapped = libraryMapped
        self.capturedAt = capturedAt
    }

    public init(report: VXCacheReport, capturedAt: Date = Date()) {
        self.init(state: report.cacheState, bytes: report.bytes, files: report.files,
                  shadersBytes: report.shadersBytes, pipelinesBytes: report.pipelinesBytes,
                  libraryBytes: report.libraryBytes, prebuilt: report.prebuilt,
                  driverBytes: report.driverBytes, libraryMapped: report.libraryMapped,
                  capturedAt: capturedAt)
    }

    public var summary: String {
        "\(state.rawValue) · \(bytes / (1 << 20)) MB in \(files) file(s) · driver \(driverBytes.map { "\($0 / (1 << 20)) MB" } ?? "not found")"
    }
}

/// What was true immediately before the runtime started: cache state, exact manifest, and the
/// warm/prebuild jobs associated with that manifest. Captured before launch so a first cold run
/// cannot be re-labelled warm by the cache it just wrote.
public struct VXEvidenceBaseline: Equatable, Sendable {
    public var cache: VXCacheEvidence?
    public var manifest: VXManifestEvidence?
    public var warm: VXWarmResult?
    public var prebuild: VXPrebuildResult?

    public init(cache: VXCacheEvidence? = nil, manifest: VXManifestEvidence? = nil,
                warm: VXWarmResult? = nil, prebuild: VXPrebuildResult? = nil) {
        self.cache = cache
        self.manifest = manifest
        self.warm = warm
        self.prebuild = prebuild
    }
}

public enum VXEvidenceCollector {
    /// Reads only local evidence. It never creates, warms, prebuilds or launches anything.
    public static func baseline(plan: VXPlay.Plan, at date: Date = Date()) -> VXEvidenceBaseline {
        // A cache that exists but was not handed to this launch is not this run's cache. The
        // first fault-tracked run uses the Wine prefix; attaching the inactive cache would let a
        // later comparison label it warm.
        guard plan.cacheApplied, let cache = plan.cache else { return VXEvidenceBaseline() }
        let manifestStore = VXManifestStore()
        let mode = VXPrepareRunner.mode(plan)
        let manifest = try? manifestStore.load(titleID: cache.identity.titleID,
                                               identity: cache.identity.digest,
                                               mode: mode)
        let manifestEvidence = manifest.map {
            VXManifestEvidence(manifest: $0,
                               path: manifestStore.jsonURL(titleID: cache.identity.titleID,
                                                           identity: cache.identity.digest,
                                                           mode: mode).path)
        }
        let warm = manifest.flatMap { current in
            (try? VXWarmStore().load())?.result(for: current)
        }
        // Scope the cache report to the warm result's runtime fingerprint before the run starts.
        // Otherwise a foreign or legacy ledger could make the pre-launch cache state look warm.
        let cacheReport = VXCache.report(cache: cache.layout.cacheURL,
                                        driver: cache.layout.driverCacheURL,
                                        runtimeFingerprint: warm?.runtimeFingerprint,
                                        log: plan.log)
        let prebuild = manifest.flatMap { VXPrebuildStore().result(for: $0) }
        return VXEvidenceBaseline(cache: VXCacheEvidence(report: cacheReport, capturedAt: date),
                                  manifest: manifestEvidence, warm: warm, prebuild: prebuild)
    }

    /// The exact runtime and build identity for a finished run. The runtime build record is read
    /// as written because the launch already verified it; this is evidence, not a launch gate.
    public static func versions(plan: VXPlay.Plan, statusBuild: String?,
                                appVersion: String? = nil, appBuild: String? = nil,
                                gameBuild: String? = nil,
                                osVersion: String = ProcessInfo.processInfo.operatingSystemVersionString,
                                machine: String = ProcessInfo.processInfo.hostName) -> VXRunVersions {
        let identity = plan.cache?.identity
        // The runtime may be a verified prebuilt target overlaid on an older external
        // checkout; provenance must name the executable that actually ran. The Rust backend
        // reads the build record and assembles the version fields in one place.
        var payload: [String: Any] = [
            "root": plan.root.path,
            "osVersion": osVersion,
            "machine": machine,
        ]
        if let identity {
            payload["cacheIdentity"] = [
                "titleID": identity.titleID,
                "build": identity.build,
                "gameBytes": identity.gameBytes,
                "gameHash": identity.gameHash,
                "runtimeHash": identity.runtimeHash,
                "host": identity.host,
                "d3dMetalVersion": identity.d3dMetalVersion,
                "profileHash": identity.profileHash,
                "executableName": identity.executableName,
                "driverIdentity": identity.driverIdentity,
                "digest": identity.digest,
            ] as [String: Any]
        }
        if let statusBuild { payload["statusBuild"] = statusBuild }
        if let appVersion { payload["appVersion"] = appVersion }
        if let appBuild { payload["appBuild"] = appBuild }
        if let gameBuild { payload["gameBuild"] = gameBuild }
        do {
            let result = try RustBackend.jsonCommand("vx-evidence-versions", payload: payload)
            return try RustBackend.decodeJSON(VXRunVersions.self, from: result)
        } catch {
            return VXRunVersions(elvoraVersion: appVersion, elvoraBuild: appBuild,
                                 osVersion: osVersion, machine: machine,
                                 runtimeLogBuild: statusBuild,
                                 gameBuild: gameBuild ?? identity?.build,
                                 cacheIdentity: identity?.digest, runtimeHash: identity?.runtimeHash,
                                 host: identity?.host, d3dMetalVersion: identity?.d3dMetalVersion,
                                 profileHash: identity?.profileHash)
        }
    }

    /// One constructor for the compact A/B row and its full context, shared by the GUI and the
    /// CLI. Every system value comes from the same `VXSystemEvidence`, so a compact pressure field
    /// cannot disagree with the context that explains it.
    public static func makeRun(plan: VXPlay.Plan, mode: String, profile: String, build: String,
                               titleID: String?, durationSeconds: Double?,
                               summary: VXFrameSummary, frameSamples: [VXFrameSample],
                               baseline: VXEvidenceBaseline, pipeline: VXPipelineEvidence?,
                               startup: VXStartupEvidence?, pipelineAhead: VXPipelineAheadEvidence?,
                               system: VXSystemEvidence,
                               versions: VXRunVersions, logPath: String,
                               limitations: [String]) -> VXABRun {
        let context = VXRunContext(
            scene: plan.scene, cacheApplied: plan.cacheApplied,
            cache: baseline.cache, manifest: baseline.manifest,
            pipeline: pipeline, startup: startup, system: system, versions: versions,
            logPath: logPath,
            optimisations: plan.performance.tuning.environment.merging([
                "VX_PERFORMANCE_MODE": plan.performance.mode.rawValue,
                "VX_GPU_BUDGET_MB": String(plan.performance.gpuBudgetMB),
            ]) { current, _ in current },
            tuningSummary: plan.performance.tuning.summary.isEmpty ? nil : plan.performance.tuning.summary,
            frameSummary: summary, frameSamples: frameSamples,
            limitations: limitations)
        return VXABRun(mode: mode, profile: profile, build: build, titleID: titleID,
                       durationSeconds: durationSeconds, summary: summary,
                       lever: plan.performance.tuning.lever?.rawValue,
                       leverSwitches: plan.performance.tuning.environment
                        .map { "\($0.key)=\($0.value)" }.sorted(),
                       cacheIdentity: plan.cache?.identity.digest,
                       peakResidentMB: system.peakResidentMB,
                       peakFootprintMB: system.peakFootprintMB,
                       peakSwapUsedMB: system.peakSystemSwapUsedMB,
                       pressureEvents: system.pressureEvents,
                       pipelineAheadRequested: plan.pipelineAhead.enabled || plan.performance.tuning.pipelineAhead,
                       pipelineAheadStatus: plan.pipelineAhead.status.rawValue,
                       pipelineAhead: pipelineAhead,
                       context: context)
    }
}

/// The exact manifest a prepared run was associated with. The full key list stays in the manifest
/// store; this evidence identifies which immutable selection was in force.
public struct VXManifestEvidence: Codable, Equatable, Sendable {
    public var fingerprint: String
    public var build: String
    public var identity: String
    public var mode: String
    public var keys: Int
    public var truncated: Bool
    public var recordedAt: Date
    public var path: String?

    public init(fingerprint: String, build: String, identity: String, mode: String,
                keys: Int, truncated: Bool, recordedAt: Date, path: String? = nil) {
        self.fingerprint = fingerprint
        self.build = build
        self.identity = identity
        self.mode = mode
        self.keys = max(0, keys)
        self.truncated = truncated
        self.recordedAt = recordedAt
        self.path = path
    }

    public init(manifest: VXManifest, path: String? = nil) {
        self.init(fingerprint: manifest.fingerprint, build: manifest.build,
                  identity: manifest.identity, mode: manifest.mode, keys: manifest.keys.count,
                  truncated: manifest.truncated, recordedAt: manifest.recordedAt, path: path)
    }

    public var shortFingerprint: String { String(fingerprint.prefix(16)) }
}

/// One Rust parse of the runtime log, shared by pipeline counters, the ahead summary and startup.
/// Each part stays nil when the log carries no matching line or timestamp.
public struct VXLogEvidence: Sendable {
    public let pipeline: VXPipelineEvidence?
    public let pipelineAhead: VXPipelineAheadEvidence?
    public let startup: VXStartupEvidence?
    public let signals: VXRunSignals

    public init(pipeline: VXPipelineEvidence? = nil, pipelineAhead: VXPipelineAheadEvidence? = nil,
                startup: VXStartupEvidence? = nil,
                signals: VXRunSignals = VXRunSignals(outOfMemory: false, stoppedQueue: false,
                                                     crashed: false, titleExit: nil)) {
        self.pipeline = pipeline
        self.pipelineAhead = pipelineAhead
        self.startup = startup
        self.signals = signals
    }

    public static func read(logText: String, createdAt: Date? = nil,
                            titleExit: String? = nil) throws -> VXLogEvidence {
        let read = try RustBackend.logEvidence(
            text: logText, createdAtEpochSeconds: createdAt?.timeIntervalSince1970)
        return VXLogEvidence(pipeline: read.pipeline, pipelineAhead: read.pipelineAhead,
                             startup: read.startup,
                             signals: VXRunSignals(outOfMemory: read.signals.outOfMemory,
                                                    stoppedQueue: read.signals.stoppedQueue,
                                                    crashed: read.signals.crashed,
                                                    titleExit: titleExit))
    }
}

/// Pipeline and cache work the runtime reported for one run, plus warm/prebuild job evidence when
/// those jobs are associated with the exact manifest. Counts the runtime did not print remain nil.
public struct VXPipelineEvidence: Codable, Equatable, Sendable {
    public var hostPipelinesLoaded: Int?
    public var hostPipelinesMade: Int?
    public var hostPipelinesStartedEarly: Int?
    public var hostPipelinesStartedWhenSet: Int?
    public var hostPipelinesAdmittedWhenSet: Int?
    public var titlePipelinesKnown: Int?
    public var titleShadersKnown: Int?
    public var hostLibraryLoadedBytes: Int64?
    public var hostLibraryLoadMS: Double?
    public var hostLibraryMapped: Bool?
    public var hostLibrarySavedBytes: Int64?
    public var hostLibraryCreated: Int?
    public var hostLibraryDistinct: Int?
    public var shaderCacheHits: Int?
    public var shaderCacheMisses: Int?
    /// The associated warm job's duration. It includes the warm process's own startup; it is not a
    /// sum of per-pipeline compile times.
    public var warmJobSeconds: Double?
    public var warmMade: Int?
    public var warmBad: Int?
    public var warmRefused: Int?
    public var warmCrashed: Int?
    public var warmCompleted: Bool?
    /// The associated prebuild job's duration. It includes the prebuild process's own startup.
    public var prebuildJobSeconds: Double?
    public var prebuildNewlyBuilt: Int?
    public var prebuildLoaded: Int?
    public var prebuildAlreadyBuilt: Int?
    public var prebuildRefused: Int?
    public var prebuildCompleted: Bool?
    public var firstUseCold: Int?
    public var firstUseWaits: Int?
    public var firstUseWaitMS: Double?
    public var aheadStarted: Int?
    public var aheadCompleted: Int?
    public var aheadReused: Int?
    public var aheadSkipped: Int?
    public var aheadPending: Int?
    public var aheadQueueLimit: Int?
    /// First uses that were already ready because the ahead job compiled them, and the ones that
    /// still had to wait. These are the runtime's own counters, not an inferred reduction.
    public var aheadReadyFirstUse: Int?
    public var aheadWaits: Int?
    public var aheadWaitMS: Double?

    public init() {}

    public var hasRuntimeCounters: Bool {
        hostPipelinesLoaded != nil || hostPipelinesMade != nil
            || hostPipelinesStartedEarly != nil || hostPipelinesStartedWhenSet != nil
            || hostPipelinesAdmittedWhenSet != nil || titlePipelinesKnown != nil
            || titleShadersKnown != nil || hostLibraryLoadedBytes != nil
            || hostLibraryLoadMS != nil || hostLibrarySavedBytes != nil
            || shaderCacheHits != nil || shaderCacheMisses != nil
            || firstUseCold != nil || firstUseWaits != nil
    }

    public var summary: String {
        var parts: [String] = []
        if let hostPipelinesLoaded, let hostPipelinesMade {
            parts.append("host pipelines \(hostPipelinesLoaded) loaded, \(hostPipelinesMade) made")
        }
        if let hostPipelinesStartedEarly { parts.append("\(hostPipelinesStartedEarly) early starts") }
        if let hostPipelinesStartedWhenSet { parts.append("\(hostPipelinesStartedWhenSet) set-time starts") }
        if let titlePipelinesKnown { parts.append("\(titlePipelinesKnown) title pipelines known") }
        if let hostLibraryLoadedBytes {
            let load = hostLibraryLoadMS.map { String(format: " in %.1f ms", $0) } ?? ""
            let mapped = hostLibraryMapped.map { $0 ? ", mapped" : ", not mapped" } ?? ""
            parts.append("host library \(hostLibraryLoadedBytes / (1 << 20)) MB loaded\(load)\(mapped)")
        }
        if let hostLibrarySavedBytes {
            parts.append("host library \(hostLibrarySavedBytes / (1 << 20)) MB saved")
        }
        if let created = hostLibraryCreated, let distinct = hostLibraryDistinct {
            parts.append("\(created) entries created, \(distinct) distinct")
        }
        if let hits = shaderCacheHits, let misses = shaderCacheMisses {
            parts.append("shader cache \(hits) hit / \(misses) miss")
        }
        if let firstUseCold {
            let waits = firstUseWaits ?? 0
            let waitMS = firstUseWaitMS.map { String(format: " · %.1f ms", $0) } ?? ""
            parts.append("\(firstUseCold) cold first uses · \(waits) waited\(waitMS)")
        }
        if let aheadReadyFirstUse {
            let waits = aheadWaits ?? 0
            let waitMS = aheadWaitMS.map { String(format: " · %.1f ms", $0) } ?? ""
            parts.append("\(aheadReadyFirstUse) ahead-ready first uses · \(waits) still waited\(waitMS)")
        }
        if let aheadStarted, let aheadCompleted {
            parts.append("ahead \(aheadStarted) started / \(aheadCompleted) completed")
        }
        if let aheadSkipped { parts.append("\(aheadSkipped) ahead skipped") }
        if let warmMade { parts.append("warm made \(warmMade)") }
        if let prebuildNewlyBuilt { parts.append("prebuild built \(prebuildNewlyBuilt)") }
        if let warmJobSeconds { parts.append(String(format: "warm job %.1f s", warmJobSeconds)) }
        if let prebuildJobSeconds { parts.append(String(format: "prebuild job %.1f s", prebuildJobSeconds)) }
        return parts.isEmpty ? "no pipeline counters printed" : parts.joined(separator: " · ")
    }

    /// Adds job evidence only when the caller has checked that the warm/prebuild belongs to the
    /// exact manifest of this run. Missing job results stay nil.
    public mutating func attach(warm: VXWarmResult?, prebuild: VXPrebuildResult?) {
        if let warm {
            warmJobSeconds = warm.durationSeconds
            warmMade = warm.made
            warmBad = warm.bad
            warmRefused = warm.refused
            warmCrashed = warm.crashed
            warmCompleted = warm.completed
        }
        if let prebuild {
            prebuildJobSeconds = prebuild.durationSeconds
            prebuildNewlyBuilt = prebuild.newlyBuilt
            prebuildLoaded = prebuild.loaded
            prebuildAlreadyBuilt = prebuild.alreadyPrebuilt
            prebuildRefused = prebuild.refused
            prebuildCompleted = prebuild.completed
        }
    }
}

/// System evidence measured around the run. CPU is the host process tree measured by `ps`, never
/// the title's internal CPU accounting. GPU utilisation is nil unless a real sampler supplied it;
/// GPU time per report window is the runtime's own `gpuMS` and is kept separate from utilisation.
public struct VXSystemEvidence: Codable, Equatable, Sendable {
    public var peakResidentMB: Double?
    public var peakFootprintMB: Double?
    public var peakSystemSwapUsedMB: Int?
    public var pressureEvents: Int?
    public var peakPressureLevel: Int?
    public var memorySamples: Int?
    public var meanHostCPUPercent: Double?
    public var peakHostCPUPercent: Double?
    public var cpuSamples: Int?
    public var gpuUtilizationPercent: Double?
    public var gpuUtilizationSource: String?
    public var medianGPUTimeMS: Double?
    public var medianCopiesMBPerFrame: Double?
    public var medianTexturesMBPerFrame: Double?
    public var medianCopyBackMBPerFrame: Double?

    public init(peakResidentMB: Double? = nil, peakFootprintMB: Double? = nil,
                peakSystemSwapUsedMB: Int? = nil, pressureEvents: Int? = nil,
                peakPressureLevel: Int? = nil, memorySamples: Int? = nil,
                meanHostCPUPercent: Double? = nil, peakHostCPUPercent: Double? = nil,
                cpuSamples: Int? = nil, gpuUtilizationPercent: Double? = nil,
                gpuUtilizationSource: String? = nil, medianGPUTimeMS: Double? = nil,
                medianCopiesMBPerFrame: Double? = nil,
                medianTexturesMBPerFrame: Double? = nil,
                medianCopyBackMBPerFrame: Double? = nil) {
        self.peakResidentMB = peakResidentMB
        self.peakFootprintMB = peakFootprintMB
        self.peakSystemSwapUsedMB = peakSystemSwapUsedMB
        self.pressureEvents = pressureEvents
        self.peakPressureLevel = peakPressureLevel
        self.memorySamples = memorySamples
        self.meanHostCPUPercent = meanHostCPUPercent
        self.peakHostCPUPercent = peakHostCPUPercent
        self.cpuSamples = cpuSamples
        self.gpuUtilizationPercent = gpuUtilizationPercent
        self.gpuUtilizationSource = gpuUtilizationSource
        self.medianGPUTimeMS = medianGPUTimeMS
        self.medianCopiesMBPerFrame = medianCopiesMBPerFrame
        self.medianTexturesMBPerFrame = medianTexturesMBPerFrame
        self.medianCopyBackMBPerFrame = medianCopyBackMBPerFrame
    }

    public var summary: String {
        if peakResidentMB == nil && peakFootprintMB == nil && peakSystemSwapUsedMB == nil
            && pressureEvents == nil && peakPressureLevel == nil && meanHostCPUPercent == nil
            && peakHostCPUPercent == nil && gpuUtilizationPercent == nil
            && medianGPUTimeMS == nil {
            return "no system samples"
        }
        var parts: [String] = []
        if let peakResidentMB { parts.append(String(format: "peak RSS %.0f MB", peakResidentMB)) }
        if let peakFootprintMB { parts.append(String(format: "footprint %.0f MB", peakFootprintMB)) }
        if let peakSystemSwapUsedMB { parts.append("swap \(peakSystemSwapUsedMB) MB") }
        if let pressureEvents { parts.append("\(pressureEvents) pressure event(s)") }
        if let peakPressureLevel { parts.append("pressure level \(peakPressureLevel)") }
        if let meanHostCPUPercent {
            parts.append(String(format: "host CPU %.1f%% mean", meanHostCPUPercent))
        }
        if let peakHostCPUPercent {
            parts.append(String(format: "%.1f%% peak", peakHostCPUPercent))
        }
        if let gpuUtilizationPercent {
            parts.append(String(format: "GPU %.1f%%", gpuUtilizationPercent))
        } else {
            parts.append("GPU utilisation not measured")
        }
        if let medianGPUTimeMS {
            parts.append(String(format: "GPU time %.1f ms/window", medianGPUTimeMS))
        }
        return parts.isEmpty ? "no system samples" : parts.joined(separator: " · ")
    }
}

/// The exact runtime and build identity attached to an evidence run. `runtimeLogBuild` is the
/// marker the runtime printed; `gameBuild`, cache identity, runtime hash and runtime executable
/// digest come from the cache identity and the verified build record. Missing values stay nil.
public struct VXRunVersions: Codable, Equatable, Sendable {
    public var elvoraVersion: String?
    public var elvoraBuild: String?
    public var osVersion: String?
    public var machine: String?
    public var runtimeLogBuild: String?
    public var gameBuild: String?
    public var cacheIdentity: String?
    public var runtimeHash: String?
    public var runtimeCommit: String?
    public var runtimeExecutableSHA256: String?
    public var runtimeBuiltAt: String?
    public var host: String?
    public var d3dMetalVersion: String?
    public var profileHash: String?

    public init(elvoraVersion: String? = nil, elvoraBuild: String? = nil,
                osVersion: String? = nil, machine: String? = nil,
                runtimeLogBuild: String? = nil, gameBuild: String? = nil,
                cacheIdentity: String? = nil, runtimeHash: String? = nil,
                runtimeCommit: String? = nil, runtimeExecutableSHA256: String? = nil,
                runtimeBuiltAt: String? = nil, host: String? = nil,
                d3dMetalVersion: String? = nil, profileHash: String? = nil) {
        self.elvoraVersion = elvoraVersion
        self.elvoraBuild = elvoraBuild
        self.osVersion = osVersion
        self.machine = machine
        self.runtimeLogBuild = runtimeLogBuild
        self.gameBuild = gameBuild
        self.cacheIdentity = cacheIdentity
        self.runtimeHash = runtimeHash
        self.runtimeCommit = runtimeCommit
        self.runtimeExecutableSHA256 = runtimeExecutableSHA256
        self.runtimeBuiltAt = runtimeBuiltAt
        self.host = host
        self.d3dMetalVersion = d3dMetalVersion
        self.profileHash = profileHash
    }

    public var summary: String {
        var parts: [String] = []
        if let elvoraVersion { parts.append("Elvora \(elvoraVersion)") }
        if let runtimeLogBuild { parts.append("runtime \(runtimeLogBuild)") }
        if let runtimeCommit { parts.append("commit \(runtimeCommit.prefix(12))") }
        if let gameBuild { parts.append("game \(gameBuild)") }
        if let host { parts.append(host) }
        if let d3dMetalVersion { parts.append("D3D12 \(d3dMetalVersion)") }
        if let osVersion { parts.append(osVersion) }
        return parts.isEmpty ? "versions not recorded" : parts.joined(separator: " · ")
    }
}

/// Everything beside the compact A/B row that makes a run reproducible and auditable.
public struct VXRunContext: Codable, Equatable, Sendable {
    public var scene: VXScene
    /// Whether the per-identity cache was actually active for this launch. The first run of a
    /// fault-tracked title deliberately runs from the Wine prefix; a cache snapshot that exists
    /// beside it must not make that run look warm.
    public var cacheApplied: Bool?
    public var cache: VXCacheEvidence?
    public var manifest: VXManifestEvidence?
    public var pipeline: VXPipelineEvidence?
    public var startup: VXStartupEvidence?
    public var system: VXSystemEvidence?
    public var versions: VXRunVersions?
    public var logPath: String?
    /// The exact optimisation switches this launch applied, as environment key/value pairs. Only
    /// documented `VICTORY_*` and `VX_*` keys are stored; the rest of the process environment is
    /// never copied into evidence.
    public var optimisations: [String: String]
    public var tuningSummary: String?
    public var frameSummary: VXFrameSummary?
    /// Raw report lines, retained by the evidence archive. The tuning store strips these after a
    /// successful archive so its 100-run history stays small.
    public var frameSamples: [VXFrameSample]?
    public var limitations: [String]

    public init(scene: VXScene = .unknown, cacheApplied: Bool? = nil,
                cache: VXCacheEvidence? = nil,
                manifest: VXManifestEvidence? = nil, pipeline: VXPipelineEvidence? = nil,
                startup: VXStartupEvidence? = nil, system: VXSystemEvidence? = nil,
                versions: VXRunVersions? = nil, logPath: String? = nil,
                optimisations: [String: String] = [:], tuningSummary: String? = nil,
                frameSummary: VXFrameSummary? = nil,
                frameSamples: [VXFrameSample]? = nil,
                limitations: [String] = []) {
        self.scene = scene
        self.cacheApplied = cacheApplied
        self.cache = cache
        self.manifest = manifest
        self.pipeline = pipeline
        self.startup = startup
        self.system = system
        self.versions = versions
        self.logPath = logPath
        self.optimisations = optimisations.filter { key, _ in
            key.hasPrefix("VICTORY_") || key.hasPrefix("VX_")
        }
        self.tuningSummary = tuningSummary
        self.frameSummary = frameSummary
        self.frameSamples = frameSamples
        self.limitations = limitations
    }

    private enum CodingKeys: String, CodingKey {
        case scene, cacheApplied, cache, manifest, pipeline, startup, system, versions, logPath,
             optimisations, tuningSummary, frameSummary, frameSamples, limitations
    }

    // A context written before a later evidence field existed keeps its measured values and takes
    // the new field's default instead of making the whole document undecodable.
    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        scene = try values.decodeIfPresent(VXScene.self, forKey: .scene) ?? .unknown
        cacheApplied = try values.decodeIfPresent(Bool.self, forKey: .cacheApplied)
        cache = try values.decodeIfPresent(VXCacheEvidence.self, forKey: .cache)
        manifest = try values.decodeIfPresent(VXManifestEvidence.self, forKey: .manifest)
        pipeline = try values.decodeIfPresent(VXPipelineEvidence.self, forKey: .pipeline)
        startup = try values.decodeIfPresent(VXStartupEvidence.self, forKey: .startup)
        system = try values.decodeIfPresent(VXSystemEvidence.self, forKey: .system)
        versions = try values.decodeIfPresent(VXRunVersions.self, forKey: .versions)
        logPath = try values.decodeIfPresent(String.self, forKey: .logPath)
        optimisations = try values.decodeIfPresent([String: String].self, forKey: .optimisations) ?? [:]
        tuningSummary = try values.decodeIfPresent(String.self, forKey: .tuningSummary)
        frameSummary = try values.decodeIfPresent(VXFrameSummary.self, forKey: .frameSummary)
        frameSamples = try values.decodeIfPresent([VXFrameSample].self, forKey: .frameSamples)
        limitations = try values.decodeIfPresent([String].self, forKey: .limitations) ?? []
    }

    /// Limitations that are always true for this measurement, plus the caller's own notes.
    public var declaredLimitations: [String] {
        var items = limitations
        items.append("Frame times are \(VXFrameSummary.measurementBasis), not per-frame samples.")
        items.append("The runtime reports dropped draw calls/dispatches per frame, not dropped presented frames; no dropped-frame count is derived.")
        if scene == .unknown {
            items.append("Scene was not recorded; comparisons that need a scene remain invalid.")
        }
        if let frameSummary, let frameSamples, frameSamples.count > frameSummary.frames {
            items.append("The summary excludes \(frameSummary.skippedWarmupFrames) warm-up report window(s); the raw samples retain all \(frameSamples.count).")
        }
        if let frameSummary, frameSummary.unparsedFrameLines > 0 {
            items.append("\(frameSummary.unparsedFrameLines) frame line(s) looked like a report but could not be parsed; they are counted in the report, not treated as absent.")
        }
        if let frameSummary, frameSummary.slowWindowCount != nil {
            items.append("Slow-window diagnostics count 5-second report windows at the recorded slow and severe thresholds; they are not per-frame hitch counts.")
        }
        if startup == nil {
            items.append("No timestamped first frame was present, so time-to-first-frame is unavailable.")
        }
        if system?.gpuUtilizationPercent == nil {
            items.append("GPU utilisation was not measured; only the runtime's per-window GPU time is reported.")
        }
        if system?.meanHostCPUPercent != nil {
            items.append("CPU is the host process tree measured by ps, not the title's internal CPU accounting.")
        }
        if pipeline?.warmJobSeconds != nil || pipeline?.prebuildJobSeconds != nil {
            items.append("Warm and prebuild job durations include each process's own startup; they are not a sum of per-pipeline compile times.")
        }
        if cacheApplied != true {
            items.append("The per-identity cache was not active for this launch; its cache/manifest evidence is not comparable with an active-cache run.")
        }
        if cache == nil {
            items.append("No cache-state snapshot was attached.")
        }
        if manifest == nil {
            items.append("No pipeline-manifest fingerprint was attached.")
        }
        var seen = Set<String>()
        return items.filter { !$0.isEmpty && seen.insert($0).inserted }
    }
}

/// The structured JSON evidence document. It wraps the compact run with its raw report windows and
/// explicit format/basis metadata. It never includes a game asset, executable or cache file.
public struct VXEvidenceDocument: Codable, Equatable, Sendable {
    public static let schemaVersion = 1
    public static let format = "elvora.vx-performance-evidence"

    public var schemaVersion: Int
    public var format: String
    public var exportedAt: Date
    public var frameTimeBasis: String
    public var run: VXABRun
    public var rawFrameSamples: [VXFrameSample]
    public var limitations: [String]

    public init(run: VXABRun, exportedAt: Date = Date()) {
        var compact = run
        let samples = run.context?.frameSamples ?? []
        compact.context?.frameSamples = nil
        self.schemaVersion = Self.schemaVersion
        self.format = Self.format
        self.exportedAt = exportedAt
        self.frameTimeBasis = VXFrameSummary.measurementBasis
        self.run = compact
        self.rawFrameSamples = samples
        var limits = run.context?.declaredLimitations
            ?? ["This run predates the full evidence context; scene, cache and pipeline association are unavailable."]
        if samples.isEmpty, run.context?.frameSummary != nil {
            limits.append("Raw frame report windows are unavailable for this run; the summary is preserved but cannot be recomputed from this export.")
        }
        self.limitations = limits
    }

    public func data() throws -> Data {
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .secondsSince1970
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        return try encoder.encode(self)
    }

    public func write(to url: URL) throws {
        _ = try RustBackend.jsonCommand("vx-evidence-write", payload: [
            "path": url.path,
            "document": try RustBackend.jsonObject(self),
        ])
    }
}

/// What an archive listing found, including documents that could not be decoded. A corrupt file
/// is kept on disk and reported, never silently treated as an absent run.
public struct VXEvidenceArchiveListing: Equatable, Sendable {
    public var documents: [VXEvidenceDocument]
    public var corruptFiles: [URL]

    public init(documents: [VXEvidenceDocument] = [], corruptFiles: [URL] = []) {
        self.documents = documents
        self.corruptFiles = corruptFiles
    }
}

/// A local archive of full evidence documents. It is created only under Application Support; it
/// never writes to a game dump, a save, a cache or an existing `.Elvora` store.
public struct VXEvidenceArchive: @unchecked Sendable {
    public let folder: URL
    public let fileManager: FileManager

    public init(folder: URL = PerformanceStore.defaultFolder.appendingPathComponent("vx-evidence", isDirectory: true),
                fileManager: FileManager = .default) {
        self.folder = folder
        self.fileManager = fileManager
    }

    public func file(for id: UUID) -> URL {
        folder.appendingPathComponent("vx-run-\(id.uuidString).json")
    }

    @discardableResult
    public func record(_ run: VXABRun, at date: Date = Date()) throws -> URL {
        let document = VXEvidenceDocument(run: run, exportedAt: date)
        let payload: [String: Any] = [
            "folder": folder.path,
            "document": try RustBackend.jsonObject(document),
        ]
        let result = try RustBackend.jsonCommand("vx-evidence-archive-record", payload: payload)
        guard let object = result as? [String: Any], let path = object["path"] as? String else {
            throw RustBackend.Failure("the Rust VORTEX backend returned an invalid evidence archive path")
        }
        return URL(fileURLWithPath: path)
    }

    public func load(id: UUID) -> VXEvidenceDocument? {
        guard let result = try? RustBackend.jsonCommand("vx-evidence-archive-load", payload: [
            "folder": folder.path,
            "id": id.uuidString,
        ]) else { return nil }
        if result is NSNull { return nil }
        return try? RustBackend.decodeJSON(VXEvidenceDocument.self, from: result)
    }

    public func find(_ identifier: String) -> VXEvidenceDocument? {
        guard let result = try? RustBackend.jsonCommand("vx-evidence-archive-find", payload: [
            "folder": folder.path,
            "identifier": identifier,
        ]) as? [String: Any],
        let candidates = result["documents"] as? [Any] else { return nil }
        for candidate in candidates {
            if let document = try? RustBackend.decodeJSON(VXEvidenceDocument.self, from: candidate) {
                return document
            }
        }
        return nil
    }

    /// Newest first, plus every file that could not be decoded. A corrupt document is skipped as
    /// a run, never repaired or guessed at, but it is reported so a listing cannot hide it. The
    /// Rust archive module owns the directory walk, JSON parsing and ordering; Swift's model
    /// decoder is the final authority on what can be displayed as a run.
    public func listing(limit: Int = 250,
                        isCancelled: @Sendable () -> Bool = { false }) -> VXEvidenceArchiveListing {
        if isCancelled() { return VXEvidenceArchiveListing() }
        guard let object = try? RustBackend.jsonCommand("vx-evidence-archive-listing", payload: [
            "folder": folder.path,
            "limit": limit,
        ]) as? [String: Any] else { return VXEvidenceArchiveListing() }
        var documents: [VXEvidenceDocument] = []
        var corrupt = (object["corruptFiles"] as? [String] ?? []).map { URL(fileURLWithPath: $0) }
        if let entries = object["entries"] as? [[String: Any]] {
            for entry in entries {
                guard let candidate = entry["document"],
                      let document = try? RustBackend.decodeJSON(VXEvidenceDocument.self, from: candidate) else {
                    if let path = entry["path"] as? String {
                        corrupt.append(URL(fileURLWithPath: path))
                    }
                    continue
                }
                documents.append(document)
            }
        } else {
            documents = (object["documents"] as? [Any] ?? []).compactMap { entry in
                try? RustBackend.decodeJSON(VXEvidenceDocument.self, from: entry)
            }
        }
        corrupt.sort { $0.lastPathComponent < $1.lastPathComponent }
        return VXEvidenceArchiveListing(documents: documents, corruptFiles: corrupt)
    }

    /// Newest first. A corrupt document is skipped, never repaired or guessed at.
    public func all(limit: Int = 250,
                    isCancelled: @Sendable () -> Bool = { false }) -> [VXEvidenceDocument] {
        listing(limit: limit, isCancelled: isCancelled).documents
    }

    public func latest(titleID: String? = nil, scene: VXScene? = nil) -> VXEvidenceDocument? {
        var payload: [String: Any] = ["folder": folder.path]
        if let titleID { payload["titleID"] = titleID }
        if let scene { payload["scene"] = scene.rawValue }
        guard let result = try? RustBackend.jsonCommand("vx-evidence-archive-latest", payload: payload) as? [String: Any],
              let candidates = result["documents"] as? [Any] else { return nil }
        for candidate in candidates {
            if let document = try? RustBackend.decodeJSON(VXEvidenceDocument.self, from: candidate) {
                return document
            }
        }
        return nil
    }
}

public enum VXRunComparisonVerdict: String, Codable, Sendable {
    case improvement
    case regression
    case noMeasuredDifference
    case inconclusive
}

/// A descriptive comparison of two individual runs. It is deliberately not a statistical claim:
/// one pair cannot separate a change from noise. The panel and CLI use it to show what moved and
/// whether the two runs were even comparable.
public struct VXRunComparison: Codable, Equatable, Sendable {
    public var beforeID: UUID
    public var afterID: UUID
    public var titleID: String?
    public var scene: VXScene?
    public var cacheState: VXCacheCondition?
    public var verdict: VXRunComparisonVerdict
    public var p50DeltaPercent: Double?
    public var p95DeltaPercent: Double?
    public var p99DeltaPercent: Double?
    public var maxDeltaPercent: Double?
    public var medianFPSDeltaPercent: Double?
    public var onePercentLowFPSDeltaPercent: Double?
    public var peakRSSDeltaPercent: Double?
    public var peakFootprintDeltaPercent: Double?
    public var timeToFirstFrameDeltaPercent: Double?
    public var droppedDrawsPerFrameDelta: Double?
    public var beforeDurationSeconds: Double?
    public var afterDurationSeconds: Double?
    public var beforeRawFrameWindows: Int
    public var afterRawFrameWindows: Int
    public var beforeMeasuredFrameWindows: Int
    public var afterMeasuredFrameWindows: Int
    public var underSampled: Bool
    public var reasons: [String]
    public var warnings: [String]
    /// A single pair is never claimable. Kept explicit so a UI cannot accidentally present this as
    /// the A/B protocol's result.
    public var isClaimable: Bool { false }

    public var summary: String {
        func percent(_ value: Double?) -> String {
            value.map { String(format: "%+.1f%%", $0) } ?? "unavailable"
        }
        var parts = ["p50 \(percent(p50DeltaPercent))", "p99 \(percent(p99DeltaPercent))",
                     "1%-low FPS \(percent(onePercentLowFPSDeltaPercent))",
                     "RSS \(percent(peakRSSDeltaPercent))",
                     "TTFF \(percent(timeToFirstFrameDeltaPercent))"]
        parts.append("samples before \(beforeMeasuredFrameWindows)/\(beforeRawFrameWindows) windows"
            + (beforeDurationSeconds.map { String(format: " (%.0f s)", $0) } ?? " (duration unknown)"))
        parts.append("after \(afterMeasuredFrameWindows)/\(afterRawFrameWindows) windows"
            + (afterDurationSeconds.map { String(format: " (%.0f s)", $0) } ?? " (duration unknown)"))
        if let scene { parts.append("scene \(scene.rawValue)") }
        if let cacheState { parts.append("cache \(cacheState.rawValue)") }
        if underSampled { parts.append("under-sampled pair") }
        let label: String
        switch verdict {
        case .improvement: label = "descriptive improvement"
        case .regression: label = "descriptive regression"
        case .noMeasuredDifference: label = "no measured difference"
        case .inconclusive: label = "inconclusive"
        }
        var text = "\(label): " + parts.joined(separator: " · ")
        if !reasons.isEmpty { text += ". " + reasons.joined(separator: "; ") }
        text += ". Single pair: not a statistical claim."
        return text
    }
}

public enum VXRunComparisonPolicy {
    /// Compares one run to another only when title, build, scene, cache state and draw workload are
    /// comparable. The comparison and verdict are computed by the Rust VORTEX module.
    public static func compare(before: VXABRun, after: VXABRun) -> VXRunComparison {
        do {
            let payload: [String: Any] = [
                "before": try RustBackend.jsonObject(before),
                "after": try RustBackend.jsonObject(after),
            ]
            let result = try RustBackend.jsonCommand("vx-evidence-compare", payload: payload)
            return try RustBackend.decodeJSON(VXRunComparison.self, from: result)
        } catch {
            return VXRunComparison(beforeID: before.id, afterID: after.id,
                                   titleID: before.titleID ?? after.titleID,
                                   scene: nil, cacheState: nil, verdict: .inconclusive,
                                   p50DeltaPercent: nil, p95DeltaPercent: nil,
                                   p99DeltaPercent: nil, maxDeltaPercent: nil,
                                   medianFPSDeltaPercent: nil,
                                   onePercentLowFPSDeltaPercent: nil,
                                   peakRSSDeltaPercent: nil, peakFootprintDeltaPercent: nil,
                                   timeToFirstFrameDeltaPercent: nil,
                                   droppedDrawsPerFrameDelta: nil,
                                   beforeDurationSeconds: before.durationSeconds,
                                   afterDurationSeconds: after.durationSeconds,
                                   beforeRawFrameWindows: before.rawFrameWindows ?? before.frames,
                                   afterRawFrameWindows: after.rawFrameWindows ?? after.frames,
                                   beforeMeasuredFrameWindows: before.frames,
                                   afterMeasuredFrameWindows: after.frames,
                                   underSampled: false,
                                   reasons: ["the Rust VORTEX backend could not compare runs"],
                                   warnings: [])
        }
    }

    /// The newest checkout and newest candidate in one title's history, if both exist.
    public static func latestPair(runs: [VXABRun], titleID: String? = nil) -> VXRunComparison? {
        do {
            let encoded = try runs.map { try RustBackend.jsonObject($0) }
            var payload: [String: Any] = ["runs": encoded]
            if let titleID { payload["titleID"] = titleID }
            let result = try RustBackend.jsonCommand("vx-evidence-latest-pair", payload: payload)
            if result is NSNull { return nil }
            return try RustBackend.decodeJSON(VXRunComparison.self, from: result)
        } catch {
            return nil
        }
    }
}
