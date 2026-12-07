import Foundation

/// The measurement-first performance layer. Every optimisation listed for Elvora has a named
/// technique here, but a technique is not evidence: the gate stays closed until a real GTA VI run
/// on the same build, stage, profile, scene and machine produces comparable samples.
public enum PerformanceLab {
    public static let minimumComparableSamples = 120
    public static let improvementThresholdPercent = 1.0

    /// Every technique named in the performance brief. The catalogue is intentionally exhaustive
    /// so a missing or silently skipped technique is a test failure, not an omission.
    public static let techniques = PerformanceTechnique.allCases
}

public enum PerformanceCategory: String, CaseIterable, Codable, Sendable {
    case mathematics
    case cpuAndJIT
    case gpu
    case frameGeneration
    case memory
    case streaming
    case measurement
}

public enum PerformanceTechnique: String, CaseIterable, Codable, Sendable {
    case amdahl
    case costModelling
    case complexity
    case workloadModelling
    case dependencyGraph
    case instructionScheduling
    case registerAllocation
    case controlFlow
    case jitCost
    case translationVersusExecution
    case adaptiveOptimisation
    case corePartitioning
    case parallelAlgorithms
    case syncOverhead
    case shaderDependencies
    case shaderInstructions
    case gpuScheduling
    case cpuToGPU
    case metalCompute
    case gpuOpticalFlow
    case motionEstimation
    case frameInterpolation
    case opticalFlow
    case motionVectors
    case temporalInterpolation
    case motionConsistency
    case sceneCut
    case framePacing
    case latency
    case memoryBudget
    case cacheEfficiency
    case allocation
    case pooling
    case duplicateData
    case diskReads
    case streamingComplexity
    case predictiveResources
    case frustumCulling
    case occlusionCulling
    case lod
    case visibilityStreaming
    case asyncLoading
    case visibilityPriority
    case cpuGpuProfiling
    case executionTime
    case memorySwap
    case shaderTranslation
    case cacheHitRate
    case benchmark
    case beforeAfter

    public var category: PerformanceCategory {
        switch self {
        case .amdahl, .costModelling, .complexity, .workloadModelling, .dependencyGraph:
            return .mathematics
        case .instructionScheduling, .registerAllocation, .controlFlow, .jitCost,
             .translationVersusExecution, .adaptiveOptimisation, .corePartitioning,
             .parallelAlgorithms, .syncOverhead:
            return .cpuAndJIT
        case .shaderDependencies, .shaderInstructions, .gpuScheduling, .cpuToGPU, .metalCompute,
             .gpuOpticalFlow, .motionEstimation, .frameInterpolation:
            return .gpu
        case .opticalFlow, .motionVectors, .temporalInterpolation, .motionConsistency,
             .sceneCut, .framePacing, .latency:
            return .frameGeneration
        case .memoryBudget, .cacheEfficiency, .allocation, .pooling, .duplicateData,
             .diskReads, .streamingComplexity, .predictiveResources:
            return .memory
        case .frustumCulling, .occlusionCulling, .lod, .visibilityStreaming, .asyncLoading,
             .visibilityPriority:
            return .streaming
        case .cpuGpuProfiling, .executionTime, .memorySwap, .shaderTranslation, .cacheHitRate,
             .benchmark, .beforeAfter:
            return .measurement
        }
    }
}

/// A categorical gate, never a performance claim. `.modelled` means a pure model exists;
/// `.needsRealRun` means the technique requires comparable real GTA VI samples.
public enum PerformanceGate: String, Codable, Sendable {
    case modelled
    case needsRealRun
    case blockedNoFramePath
}

public extension PerformanceTechnique {
    var gate: PerformanceGate {
        switch self {
        case .amdahl, .costModelling, .complexity, .workloadModelling, .dependencyGraph,
             .framePacing, .latency, .memoryBudget, .cacheEfficiency, .visibilityPriority:
            return .modelled
        case .cpuGpuProfiling, .executionTime, .memorySwap, .shaderTranslation,
             .cacheHitRate, .benchmark, .beforeAfter:
            return .needsRealRun
        default:
            // These change a running engine or renderer. Without a real frame path and a real
            // GTA VI baseline they are explicitly closed rather than presented as optimisations.
            return .blockedNoFramePath
        }
    }
}

public enum PerformanceEngine: String, Codable, CaseIterable, Sendable {
    case arcane
    case vx

