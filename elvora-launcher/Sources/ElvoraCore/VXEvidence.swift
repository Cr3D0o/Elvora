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
                                        libraryMapped: VXCache.libraryMapped(log: plan.log),
                                        runtimeFingerprint: warm?.runtimeFingerprint)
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
        // The runtime may be a verified vendored target overlaid on an older external
        // checkout; provenance must name the executable that actually ran.
        let runtime = VXRuntimeManager.recordedManifest(root: plan.runtimeRoot)
        let trimmedGameBuild = gameBuild?.trimmingCharacters(in: .whitespacesAndNewlines)
        let explicitGameBuild = (trimmedGameBuild?.isEmpty == false) ? trimmedGameBuild : nil
        return VXRunVersions(elvoraVersion: appVersion, elvoraBuild: appBuild,
                             osVersion: osVersion, machine: machine,
                             runtimeLogBuild: statusBuild, gameBuild: explicitGameBuild ?? identity?.build,
                             cacheIdentity: identity?.digest, runtimeHash: identity?.runtimeHash,
                             runtimeCommit: runtime?.sourceHead,
                             runtimeExecutableSHA256: runtime?.executableSHA256,
                             runtimeBuiltAt: runtime?.builtAt, host: identity?.host,
                             d3dMetalVersion: identity?.d3dMetalVersion,
                             profileHash: identity?.profileHash)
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

    /// Reads the last occurrence of each runtime counter line. A line that is absent leaves its
    /// fields nil. The log may carry ANSI colour, so the timestamp prefix is ignored.
    public static func read(logText: String) -> VXPipelineEvidence? {
        var evidence = VXPipelineEvidence()
        var found = false
        for rawLine in logText.split(whereSeparator: \.isNewline) {
            let line = VXEvidenceLogFields.plain(String(rawLine))
            if line.contains("host pipelines all made") {
                let values = VXEvidenceLogFields.fields(after: "host pipelines all made", in: line)
                evidence.hostPipelinesMade = VXEvidenceLogFields.integer(values["made"])
                evidence.hostPipelinesLoaded = VXEvidenceLogFields.integer(values["loaded"])
                evidence.hostPipelinesStartedEarly = VXEvidenceLogFields.integer(values["started_early"])
                evidence.hostPipelinesStartedWhenSet = VXEvidenceLogFields.integer(values["started_when_set"])
                evidence.hostPipelinesAdmittedWhenSet = VXEvidenceLogFields.integer(values["admitted_when_set"])
                found = true
            } else if line.contains("host pipeline library saved") {
                let values = VXEvidenceLogFields.fields(after: "host pipeline library saved", in: line)
                evidence.hostLibrarySavedBytes = VXEvidenceLogFields.int64(values["bytes"])
                evidence.hostPipelinesMade = VXEvidenceLogFields.integer(values["made"]) ?? evidence.hostPipelinesMade
                evidence.hostPipelinesLoaded = VXEvidenceLogFields.integer(values["loaded"]) ?? evidence.hostPipelinesLoaded
                evidence.hostPipelinesStartedEarly = VXEvidenceLogFields.integer(values["started_early"]) ?? evidence.hostPipelinesStartedEarly
                evidence.hostLibraryCreated = VXEvidenceLogFields.integer(values["created"])
                evidence.hostLibraryDistinct = VXEvidenceLogFields.integer(values["distinct"])
                evidence.shaderCacheHits = VXEvidenceLogFields.integer(values["shaders_cached"])
                evidence.shaderCacheMisses = VXEvidenceLogFields.integer(values["shaders_translated"])
                found = true
            } else if line.contains("host pipeline library loaded") {
                let values = VXEvidenceLogFields.fields(after: "host pipeline library loaded", in: line)
                evidence.hostLibraryLoadedBytes = VXEvidenceLogFields.int64(values["bytes"])
                evidence.hostLibraryLoadMS = VXEvidenceLogFields.number(values["ms"])
                evidence.hostLibraryMapped = VXEvidenceLogFields.boolean(values["mapped"])
                found = true
            } else if line.contains("title pipelines known from earlier runs") {
                let values = VXEvidenceLogFields.fields(after: "title pipelines known from earlier runs", in: line)
                evidence.titlePipelinesKnown = VXEvidenceLogFields.integer(values["pipelines"])
                evidence.titleShadersKnown = VXEvidenceLogFields.integer(values["shaders"])
                found = true
            } else if line.contains("shaders from the cache and translated so far") {
                let values = VXEvidenceLogFields.fields(after: "shaders from the cache and translated so far", in: line)
                evidence.shaderCacheHits = VXEvidenceLogFields.integer(values["hits"]) ?? evidence.shaderCacheHits
                evidence.shaderCacheMisses = VXEvidenceLogFields.integer(values["misses"]) ?? evidence.shaderCacheMisses
                found = true
            }
        }
        if let ahead = VXPipelineAheadEvidence.read(logText: logText) {
            evidence.aheadStarted = ahead.started
            evidence.aheadCompleted = ahead.completed
            evidence.aheadReused = ahead.reused
            evidence.aheadSkipped = ahead.skipped
            evidence.aheadPending = ahead.pending
            evidence.aheadQueueLimit = ahead.queueLimit
            evidence.firstUseCold = ahead.firstUseCold
            evidence.firstUseWaits = ahead.firstUseWaits
            evidence.firstUseWaitMS = ahead.firstUseWaitMS
            evidence.aheadReadyFirstUse = ahead.aheadReadyFirstUse
            evidence.aheadWaits = ahead.aheadWaits
            evidence.aheadWaitMS = ahead.aheadWaitMS
            found = true
        }
        return found ? evidence : nil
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
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(),
                                                withIntermediateDirectories: true)
        try data().write(to: url, options: .atomic)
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

    private static let lock = NSLock()

    public func file(for id: UUID) -> URL {
        folder.appendingPathComponent("vx-run-\(id.uuidString).json")
    }

    @discardableResult
    public func record(_ run: VXABRun, at date: Date = Date()) throws -> URL {
        Self.lock.lock()
        defer { Self.lock.unlock() }
        let document = VXEvidenceDocument(run: run, exportedAt: date)
        let url = file(for: run.id)
        try document.write(to: url)
        return url
    }

    public func load(id: UUID) -> VXEvidenceDocument? {
        guard let data = try? Data(contentsOf: file(for: id)) else { return nil }
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .secondsSince1970
        return try? decoder.decode(VXEvidenceDocument.self, from: data)
    }

    public func find(_ identifier: String) -> VXEvidenceDocument? {
        let needle = identifier.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !needle.isEmpty else { return nil }
        if let exact = UUID(uuidString: needle), let document = load(id: exact) { return exactDocument(exact, document) }
        return all().first { $0.run.id.uuidString.lowercased().hasPrefix(needle) }
    }

    private func exactDocument(_ id: UUID, _ document: VXEvidenceDocument) -> VXEvidenceDocument? {
        document.run.id == id ? document : nil
    }

    /// Newest first, plus every file that could not be decoded. A corrupt document is skipped as
    /// a run, never repaired or guessed at, but it is reported so a listing cannot hide it.
    public func listing(limit: Int = 250,
                        isCancelled: @Sendable () -> Bool = { false }) -> VXEvidenceArchiveListing {
        guard let urls = try? fileManager.contentsOfDirectory(at: folder,
                                                               includingPropertiesForKeys: [.contentModificationDateKey],
                                                               options: [.skipsHiddenFiles]) else {
            return VXEvidenceArchiveListing()
        }
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .secondsSince1970
        var documents: [VXEvidenceDocument] = []
        var corrupt: [URL] = []
        for url in urls where url.lastPathComponent.hasPrefix("vx-run-") && url.pathExtension == "json" {
            if isCancelled() { break }
            guard let data = try? Data(contentsOf: url),
                  let document = try? decoder.decode(VXEvidenceDocument.self, from: data) else {
                corrupt.append(url)
                continue
            }
            documents.append(document)
        }
        documents.sort { $0.exportedAt > $1.exportedAt }
        corrupt.sort { $0.lastPathComponent < $1.lastPathComponent }
        return VXEvidenceArchiveListing(documents: Array(documents.prefix(max(0, limit))),
                                        corruptFiles: corrupt)
    }

    /// Newest first. A corrupt document is skipped, never repaired or guessed at.
    public func all(limit: Int = 250,
                    isCancelled: @Sendable () -> Bool = { false }) -> [VXEvidenceDocument] {
        listing(limit: limit, isCancelled: isCancelled).documents
    }

    public func latest(titleID: String? = nil, scene: VXScene? = nil) -> VXEvidenceDocument? {
        all().first { document in
            (titleID == nil || document.run.titleID == titleID)
                && (scene == nil || document.run.scene == scene)
        }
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
    /// comparable. The verdict is descriptive and never claimable on its own.
    public static func compare(before: VXABRun, after: VXABRun) -> VXRunComparison {
        var reasons: [String] = []
        var warnings: [String] = [
            "Single pair: this is a descriptive comparison, not a statistical claim.",
            "Frame times are \(VXFrameSummary.measurementBasis).",
        ]
        if before.id == after.id { reasons.append("the two sides are the same run") }
        if before.titleID != after.titleID { reasons.append("title IDs differ") }
        if before.build != after.build { reasons.append("runtime build markers differ") }
        let beforeScene = before.scene
        let afterScene = after.scene
        if beforeScene == nil || afterScene == nil || beforeScene == .unknown || afterScene == .unknown {
            reasons.append("scene was not recorded for both runs")
        } else if beforeScene != afterScene {
            reasons.append("scenes differ")
        }
        if before.cacheApplied != true || after.cacheApplied != true {
            reasons.append("the per-identity cache was not active for both runs")
        }
        if before.cacheState == nil || after.cacheState == nil {
            reasons.append("cache state was not recorded for both runs")
        } else if before.cacheState != after.cacheState {
            reasons.append("cache states differ")
        }
        if before.effectiveCacheIdentity == nil || after.effectiveCacheIdentity == nil {
            reasons.append("cache identity was not recorded for both runs")
        } else if before.effectiveCacheIdentity != after.effectiveCacheIdentity {
            reasons.append("cache identities differ")
        }
        let beforeWarmup = before.context?.frameSummary?.skippedWarmupFrames
        let afterWarmup = after.context?.frameSummary?.skippedWarmupFrames
        if beforeWarmup == nil || afterWarmup == nil {
            reasons.append("warm-up exclusion was not recorded for both runs")
        } else if beforeWarmup != afterWarmup {
            reasons.append("warm-up exclusions differ")
        }
        if before.draws <= 0 || after.draws <= 0 {
            reasons.append("draw workload was not recorded for both runs")
        } else {
            let difference = abs(Double(after.draws - before.draws)) / Double(before.draws)
            if difference > VXABPolicy.drawsTolerance {
                reasons.append(String(format: "draw counts differ by %.0f%%", difference * 100))
            }
        }
        if before.frames == 0 || after.frames == 0 {
            reasons.append("a run has no measured report windows")
        }
        let beforeDuration = before.durationSeconds
        let afterDuration = after.durationSeconds
        if beforeDuration == nil || afterDuration == nil {
            reasons.append("run duration was not recorded for both runs")
        } else {
            let longer = max(beforeDuration ?? 0, afterDuration ?? 0)
            if abs((beforeDuration ?? 0) - (afterDuration ?? 0)) > max(30, longer * 0.10) {
                reasons.append("run durations differ; the pair does not describe the same workload length")
            }
        }
        let beforeRaw = VXABPolicy.rawReportWindows(before)
        let afterRaw = VXABPolicy.rawReportWindows(after)
        let longerRaw = max(beforeRaw, afterRaw)
        if longerRaw > 0, abs(beforeRaw - afterRaw) > max(2, Int(Double(longerRaw) * 0.10)) {
            reasons.append("raw report-window counts differ; the pair is not repeatable evidence")
        }
        let underSampled = (beforeDuration ?? 0) < VXABPolicy.minimumRunSeconds
            || (afterDuration ?? 0) < VXABPolicy.minimumRunSeconds
            || beforeRaw < VXABPolicy.minimumFramesPerRun
            || afterRaw < VXABPolicy.minimumFramesPerRun
        if underSampled {
            reasons.append("under-sampled pair: at least one side is below the five-run protocol's 600 s / 120 raw windows")
        }
        for limitation in (before.context?.declaredLimitations ?? []).prefix(2) {
            warnings.append("Before: \(limitation)")
        }
        for limitation in (after.context?.declaredLimitations ?? []).prefix(2) {
            warnings.append("After: \(limitation)")
        }
        let beforeManifest = before.context?.manifest?.fingerprint
        let afterManifest = after.context?.manifest?.fingerprint
        if beforeManifest == nil || afterManifest == nil {
            warnings.append("A pipeline-manifest fingerprint is missing; the pair cannot prove the manifest was unchanged.")
        } else if beforeManifest != afterManifest {
            warnings.append("The pipeline manifests differ; this pair compares two prepared selections.")
        }
        if before.configurationSummary != after.configurationSummary {
            warnings.append("The configurations differ: \(before.configurationSummary) vs \(after.configurationSummary).")
        }
        if before.context?.system?.gpuUtilizationPercent == nil
            || after.context?.system?.gpuUtilizationPercent == nil {
            warnings.append("GPU utilisation is not available for both runs.")
        }
        let p50 = deltaPercent(before.p50MS, after.p50MS)
        let p95 = deltaPercent(before.p95MS, after.p95MS)
        let p99 = deltaPercent(before.p99MS, after.p99MS)
        let max = deltaPercent(before.maxMS, after.maxMS)
        let fps = deltaPercent(before.medianFPS, after.medianFPS)
        let low = deltaPercent(before.onePercentLowFPS, after.onePercentLowFPS)
        let rss = deltaPercent(before.peakResidentMB, after.peakResidentMB)
        let footprint = deltaPercent(before.peakFootprintMB, after.peakFootprintMB)
        let ttff = deltaPercent(before.timeToFirstFrameSeconds, after.timeToFirstFrameSeconds)
        let dropped: Double? = {
            guard let old = before.context?.frameSummary?.droppedPerFrameMedian,
                  let new = after.context?.frameSummary?.droppedPerFrameMedian else { return nil }
            return new - old
        }()

        let verdict: VXRunComparisonVerdict
        if !reasons.isEmpty {
            verdict = .inconclusive
        } else if let p99, p99 >= 10, (p50 ?? 0) > -2 {
            verdict = .regression
        } else if let p50, p50 >= 5 {
            verdict = .regression
        } else if let p50, p50 <= -5, (p99 ?? 0) < 10 {
            verdict = .improvement
        } else {
            verdict = .noMeasuredDifference
        }
        return VXRunComparison(beforeID: before.id, afterID: after.id,
                               titleID: before.titleID ?? after.titleID,
                               scene: beforeScene == afterScene ? beforeScene : nil,
                               cacheState: before.cacheState == after.cacheState ? before.cacheState : nil,
                               verdict: verdict, p50DeltaPercent: p50, p95DeltaPercent: p95,
                               p99DeltaPercent: p99, maxDeltaPercent: max,
                               medianFPSDeltaPercent: fps, onePercentLowFPSDeltaPercent: low,
                               peakRSSDeltaPercent: rss, peakFootprintDeltaPercent: footprint,
                               timeToFirstFrameDeltaPercent: ttff,
                               droppedDrawsPerFrameDelta: dropped,
                               beforeDurationSeconds: beforeDuration, afterDurationSeconds: afterDuration,
                               beforeRawFrameWindows: beforeRaw, afterRawFrameWindows: afterRaw,
                               beforeMeasuredFrameWindows: before.frames,
                               afterMeasuredFrameWindows: after.frames,
                               underSampled: underSampled,
                               reasons: reasons, warnings: warnings)
    }

    /// The newest checkout and newest candidate in one title's history, if both exist.
    public static func latestPair(runs: [VXABRun], titleID: String? = nil) -> VXRunComparison? {
        let scoped = titleID.map { id in runs.filter { $0.titleID == id } } ?? runs
        guard let baseline = scoped.filter(\.isBaseline).max(by: { $0.startedAt < $1.startedAt }),
              let candidate = scoped.filter(\.isCandidate).max(by: { $0.startedAt < $1.startedAt }) else {
            return nil
        }
        return compare(before: baseline, after: candidate)
    }

    private static func deltaPercent(_ before: Double?, _ after: Double?) -> Double? {
        guard let before, let after, before > 0 else { return nil }
        return (after - before) / before * 100
    }
}