    public var displayName: String {
        switch self {
        case .arcane: return "ARCANE"
        case .vx: return ConsoleEngine.vortexName
        }
    }
}

public enum PerformanceSource: String, Codable, Sendable {
    case realGTAVI
    case realOther
    case synthetic

    public var isClaimable: Bool { self == .realGTAVI }
}

/// Everything that must match before two runs can be compared. The profile is deliberately not
/// part of the fingerprint: comparing the checkout default with the VORTEX profile is the point.
public struct PerformanceFingerprint: Codable, Equatable, Sendable {
    public var engine: PerformanceEngine
    public var titleID: String
    public var gameBuild: String
    public var scene: String
    public var input: String
    public var machine: String
    public var os: String

    public init(engine: PerformanceEngine, titleID: String, gameBuild: String, scene: String,
                input: String, machine: String, os: String) {
        self.engine = engine
        self.titleID = titleID
        self.gameBuild = gameBuild
        self.scene = scene
        self.input = input
        self.machine = machine
        self.os = os
    }

    public func isComparable(to other: PerformanceFingerprint) -> Bool {
        engine == other.engine && titleID == other.titleID && gameBuild == other.gameBuild &&
            scene == other.scene && input == other.input && machine == other.machine && os == other.os
    }
}

/// Where a run came from. A self-asserted `source` is not enough for a claim: a real GTA VI run
/// must carry the capture token Elvora minted for the launch that produced it.
public struct PerformanceProvenance: Codable, Equatable, Sendable {
    public var captureID: String
    public var engine: PerformanceEngine
    public var method: String
    public var launcherVersion: String?
    public var sampleIntervalSeconds: Double
    public var frameMetricsAvailable: Bool

    public init(captureID: String, engine: PerformanceEngine, method: String,
                launcherVersion: String? = nil, sampleIntervalSeconds: Double,
                frameMetricsAvailable: Bool) {
        self.captureID = captureID
        self.engine = engine
        self.method = method
        self.launcherVersion = launcherVersion
        self.sampleIntervalSeconds = sampleIntervalSeconds
        self.frameMetricsAvailable = frameMetricsAvailable
    }
}

/// The launch ledger records the tokens Elvora minted before starting a runtime. An imported run
/// can carry any string; a comparison accepts the VORTEX host capture method only when its token is
/// in this local ledger. The ledger is evidence of a local launch, not a cryptographic signature.
public struct PerformanceLaunchLedger: Sendable {
    public struct Entry: Codable, Equatable, Sendable {
        public var captureID: String
        public var engine: PerformanceEngine
        public var startedAt: Date

        public init(captureID: String, engine: PerformanceEngine, startedAt: Date) {
            self.captureID = captureID
            self.engine = engine
            self.startedAt = startedAt
        }
    }

    public let folder: URL

    public init(folder: URL = PerformanceStore.defaultFolder) {
        self.folder = folder
    }

    private var file: URL { folder.appendingPathComponent("launches.json") }

    public func entries(fileManager: FileManager = .default) -> [Entry] {
        guard let data = try? Data(contentsOf: file) else { return [] }
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .secondsSince1970
        return (try? decoder.decode([Entry].self, from: data)) ?? []
    }

    public func contains(_ captureID: String, fileManager: FileManager = .default) -> Bool {
        !captureID.isEmpty && entries(fileManager: fileManager).contains { $0.captureID == captureID }
    }

    public func record(captureID: String, engine: PerformanceEngine, at: Date = Date(),
                       fileManager: FileManager = .default) throws {
        guard !captureID.isEmpty else { return }
        try fileManager.createDirectory(at: folder, withIntermediateDirectories: true)
        var values = entries(fileManager: fileManager)
        values.removeAll { $0.captureID == captureID }
        values.append(Entry(captureID: captureID, engine: engine, startedAt: at))
        values = Array(values.suffix(500))
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .secondsSince1970
        encoder.outputFormatting = [.sortedKeys]
        try encoder.encode(values).write(to: file, options: .atomic)
    }
}

/// One sampling interval. Frame and GPU times are in milliseconds; memory, disk and streaming are
/// in MiB; counts are per interval, not cumulative. `atSeconds` is the offset from the run's start;
/// it is what lets the comparison exclude a warm-up instead of trusting every sample equally.
public struct PerformanceSample: Codable, Equatable, Sendable {
    public var atSeconds: Double
    public var frameTimeMS: Double
    public var cpuMS: Double
    public var gpuMS: Double
    public var cpuPercent: Double
    public var residentMB: Double
    public var swapMB: Double
    public var diskReadMB: Double
    public var shaderCompileMS: Double
    public var framesDelivered: Int
    public var framesGenerated: Int
    public var framesDropped: Int
    public var sceneCuts: Int
    public var cacheHits: Int
    public var cacheMisses: Int
    public var drawCalls: Int
    public var visibleObjects: Int
    public var culledObjects: Int
    public var streamedMB: Double
    public var allocations: Int
    public var deallocations: Int
    public var poolReusePercent: Double
    public var duplicateMB: Double
    public var asyncLoads: Int
    public var asyncLoadWaitMS: Double

    public init(atSeconds: Double = 0, frameTimeMS: Double, cpuMS: Double = 0, gpuMS: Double = 0,
                cpuPercent: Double = 0,
                residentMB: Double = 0, swapMB: Double = 0, diskReadMB: Double = 0,
                shaderCompileMS: Double = 0, framesDelivered: Int = 0, framesGenerated: Int = 0,
                framesDropped: Int = 0, sceneCuts: Int = 0, cacheHits: Int = 0,
                cacheMisses: Int = 0, drawCalls: Int = 0, visibleObjects: Int = 0,
                culledObjects: Int = 0, streamedMB: Double = 0, allocations: Int = 0,
                deallocations: Int = 0, poolReusePercent: Double = 0, duplicateMB: Double = 0,
                asyncLoads: Int = 0, asyncLoadWaitMS: Double = 0) {
        self.atSeconds = atSeconds
        self.frameTimeMS = frameTimeMS
        self.cpuMS = cpuMS
        self.gpuMS = gpuMS
        self.cpuPercent = cpuPercent
        self.residentMB = residentMB
        self.swapMB = swapMB
        self.diskReadMB = diskReadMB
        self.shaderCompileMS = shaderCompileMS
        self.framesDelivered = framesDelivered
        self.framesGenerated = framesGenerated
        self.framesDropped = framesDropped
        self.sceneCuts = sceneCuts
        self.cacheHits = cacheHits
        self.cacheMisses = cacheMisses
        self.drawCalls = drawCalls
        self.visibleObjects = visibleObjects
        self.culledObjects = culledObjects
        self.streamedMB = streamedMB
        self.allocations = allocations
        self.deallocations = deallocations
        self.poolReusePercent = poolReusePercent
        self.duplicateMB = duplicateMB
        self.asyncLoads = asyncLoads
        self.asyncLoadWaitMS = asyncLoadWaitMS
    }
}

public struct PerformanceRun: Codable, Equatable, Sendable, Identifiable {
    public let schemaVersion: Int
    public var id: UUID
    public var fingerprint: PerformanceFingerprint
    public var profile: String
    public var source: PerformanceSource
    public var startedAt: Date
    public var warmupSeconds: Double
    public var samples: [PerformanceSample]
    public var notes: String
    public var provenance: PerformanceProvenance?

    public init(schemaVersion: Int = 1, id: UUID = UUID(), fingerprint: PerformanceFingerprint, profile: String,
                source: PerformanceSource, startedAt: Date = Date(), warmupSeconds: Double = 0,
                samples: [PerformanceSample], notes: String = "",
                provenance: PerformanceProvenance? = nil) {
        self.schemaVersion = schemaVersion
        self.id = id
        self.fingerprint = fingerprint
        self.profile = profile
        self.source = source
        self.startedAt = startedAt
        self.warmupSeconds = warmupSeconds
        self.samples = samples
        self.notes = notes
        self.provenance = provenance
    }

    /// The samples the comparison is allowed to use. A run's first samples are warm-up and are
    /// not evidence; samples without an offset are treated as already past it.
    public var effectiveSamples: [PerformanceSample] {
        guard warmupSeconds > 0 else { return samples }
        return samples.filter { $0.atSeconds >= warmupSeconds }
    }

    public var summary: PerformanceSummary? { PerformanceSummary(samples: effectiveSamples) }
}