/// Small field parser shared by the pipeline counters. Values remain strings until their type is
/// known; malformed or absent values become nil instead of a fabricated zero.
enum VXEvidenceLogFields {
    static func plain(_ line: String) -> String {
        line.replacingOccurrences(of: "\u{001B}\\[[0-9;]*m", with: "",
                                  options: .regularExpression)
    }

    static func fields(after marker: String, in line: String) -> [String: String] {
        guard let range = line.range(of: marker) else { return [:] }
        var values: [String: String] = [:]
        for token in line[range.upperBound...].split(whereSeparator: \.isWhitespace) {
            let parts = token.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false)
            guard parts.count == 2 else { continue }
            let key = parts[0].trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            let value = parts[1].trimmingCharacters(in: CharacterSet(charactersIn: ",;()[]{}\u{001B}"))
            guard !key.isEmpty, !value.isEmpty else { continue }
            values[key] = value
        }
        return values
    }

    static func integer(_ raw: String?) -> Int? {
        guard let raw else { return nil }
        let cleaned = raw.replacingOccurrences(of: "_", with: "")
            .replacingOccurrences(of: ",", with: "")
        if let value = Int(cleaned) { return value }
        if let value = Double(cleaned) { return Int(value.rounded()) }
        return nil
    }

    static func int64(_ raw: String?) -> Int64? {
        guard let raw else { return nil }
        return Int64(raw.replacingOccurrences(of: "_", with: ""))
    }

    static func number(_ raw: String?) -> Double? {
        guard let raw else { return nil }
        let cleaned = raw.replacingOccurrences(of: "_", with: "")
            .replacingOccurrences(of: ",", with: "")
        return Double(cleaned)
    }

    static func boolean(_ raw: String?) -> Bool? {
        guard let raw else { return nil }
        switch raw.lowercased() {
        case "true", "1", "yes": return true
        case "false", "0", "no": return false
        default: return nil
        }
    }
}