/// A capture owned by Elvora: the launch token, the sampler method and every sample are kept
/// together. A partial host capture is valid evidence of CPU/memory work, but
/// `frameMetricsAvailable == false` keeps it out of an FPS claim.
public struct PerformanceCapture: Sendable {
    public let fingerprint: PerformanceFingerprint
    public let profile: String
    public let source: PerformanceSource
    public let provenance: PerformanceProvenance
    public let startedAt: Date
    public private(set) var samples: [PerformanceSample]

    public init(fingerprint: PerformanceFingerprint, profile: String, source: PerformanceSource,
                provenance: PerformanceProvenance, startedAt: Date = Date(),
                samples: [PerformanceSample] = []) {
        self.fingerprint = fingerprint
        self.profile = profile
        self.source = source
        self.provenance = provenance
        self.startedAt = startedAt
        self.samples = samples
    }

    public mutating func record(atSeconds: Double, cpuPercent: Double, residentMB: Double,
                                swapMB: Double = 0) {
        samples.append(PerformanceSample(atSeconds: max(0, atSeconds), frameTimeMS: 0,
                                         cpuPercent: max(0, cpuPercent), residentMB: max(0, residentMB),
                                         swapMB: max(0, swapMB)))
    }

    public func makeRun(warmupSeconds: Double = 0, notes: String) -> PerformanceRun {
        PerformanceRun(fingerprint: fingerprint, profile: profile, source: source,
                       startedAt: startedAt, warmupSeconds: max(0, warmupSeconds), samples: samples,
                       notes: notes, provenance: provenance)
    }
}

public struct PerformanceSummary: Equatable, Sendable {
    public let sampleCount: Int
    public let meanFrameMS: Double
    public let p50FrameMS: Double
    public let p95FrameMS: Double
    public let p99FrameMS: Double
    public let meanFPS: Double
    public let onePercentLowFPS: Double
    public let meanCPUPercent: Double
    public let meanGPUPMS: Double
    public let peakResidentMB: Double
    public let peakSwapMB: Double
    public let cacheHitRate: Double
    public let generatedFrameRatio: Double
    public let sceneCuts: Int
    public let meanAllocations: Double
    public let meanPoolReusePercent: Double
    public let peakDuplicateMB: Double
    public let meanAsyncLoadWaitMS: Double

    public init?(samples: [PerformanceSample]) {
        guard !samples.isEmpty else { return nil }
        let frames = samples.map(\.frameTimeMS).filter { $0 > 0 }.sorted()
        guard !frames.isEmpty else { return nil }
        sampleCount = samples.count
        p50FrameMS = Self.percentile(frames, 0.50)
        p95FrameMS = Self.percentile(frames, 0.95)
        p99FrameMS = Self.percentile(frames, 0.99)
        meanFrameMS = frames.reduce(0, +) / Double(frames.count)
        meanFPS = 1_000 / meanFrameMS
        let slowCount = max(1, frames.count / 100)
        onePercentLowFPS = 1_000 / (frames.suffix(slowCount).reduce(0, +) / Double(slowCount))
        meanCPUPercent = samples.map(\.cpuPercent).reduce(0, +) / Double(samples.count)
        meanGPUPMS = samples.map(\.gpuMS).reduce(0, +) / Double(samples.count)
        peakResidentMB = samples.map(\.residentMB).max() ?? 0
        peakSwapMB = samples.map(\.swapMB).max() ?? 0
        let hits = samples.map(\.cacheHits).reduce(0, +)
        let misses = samples.map(\.cacheMisses).reduce(0, +)
        cacheHitRate = hits + misses == 0 ? 0 : Double(hits) / Double(hits + misses)
        let delivered = samples.map(\.framesDelivered).reduce(0, +)
        let generated = samples.map(\.framesGenerated).reduce(0, +)
        generatedFrameRatio = delivered == 0 ? 0 : Double(generated) / Double(delivered)
        sceneCuts = samples.map(\.sceneCuts).reduce(0, +)
        meanAllocations = samples.map { Double($0.allocations) }.reduce(0, +) / Double(samples.count)
        meanPoolReusePercent = samples.map(\.poolReusePercent).reduce(0, +) / Double(samples.count)
        peakDuplicateMB = samples.map(\.duplicateMB).max() ?? 0
        meanAsyncLoadWaitMS = samples.map(\.asyncLoadWaitMS).reduce(0, +) / Double(samples.count)
    }

    public static func percentile(_ sorted: [Double], _ fraction: Double) -> Double {
        guard !sorted.isEmpty else { return 0 }
        let position = min(sorted.count - 1, max(0, Int((Double(sorted.count - 1) * fraction).rounded())))
        return sorted[position]
    }
}

public enum PerformanceVerdict: String, Codable, Sendable {
    case improvement
    case regression
    case inconclusive
}

public struct PerformanceComparison: Equatable, Sendable {
    public var before: PerformanceSummary
    public var after: PerformanceSummary
    public var beforeRuns: Int
    public var afterRuns: Int
    public var frameTimeDeltaPercent: Double
    public var fpsDeltaPercent: Double
    public var verdict: PerformanceVerdict
    public var reasons: [String]

    public var isClaimable: Bool { verdict != .inconclusive && reasons.isEmpty }
}

public extension PerformanceLab {
    static let minimumComparableRuns = 3

    /// Compares two already-recorded series. One run on either side is not evidence: the caller
    /// must supply at least three runs per profile, all real GTA VI data, with a warm-up excluded.
    /// It refuses a verdict for synthetic data, a different scene/build/machine, a mixed profile,
    /// too few runs, or too few samples. A lower frame time alone is not enough.
    static func compare(before: [PerformanceRun], after: [PerformanceRun],
                        minimumSamples: Int = minimumComparableSamples,
                        minimumRuns: Int = minimumComparableRuns) -> PerformanceComparison? {
        guard !before.isEmpty, !after.isEmpty else { return nil }
        let beforeSamples = before.flatMap(\.effectiveSamples)
        let afterSamples = after.flatMap(\.effectiveSamples)
        guard let beforeSummary = PerformanceSummary(samples: beforeSamples),
              let afterSummary = PerformanceSummary(samples: afterSamples) else { return nil }
        var reasons: [String] = []
        if before.count < minimumRuns || after.count < minimumRuns {
            reasons.append("fewer than \(minimumRuns) runs per profile")
        }
        if Set(before.map(\.profile)).count != 1 || Set(after.map(\.profile)).count != 1 {
            reasons.append("mixed profiles in one side")
        }
        guard let beforeReference = before.first, let afterReference = after.first else { return nil }
        if !before.allSatisfy({ $0.fingerprint.isComparable(to: beforeReference.fingerprint) }) ||
            !after.allSatisfy({ $0.fingerprint.isComparable(to: afterReference.fingerprint) }) ||
            !beforeReference.fingerprint.isComparable(to: afterReference.fingerprint) {
            reasons.append("fingerprint differs")
        }
        if before.contains(where: { $0.source != .realGTAVI }) ||
            after.contains(where: { $0.source != .realGTAVI }) {
            reasons.append("not a real GTA VI run")
        }
        if before.contains(where: { $0.source == .realGTAVI && $0.provenance == nil }) ||
            after.contains(where: { $0.source == .realGTAVI && $0.provenance == nil }) {
            reasons.append("missing Elvora capture provenance")
        }
        if before.contains(where: { $0.provenance?.frameMetricsAvailable == false }) ||
            after.contains(where: { $0.provenance?.frameMetricsAvailable == false }) {
            reasons.append("capture has no frame metrics")
        }
        let ledger = PerformanceLaunchLedger()
        if before.contains(where: { run in
            run.provenance?.method == "vx-process-tree-ps" && !ledger.contains(run.provenance?.captureID ?? "")
        }) || after.contains(where: { run in
            run.provenance?.method == "vx-process-tree-ps" && !ledger.contains(run.provenance?.captureID ?? "")
        }) {
            reasons.append("unverified Elvora capture token")
        }
        if before.contains(where: { $0.effectiveSamples.count < minimumSamples }) ||
            after.contains(where: { $0.effectiveSamples.count < minimumSamples }) {
            reasons.append("a run has fewer than \(minimumSamples) samples after warm-up")
        }
        if beforeReference.profile == afterReference.profile {
            reasons.append("same profile on both sides")
        }
        let frameDelta = beforeSummary.p50FrameMS == 0 ? 0
            : (afterSummary.p50FrameMS - beforeSummary.p50FrameMS) / beforeSummary.p50FrameMS * 100
        let fpsDelta = beforeSummary.meanFPS == 0 ? 0
            : (afterSummary.meanFPS - beforeSummary.meanFPS) / beforeSummary.meanFPS * 100
        let verdict: PerformanceVerdict
        if !reasons.isEmpty {
            verdict = .inconclusive
        } else if frameDelta <= -improvementThresholdPercent {
            verdict = .improvement
        } else if frameDelta >= improvementThresholdPercent {
            verdict = .regression
        } else {
            verdict = .inconclusive
        }
        return PerformanceComparison(before: beforeSummary, after: afterSummary,
                                     beforeRuns: before.count, afterRuns: after.count,
                                     frameTimeDeltaPercent: frameDelta, fpsDeltaPercent: fpsDelta,
                                     verdict: verdict, reasons: reasons)
    }

    /// A single-run convenience used by fixtures. It still requires three comparable runs by
    /// default, so it cannot turn one sample set into a claim by accident.
    static func compare(before: PerformanceRun, after: PerformanceRun,
                        minimumSamples: Int = minimumComparableSamples,
                        minimumRuns: Int = minimumComparableRuns) -> PerformanceComparison? {
        compare(before: [before], after: [after], minimumSamples: minimumSamples,
                minimumRuns: minimumRuns)
    }
}

/// A tiny, versioned JSON store in Application Support. It never writes into a game dump or an
/// `.Elvora` store.
public struct PerformanceStore: Sendable {
    public let folder: URL

    public init(folder: URL = PerformanceStore.defaultFolder) {
        self.folder = folder
    }

    public static var defaultFolder: URL {
        FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("Elvora/Performance", isDirectory: true)
    }

    public func save(_ run: PerformanceRun, fileManager: FileManager = .default) throws {
        try fileManager.createDirectory(at: folder, withIntermediateDirectories: true)
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .secondsSince1970
        encoder.outputFormatting = [.sortedKeys, .prettyPrinted]
        let data = try encoder.encode(run)
        try data.write(to: folder.appendingPathComponent("run-\(run.id.uuidString).json"), options: .atomic)
    }

    public func load(fileManager: FileManager = .default) throws -> [PerformanceRun] {
        guard fileManager.fileExists(atPath: folder.path) else { return [] }
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .secondsSince1970
        return try fileManager.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil)
            .filter { $0.pathExtension == "json" }
            .compactMap { url in
                guard let data = try? Data(contentsOf: url) else { return nil }
                return try? decoder.decode(PerformanceRun.self, from: data)
            }
            .sorted { $0.startedAt < $1.startedAt }
    }

    /// Adds a run recorded by an external sampler. The file must be a `PerformanceRun` JSON
    /// document using the same schema; it is copied into the store, never read again afterwards.
    /// A dashboard or game can produce this file, but a comparison claim needs
    /// `source == .realGTAVI` and a non-partial provenance record.
    @discardableResult
    public func importRun(from file: URL, fileManager: FileManager = .default) throws -> PerformanceRun {
        let data = try Data(contentsOf: file)
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .secondsSince1970
        let run = try decoder.decode(PerformanceRun.self, from: data)
        guard run.schemaVersion == 1, !run.samples.isEmpty else {
            throw CocoaError(.fileReadCorruptFile, userInfo: [NSFilePathErrorKey: file.path])
        }
        try save(run, fileManager: fileManager)
        return run
    }
}

/// Amdahl's Law with explicit clamping, so a hand-entered fraction cannot produce a negative or
/// infinite speedup. `serialFraction` is the part that cannot be parallelised.
public struct AmdahlModel: Equatable, Sendable {
    public var serialFraction: Double

    public init(serialFraction: Double) {
        self.serialFraction = min(1, max(0, serialFraction))
    }

    public var maximumSpeedup: Double {
        serialFraction >= 1 ? 1 : 1 / serialFraction
    }

    public func speedup(parallelWidth: Double) -> Double {
        guard parallelWidth > 0 else { return 1 }
        return 1 / (serialFraction + (1 - serialFraction) / parallelWidth)
    }
}

/// Translation-versus-execution cost. A JIT or shader translation is only justified when its
/// one-time cost is repaid by the measured per-run saving.
public struct CostModel: Equatable, Sendable {
    public var baselineMS: Double
    public var optimisedMS: Double
    public var oneTimeCostMS: Double

    public init(baselineMS: Double, optimisedMS: Double, oneTimeCostMS: Double) {
        self.baselineMS = max(0, baselineMS)
        self.optimisedMS = max(0, optimisedMS)
        self.oneTimeCostMS = max(0, oneTimeCostMS)
    }

    public var perRunSavingMS: Double { max(0, baselineMS - optimisedMS) }
    public var breakEvenRuns: Double? {
        guard perRunSavingMS > 0 else { return nil }
        return oneTimeCostMS / perRunSavingMS
    }

    public func netSavingMS(runs: Double) -> Double {
        perRunSavingMS * max(0, runs) - oneTimeCostMS
    }
}

/// A deliberately small complexity check. It does not guess an engine algorithm: the caller
/// supplies the measured operation count and the growth class, and the model reports whether a
/// larger scene makes the work untenable.
public struct ComplexityModel: Equatable, Sendable {
    public enum Growth: String, CaseIterable, Codable, Sendable {
        case constant, logarithmic, linear, linearithmic, quadratic, cubic
    }

    public var baseOperations: Double
    public var growth: Growth

    public init(baseOperations: Double, growth: Growth) {
        self.baseOperations = max(0, baseOperations)
        self.growth = growth
    }

    public func operations(at size: Double) -> Double {
        let n = max(0, size)
        switch growth {
        case .constant: return baseOperations
        case .logarithmic: return baseOperations * log2(max(2, n))
        case .linear: return baseOperations * n
        case .linearithmic: return baseOperations * n * log2(max(2, n))
        case .quadratic: return baseOperations * n * n
        case .cubic: return baseOperations * n * n * n
        }
    }

    /// A ratio above 1 is more work; below 1 is less. The caller must still verify the model
    /// against real samples before treating it as an optimisation.
    public func workRatio(from oldSize: Double, to newSize: Double) -> Double {
        let old = operations(at: oldSize)
        guard old > 0 else { return newSize > oldSize ? .infinity : 1 }
        return operations(at: newSize) / old
    }
}

/// A CPU/GPU/memory/streaming workload budget. `overlapUpperBoundMS` is the best case when CPU and
/// GPU work overlap completely; it is a bound, not a prediction of a frame.
public struct WorkloadModel: Equatable, Sendable {
    public var cpuMS: Double
    public var gpuMS: Double
    public var memoryMB: Double
    public var streamingMB: Double

    public init(cpuMS: Double, gpuMS: Double, memoryMB: Double = 0, streamingMB: Double = 0) {
        self.cpuMS = max(0, cpuMS)
        self.gpuMS = max(0, gpuMS)
        self.memoryMB = max(0, memoryMB)
        self.streamingMB = max(0, streamingMB)
    }

    public var serialMS: Double { cpuMS + gpuMS }
    public var overlapUpperBoundMS: Double { max(cpuMS, gpuMS) }
    public var limiter: String { cpuMS >= gpuMS ? "CPU" : "GPU" }

    public func fits(availableMB: Double) -> Bool { memoryMB <= max(0, availableMB) }
}

/// A dependency graph of independent work. Costs are arbitrary consistent units (ms, cycles,
/// instructions), so the same analysis can be used for CPU, shader and streaming graphs.
public struct DependencyGraph: Sendable, Equatable {
    public struct Node: Sendable, Equatable {
        public var id: String
        public var cost: Double
        public init(id: String, cost: Double) {
            self.id = id
            self.cost = max(0, cost)
        }
    }

    public struct CriticalPath: Sendable, Equatable {
        public var nodes: [String]
        public var cost: Double
    }

    public var nodes: [Node]
    /// Node id to the nodes it waits for (its prerequisites).
    public var prerequisites: [String: Set<String>]

    public init(nodes: [Node], prerequisites: [String: Set<String>] = [:]) {
        self.nodes = nodes
        self.prerequisites = prerequisites
    }

    public func topologicalOrder() throws -> [String] {
        var state: [String: Int] = [:]
        var result: [String] = []
        func visit(_ id: String) throws {
            if state[id] == 1 { throw GraphError.cycle(id) }
            if state[id] == 2 { return }
            state[id] = 1
            for dependency in prerequisites[id, default: []] { try visit(dependency) }
            state[id] = 2
            result.append(id)
        }
        for node in nodes { try visit(node.id) }
        return result
    }

    public func criticalPath() throws -> CriticalPath {
        let order = try topologicalOrder()
        let costs = Dictionary(uniqueKeysWithValues: nodes.map { ($0.id, $0.cost) })
        var best: [String: Double] = [:]
        var next: [String: String] = [:]
        for id in order {
            let dependencies = prerequisites[id, default: []]
            let predecessor = dependencies.max { (best[$0] ?? 0) < (best[$1] ?? 0) }
            best[id] = (predecessor.flatMap { best[$0] } ?? 0) + (costs[id] ?? 0)
            next[id] = predecessor
        }
        guard let end = best.max(by: { $0.value < $1.value })?.key else {
            return CriticalPath(nodes: [], cost: 0)
        }
        var path: [String] = []
        var cursor: String? = end
        while let id = cursor {
            path.append(id)
            cursor = next[id]
        }
        return CriticalPath(nodes: path.reversed(), cost: best[end] ?? 0)
    }

    /// The largest number of nodes that can run at once once prerequisites are satisfied.
    public func maximumReadyWidth() throws -> Int {
        let order = try topologicalOrder()
        var depth: [String: Int] = [:]
        for id in order {
            depth[id] = (prerequisites[id, default: []].map { depth[$0] ?? 0 }.max() ?? -1) + 1
        }
        let levels = Dictionary(grouping: depth.values, by: { $0 }).mapValues(\.count)
        return levels.values.max() ?? 0
    }

    public enum GraphError: Error, Equatable {
        case cycle(String)
    }
}

/// Frame pacing and latency from measured intervals. A frame-generation pass is only useful when
/// its added latency and jitter are bounded; this model makes both explicit.
public struct FramePacingModel: Equatable, Sendable {
    public var intervalsMS: [Double]

    public init(intervalsMS: [Double]) {
        self.intervalsMS = intervalsMS.filter { $0 > 0 }
    }

    public var meanMS: Double {
        intervalsMS.isEmpty ? 0 : intervalsMS.reduce(0, +) / Double(intervalsMS.count)
    }

    public var p99MS: Double {
        PerformanceSummary.percentile(intervalsMS.sorted(), 0.99)
    }

    public var jitterMS: Double {
        guard intervalsMS.count > 1 else { return 0 }
        let mean = meanMS
        let variance = intervalsMS.map { ($0 - mean) * ($0 - mean) }.reduce(0, +) / Double(intervalsMS.count - 1)
        return variance.squareRoot()
    }

    /// Two frames of pipeline latency is a conservative presentation estimate, not a measurement
    /// of a particular game's input path.
    public var estimatedLatencyMS: Double { meanMS * 2 }

    public var isStable: Bool { meanMS > 0 && p99MS <= meanMS * 1.5 }
}

public struct MemoryBudgetModel: Equatable, Sendable {
    public var physicalMB: Double
    public var reservedMB: Double
    public var gpuBudgetMB: Double

    public init(physicalMB: Double, reservedMB: Double, gpuBudgetMB: Double) {
        self.physicalMB = max(0, physicalMB)
        self.reservedMB = max(0, reservedMB)
        self.gpuBudgetMB = max(0, gpuBudgetMB)
    }

    public var availableForWorkingSetMB: Double {
        max(0, physicalMB - reservedMB - gpuBudgetMB)
    }

    public func fits(workingSetMB: Double) -> Bool {
        workingSetMB <= availableForWorkingSetMB
    }
}

public struct CacheModel: Equatable, Sendable {
    public var hits: Int
    public var misses: Int

    public init(hits: Int, misses: Int) {
        self.hits = max(0, hits)
        self.misses = max(0, misses)
    }

    public var hitRate: Double {
        hits + misses == 0 ? 0 : Double(hits) / Double(hits + misses)
    }

    /// Effective latency from a measured hit and miss cost.
    public func effectiveLatencyMS(hitMS: Double, missMS: Double) -> Double {
        hitRate * hitMS + (1 - hitRate) * missMS
    }
}

public struct VisibilityModel: Sendable {
    /// A bounded streaming priority: visible and near, with a larger screen footprint, wins.
    public static func priority(visible: Bool, distance: Double, screenArea: Double,
                                maximumDistance: Double) -> Double {
        guard visible, distance >= 0, maximumDistance > 0 else { return 0 }
        let proximity = max(0, 1 - distance / maximumDistance)
        return max(0, screenArea) * proximity
    }

    public static func shouldStream(visible: Bool, distance: Double, screenArea: Double,
                                    maximumDistance: Double, budget: Double) -> Bool {
        priority(visible: visible, distance: distance, screenArea: screenArea,
                 maximumDistance: maximumDistance) >= max(0, budget)
    }
}
