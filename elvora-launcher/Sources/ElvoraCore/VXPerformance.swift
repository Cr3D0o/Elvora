import Foundation

// The measured, low-memory side of VORTEX. Everything here is either a switch documented by the
// runtime, a volume check, or a policy over the frame lines the runtime itself printed. Nothing
// predicts a frame rate: a run is evidence, and a change is kept only when two sides of an
// interleaved comparison disagree by more than the noise.

// MARK: - Switches

/// The extra switches the launcher applies for a small Mac. Every field is a documented VIctory
/// variable; a nil field is left unset, so the checkout's own profile stays the base. Values the
/// caller already put in the environment win, because `VXPlay` applies these with `setIfUnset`.
public struct VXTuning: Codable, Equatable, Sendable {
    /// `VICTORY_TEXTURE_HEAP_MB`: 16, 32 or 64. Smaller heaps empty whole sooner.
    public var textureHeapMB: Int?
    /// `VICTORY_TEXTURE_HEAP_SPARE`: 0, 1 or 2 empty heaps kept for the next textures.
    public var textureHeapSpare: Int?
    /// `VICTORY_IDLE_RELEASE_S`: seconds before an unused host copy is given up.
    public var idleReleaseSeconds: Int?
    /// `VICTORY_SHADER_ARENA_420MIB`: the 420 MiB shader-context arena instead of 900 MiB.
    public var shaderArena420MiB: Bool
    /// `VICTORY_WRITTEN_CACHE`: keep the table-UAV write analysis beside each translation.
    public var writtenCache: Bool
    /// `VICTORY_PIPELINE_AHEAD`: a pipeline starts when the title sets it, not at its first draw.
    public var pipelineAhead: Bool
    /// `VICTORY_RENDER_SCALE`: 0.5 to 1.0; nil leaves the title's own 2/3.
    public var renderScale: Double?
    /// `VICTORY_LEAVE_OUT`: the measured low-detail draw set. GTA VI's normal optimised launch
    /// forces it; other titles opt in through the persisted toggle or `VX_LOW_DETAIL=1`.
    public var lowDetail: Bool
    /// `VICTORY_RAM_LOW` / `VICTORY_RAM_FREE`, only after the pressure watchdog saw pressure.
    public var ramLow: Double?
    public var ramFree: Double?
    /// The one measured lever this tuning represents, when it came from the single-lever
    /// experiment. Nil means the ordinary bundle or the untouched checkout.
    public var lever: VXMemoryLever?

    public init(textureHeapMB: Int? = nil, textureHeapSpare: Int? = nil, idleReleaseSeconds: Int? = nil,
                shaderArena420MiB: Bool = false, writtenCache: Bool = false, pipelineAhead: Bool = false,
                renderScale: Double? = nil, lowDetail: Bool = false,
                ramLow: Double? = nil, ramFree: Double? = nil, lever: VXMemoryLever? = nil) {
        self.textureHeapMB = textureHeapMB
        self.textureHeapSpare = textureHeapSpare
        self.idleReleaseSeconds = idleReleaseSeconds
        self.shaderArena420MiB = shaderArena420MiB
        self.writtenCache = writtenCache
        self.pipelineAhead = pipelineAhead
        self.renderScale = renderScale
        self.lowDetail = lowDetail
        self.ramLow = ramLow
        self.ramFree = ramFree
        self.lever = lever
    }

    /// Nothing beyond the checkout's own profile.
    public static let baseline = VXTuning()

    /// The 8 GB ladder: 16 MB heaps with no empty spare, unused host copies given up after 30 s,
    /// the 420 MiB shader arena and the warm pipeline cache. Those are the documented levers that
    /// lower resident memory or repeat work; the render scale and pipeline-ahead experiment stay
    /// off until the user asks for them. GTA VI's normal optimised launch forces the low-detail set on.
    ///
    /// Macs above 8 GB keep their measured sets unchanged: only an explicit governor scale, a
    /// pressure threshold or a low-detail opt-in is added there.
    ///
    /// Pipeline-ahead was measured on the reachable GTA VI menu/loading scene with a warm host
    /// library: both sides held p50 33.10 ms, p95/max 33.30 ms, and the title made no pipeline-set
    /// calls for the ahead queue to admit (`admitted=0`). It is therefore opt-in, never part of
    /// the default bundle, until a gameplay A/B shows a first-use stall reduction.
    public static func automatic(memoryGB: Int, state: VXTuningState = .none,
                                 lowDetail: Bool = false, lever: VXMemoryLever? = nil) -> VXTuning {
        // A lever experiment is opt-in. It applies exactly one candidate over the same base CPU
        // switches, so a measured difference can be attributed. The Rust VORTEX policy owns
        // the bundle, the lever overrides and the 8 GB ladder.
        do {
            let result = try RustBackend.jsonCommand("vx-tuning-automatic", payload: [
                "memoryGB": memoryGB,
                "state": statePayload(state),
                "lowDetail": lowDetail,
                "lever": lever?.rawValue ?? NSNull(),
            ])
            return try RustBackend.decodeJSON(VXTuning.self, from: result)
        } catch {
            return VXTuning()
        }
    }

    private static func statePayload(_ state: VXTuningState) -> [String: Any] {
        var payload: [String: Any] = [
            "lowDetail": state.lowDetail,
            "ceilingProbe": state.ceilingProbe,
            "pipelineAheadEnabled": state.pipelineAheadEnabled,
            "warmupFrames": state.warmupFrames,
        ]
        if let gpuBudgetMB = state.gpuBudgetMB { payload["gpuBudgetMB"] = gpuBudgetMB }
        if let renderScale = state.renderScale { payload["renderScale"] = renderScale }
        if let mode = state.mode { payload["mode"] = mode }
        if let selectedLever = state.selectedLever { payload["selectedLever"] = selectedLever.rawValue }
        if let ramLow = state.ramLow { payload["ramLow"] = ramLow }
        if let ramFree = state.ramFree { payload["ramFree"] = ramFree }
        return payload
    }

    /// The runtime's own low-detail draw set, measured on an M5 Air: 4,815 to 2,652 draws a frame
    /// for no frame-time gain there. It is an experiment offered to the user, never a default.
    public static let lowDetailDraws = "CascadeShadows,HairStrand,VisHair"

    /// Only the switches that are set, so a nil field cannot silently override the checkout.
    /// The Rust VORTEX backend owns the switch mapping and number formatting.
    public var environment: [String: String] {
        do {
            let tuning = try RustBackend.jsonObject(self)
            let result = try RustBackend.jsonCommand("vx-tuning-environment", payload: ["tuning": tuning])
            guard let object = result as? [String: Any] else { return [:] }
            return object.compactMapValues { $0 as? String }
        } catch {
            return [:]
        }
    }

    /// A short line for the performance panel, empty when every field is at its default.
    public var summary: String {
        var parts: [String] = []
        if let textureHeapMB { parts.append("\(textureHeapMB) MB texture heaps") }
        if let textureHeapSpare { parts.append(textureHeapSpare == 0 ? "no empty heap spare" : "\(textureHeapSpare) empty heaps kept") }
        if let idleReleaseSeconds { parts.append("\(idleReleaseSeconds) s idle release") }
        if shaderArena420MiB { parts.append("420 MiB shader arena") }
        if writtenCache { parts.append("written-pipeline cache") }
        if pipelineAhead { parts.append("pipelines start when set") }
        if lowDetail { parts.append("low-detail draws") }
        if let renderScale { parts.append("render scale \(Self.scaleText(renderScale))") }
        if let ramLow, let ramFree { parts.append("RAM thresholds \(Self.shareText(ramLow))/\(Self.shareText(ramFree))") }
        if let lever { parts.append("single lever: \(lever.title)") }
        return parts.joined(separator: " · ")
    }

    /// `0.5` and `0.667`, never a comma-decimal string.
    public static func scaleText(_ scale: Double) -> String {
        let rounded = (scale * 1_000).rounded() / 1_000
        if rounded == rounded.rounded() { return String(Int(rounded)) + ".0" }
        return String(format: "%.3f", rounded).replacingOccurrences(of: "0+$", with: "", options: .regularExpression)
            .replacingOccurrences(of: "\\.$", with: "", options: .regularExpression)
    }

    private static func shareText(_ share: Double) -> String {
        let rounded = (share * 1_000).rounded() / 1_000
        if rounded == rounded.rounded() { return String(Int(rounded)) + ".0" }
        return String(format: "%.3f", rounded).replacingOccurrences(of: "0+$", with: "", options: .regularExpression)
            .replacingOccurrences(of: "\\.$", with: "", options: .regularExpression)
    }
}

// MARK: - Pipeline ahead

/// Whether the runtime's in-run pipeline-ahead work may be used for this identity.
///
/// It is a controlled feature, not a free switch: the candidate side must have a recorded
/// manifest, a completed warm for that exact manifest, and a non-empty host pipeline library.
/// Only then does the launcher add the queue bound and the pause-file control the runtime reads.
public struct VXPipelineAheadDecision: Equatable, Sendable {
    public enum Status: String, Equatable, Sendable {
        case enabled
        case disabled
        case notRequested
        case notApplicable
    }

    public let status: Status
    public let reason: String
    public let queueLimit: Int
    public let pauseFile: URL?
    /// The extra environment values this decision applies. Empty when it is not enabled.
    public let environment: [String: String]

    public init(status: Status, reason: String, queueLimit: Int = VXPipelineAheadPolicy.queueLimit,
                pauseFile: URL? = nil, environment: [String: String] = [:]) {
        self.status = status
        self.reason = reason
        self.queueLimit = queueLimit
        self.pauseFile = pauseFile
        self.environment = environment
    }

    public var enabled: Bool { status == .enabled }

    public var summary: String {
        switch status {
        case .enabled:
            return "Pipeline ahead enabled: at most \(queueLimit) queued, pause file \(pauseFile?.lastPathComponent ?? "none")."
        case .disabled:
            return "Pipeline ahead disabled: \(reason)."
        case .notRequested:
            return "Pipeline ahead not requested."
        case .notApplicable:
            return "Pipeline ahead not applied: \(reason)."
        }
    }

    public static func notRequested() -> VXPipelineAheadDecision {
        VXPipelineAheadDecision(status: .notRequested, reason: "the launch did not ask for it")
    }

    public static func notApplicable(_ reason: String) -> VXPipelineAheadDecision {
        VXPipelineAheadDecision(status: .notApplicable, reason: reason)
    }

    public static func disabled(_ reason: String) -> VXPipelineAheadDecision {
        VXPipelineAheadDecision(status: .disabled, reason: reason)
    }
}

/// The launcher-side gate and the small control surface for the runtime's pipeline-ahead work.
/// The runtime remains the only compiler; this policy only decides whether to ask for it and
/// leaves a zero-byte pause file in the identity cache for the pressure watchdog.
public enum VXPipelineAheadPolicy {
    public static let queueLimit = 2_048
    public static let pauseFileName = "pipeline-ahead.pause"

    /// Refuses unless every input is positive evidence for this exact identity and mode.
    /// `libraryMapped` comes from the runtime's own log; nil means no such line is available.
    public static func decide(requested: Bool,
                              cacheApplied: Bool,
                              manifest: VXManifest?,
                              warm: VXWarmResult?,
                              cacheReport: VXCacheReport,
                              mode: String,
                              cacheURL: URL? = nil,
                              libraryMapped: Bool? = nil) -> VXPipelineAheadDecision {
        do {
            var payload: [String: Any] = [
                "requested": requested,
                "cacheApplied": cacheApplied,
                "mode": mode,
                "cacheReport": [
                    "prebuildPartial": cacheReport.prebuildPartial,
                    "prebuilt": cacheReport.prebuilt,
                    "libraryBytes": cacheReport.libraryBytes,
                ] as [String: Any],
            ]
            payload["manifest"] = try manifest.map { try RustBackend.jsonObject($0) } ?? NSNull()
            payload["warm"] = try warm.map { try RustBackend.jsonObject($0) } ?? NSNull()
            if let cacheURL { payload["cacheURL"] = cacheURL.path }
            if let libraryMapped { payload["libraryMapped"] = libraryMapped }
            if let mapped = cacheReport.libraryMapped {
                var report = payload["cacheReport"] as? [String: Any] ?? [:]
                report["libraryMapped"] = mapped
                payload["cacheReport"] = report
            }
            let result = try RustBackend.jsonCommand("vx-pipeline-ahead-decide", payload: payload)
            guard let object = result as? [String: Any],
                  let rawStatus = object["status"] as? String,
                  let status = VXPipelineAheadDecision.Status(rawValue: rawStatus),
                  let reason = object["reason"] as? String else {
                return VXPipelineAheadDecision(status: .disabled,
                                               reason: "the Rust VORTEX backend returned an invalid decision")
            }
            let limit = (object["queueLimit"] as? NSNumber)?.intValue ?? queueLimit
            let pause = (object["pauseFile"] as? String).map { URL(fileURLWithPath: $0) }
            let environment = (object["environment"] as? [String: Any] ?? [:]).compactMapValues { $0 as? String }
            return VXPipelineAheadDecision(status: status, reason: reason, queueLimit: limit,
                                           pauseFile: pause, environment: environment)
        } catch {
            return VXPipelineAheadDecision(status: .disabled,
                                           reason: "the Rust VORTEX backend could not decide pipeline-ahead")
        }
    }

    /// The control file the runtime checks. It lives inside this identity's app-owned cache and
    /// is never created in a game dump, a save or the Wine prefix.
    public static func pauseFile(in cacheURL: URL) -> URL {
        cacheURL.standardizedFileURL.appendingPathComponent(pauseFileName, isDirectory: false)
    }

    /// A Windows path under Wine's `Z:` drive. The runtime compares the path's existence only.
    public static func windowsPath(_ url: URL) -> String {
        "Z:" + url.standardizedFileURL.path.replacingOccurrences(of: "/", with: "\\")
    }

    public static func isPaused(cacheURL: URL, fileManager: FileManager = .default) -> Bool {
        fileManager.fileExists(atPath: pauseFile(in: cacheURL).path)
    }

    /// Creates or removes the zero-byte pause marker. Creation is atomic via the file write's
    /// temporary-file rename, and the path is fixed under `cacheURL`.
    public static func setPaused(_ paused: Bool, cacheURL: URL,
                                 fileManager: FileManager = .default) throws {
        let cache = cacheURL.standardizedFileURL
        let file = pauseFile(in: cache)
        let cachePath = cache.path.hasSuffix("/") ? cache.path : cache.path + "/"
        guard file.standardizedFileURL.path.hasPrefix(cachePath) else {
            throw CocoaError(.fileWriteInvalidFileName)
        }
        if paused {
            try fileManager.createDirectory(at: cache, withIntermediateDirectories: true)
            try Data().write(to: file, options: .atomic)
        } else if fileManager.fileExists(atPath: file.path) {
            try fileManager.removeItem(at: file)
        }
    }

    /// Clears a marker left by an earlier run before the next title starts.
    public static func clearPause(cacheURL: URL, fileManager: FileManager = .default) {
        try? setPaused(false, cacheURL: cacheURL, fileManager: fileManager)
    }
}

/// The documented runtime switches that can lower or retain host memory. They are deliberately
/// one-at-a-time experiments: `VXSingleLeverAB` refuses to pool a run that changed more than one.
public enum VXMemoryLever: String, Codable, CaseIterable, Sendable, Identifiable {
    case writtenCache = "written-cache"
    case idleRelease = "idle-release"
    case pipelineAhead = "pipeline-ahead"

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .writtenCache: return "Written-pipeline cache"
        case .idleRelease: return "Idle host-copy release"
        case .pipelineAhead: return "Pipeline ahead"
        }
    }

    public var detail: String {
        switch self {
        case .writtenCache: return "Keep the table-UAV write analysis beside each translation instead of rebuilding it."
        case .idleRelease: return "Release an unused host texture copy after 30 seconds."
        case .pipelineAhead: return "Start a pipeline when the title sets it, not at its first draw."
        }
    }

    /// Exactly one lever over the checkout base. The rejected texture-heap, shader-arena and
    /// visual experiments are intentionally not represented here: they are not selectable.
    public func tuning(state: VXTuningState, lowDetail: Bool = false) -> VXTuning {
        VXTuning.automatic(memoryGB: 16, state: state, lowDetail: lowDetail, lever: self)
    }
}

// MARK: - Per-run evidence

/// One frame report the runtime itself printed, kept for the A/B protocol.
public struct VXABRun: Codable, Equatable, Sendable, Identifiable {
    public var id: UUID
    /// `checkout`, `optimised`, or a variant such as `optimised-lowdetail`.
    public var mode: String
    public var profile: String
    /// The runtime's own build marker, so two title builds are never compared.
    public var build: String
    /// The VORTEX title the run belongs to; two games' evidence is never pooled. Optional so a file
    /// written before this field existed still decodes.
    public var titleID: String?
    public var startedAt: Date
    /// The wall-clock length of the run (log creation to exit), when it was recorded. A run that
    /// cannot show the protocol's ten minutes is not evidence.
    public var durationSeconds: Double?
    /// The number of runtime frame-report lines after warm-up, not a per-frame count.
    public var frames: Int
    /// Every parsed report line the run carried, including warm-up and unmeasurable lines. Optional
    /// so old evidence decodes; the Rust A/B policy falls back to `frames` when absent.
    public var rawFrameWindows: Int?
    public var p50MS: Double
    public var p95MS: Double
    public var maxMS: Double
    public var medianGPUMS: Double
    public var draws: Int
    /// Rank 3 evidence. Optional so old A/B files still decode.
    public var lever: String?
    /// The environment `key=value` switches a single-lever run actually set. Optional for older
    /// evidence. Values matter: a key alone cannot prove the lever's documented setting.
    public var leverSwitches: [String]?
    public var cacheIdentity: String?
    public var peakResidentMB: Double?
    public var peakFootprintMB: Double?
    public var peakSwapUsedMB: Int?
    public var pressureEvents: Int?
    /// Rank 5 evidence: whether this launch requested the prepared-cache pipeline-ahead gate,
    /// and the runtime's own counters when it printed a summary. Optional so older evidence
    /// still decodes and a missing summary is never read as zero work.
    public var pipelineAheadRequested: Bool?
    public var pipelineAheadStatus: String?
    public var pipelineAheadAdmitted: Int?
    public var pipelineAheadStarted: Int?
    public var pipelineAheadCompleted: Int?
    public var pipelineAheadFailed: Int?
    public var pipelineAheadReused: Int?
    public var pipelineAheadSkipped: Int?
    public var pipelineAheadPaused: Int?
    public var pipelineAheadFirstUseCold: Int?
    public var pipelineAheadFirstUseWaits: Int?
    public var pipelineAheadAheadReady: Int?
    public var pipelineAheadAheadWaits: Int?
    public var pipelineAheadAheadWaitMS: Double?
    public var pipelineAheadSummary: String?
    /// The full evidence beside the compact A/B row: scene, cache/manifest association, pipeline
    /// counters, startup, system samples, exact versions, raw report windows and limitations.
    /// Optional so files written before Rank 6 still decode.
    public var context: VXRunContext?

    public init(id: UUID = UUID(), mode: String, profile: String, build: String,
                titleID: String? = nil, startedAt: Date = Date(), durationSeconds: Double? = nil,
                frames: Int, rawFrameWindows: Int? = nil,
                p50MS: Double, p95MS: Double,
                maxMS: Double, medianGPUMS: Double, draws: Int,
                lever: String? = nil, leverSwitches: [String]? = nil, cacheIdentity: String? = nil,
                peakResidentMB: Double? = nil, peakFootprintMB: Double? = nil,
                peakSwapUsedMB: Int? = nil, pressureEvents: Int? = nil,
                pipelineAheadRequested: Bool? = nil, pipelineAheadStatus: String? = nil,
                pipelineAheadAdmitted: Int? = nil, pipelineAheadStarted: Int? = nil,
                pipelineAheadCompleted: Int? = nil, pipelineAheadFailed: Int? = nil,
                pipelineAheadReused: Int? = nil, pipelineAheadSkipped: Int? = nil,
                pipelineAheadPaused: Int? = nil, pipelineAheadFirstUseCold: Int? = nil,
                pipelineAheadFirstUseWaits: Int? = nil, pipelineAheadAheadReady: Int? = nil,
                pipelineAheadAheadWaits: Int? = nil, pipelineAheadAheadWaitMS: Double? = nil,
                pipelineAheadSummary: String? = nil, context: VXRunContext? = nil) {
        self.id = id
        self.mode = mode
        self.profile = profile
        self.build = build
        self.titleID = titleID
        self.startedAt = startedAt
        self.durationSeconds = durationSeconds
        self.frames = frames
        self.rawFrameWindows = rawFrameWindows
        self.p50MS = p50MS
        self.p95MS = p95MS
        self.maxMS = maxMS
        self.medianGPUMS = medianGPUMS
        self.draws = draws
        self.lever = lever
        self.leverSwitches = leverSwitches
        self.cacheIdentity = cacheIdentity
        self.peakResidentMB = peakResidentMB
        self.peakFootprintMB = peakFootprintMB
        self.peakSwapUsedMB = peakSwapUsedMB
        self.pressureEvents = pressureEvents
        self.pipelineAheadRequested = pipelineAheadRequested
        self.pipelineAheadStatus = pipelineAheadStatus
        self.pipelineAheadAdmitted = pipelineAheadAdmitted
        self.pipelineAheadStarted = pipelineAheadStarted
        self.pipelineAheadCompleted = pipelineAheadCompleted
        self.pipelineAheadFailed = pipelineAheadFailed
        self.pipelineAheadReused = pipelineAheadReused
        self.pipelineAheadSkipped = pipelineAheadSkipped
        self.pipelineAheadPaused = pipelineAheadPaused
        self.pipelineAheadFirstUseCold = pipelineAheadFirstUseCold
        self.pipelineAheadFirstUseWaits = pipelineAheadFirstUseWaits
        self.pipelineAheadAheadReady = pipelineAheadAheadReady
        self.pipelineAheadAheadWaits = pipelineAheadAheadWaits
        self.pipelineAheadAheadWaitMS = pipelineAheadAheadWaitMS
        self.pipelineAheadSummary = pipelineAheadSummary
        self.context = context
    }

    public init(mode: String, profile: String, build: String, titleID: String? = nil,
                startedAt: Date = Date(), durationSeconds: Double? = nil,
                summary: VXFrameSummary, lever: String? = nil,
                leverSwitches: [String]? = nil, cacheIdentity: String? = nil, peakResidentMB: Double? = nil,
                peakFootprintMB: Double? = nil, peakSwapUsedMB: Int? = nil,
                pressureEvents: Int? = nil, pipelineAheadRequested: Bool? = nil,
                pipelineAheadStatus: String? = nil,
                pipelineAhead: VXPipelineAheadEvidence? = nil,
                context: VXRunContext? = nil) {
        self.init(mode: mode, profile: profile, build: build, titleID: titleID,
                  startedAt: startedAt, durationSeconds: durationSeconds,
                  frames: summary.frames,
                  rawFrameWindows: summary.frames + summary.skippedWarmupFrames + summary.unmeasurableFrames,
                  p50MS: summary.medianFrameTimeMS,
                  p95MS: summary.p95FrameTimeMS, maxMS: summary.maxFrameTimeMS,
                  medianGPUMS: summary.medianGPUMS, draws: summary.medianDrawsPerFrame,
                  lever: lever, leverSwitches: leverSwitches, cacheIdentity: cacheIdentity,
                  peakResidentMB: peakResidentMB, peakFootprintMB: peakFootprintMB,
                  peakSwapUsedMB: peakSwapUsedMB, pressureEvents: pressureEvents,
                  pipelineAheadRequested: pipelineAheadRequested,
                  pipelineAheadStatus: pipelineAheadStatus,
                  pipelineAheadAdmitted: pipelineAhead?.admitted,
                  pipelineAheadStarted: pipelineAhead?.started,
                  pipelineAheadCompleted: pipelineAhead?.completed,
                  pipelineAheadFailed: pipelineAhead?.failed,
                  pipelineAheadReused: pipelineAhead?.reused,
                  pipelineAheadSkipped: pipelineAhead?.skipped,
                  pipelineAheadPaused: pipelineAhead?.paused,
                  pipelineAheadFirstUseCold: pipelineAhead?.firstUseCold,
                  pipelineAheadFirstUseWaits: pipelineAhead?.firstUseWaits,
                  pipelineAheadAheadReady: pipelineAhead?.aheadReadyFirstUse,
                  pipelineAheadAheadWaits: pipelineAhead?.aheadWaits,
                  pipelineAheadAheadWaitMS: pipelineAhead?.aheadWaitMS,
                  pipelineAheadSummary: pipelineAhead?.summary,
                  context: context)
    }

    /// The optimised side, including its low-detail variant. A no-draws ceiling probe is a
    /// diagnostic, not a candidate, and never enters the comparison.
    public var isCandidate: Bool { mode.hasPrefix("optimised") && !mode.contains("ceiling") }
    public var isBaseline: Bool { mode == "checkout" }
    public var isLowDetail: Bool { mode.contains("lowdetail") }

    /// The configuration a run actually applied. Full-profile A/B and single-lever A/B must not
    /// pool different profiles or switch sets; the descriptive pair comparison prints this so a
    /// single-lever experiment cannot be mistaken for a profile result.
    public var configurationSummary: String {
        var parts = [profile]
        if let lever, !lever.isEmpty { parts.append("lever \(lever)") }
        if let leverSwitches, !leverSwitches.isEmpty {
            parts.append("switches " + leverSwitches.sorted().joined(separator: ", "))
        }
        return parts.joined(separator: " · ")
    }

    /// Which evidence model this run belongs to. The A/B verdicts remain separate; this is only a
    /// display label.
    public var evidenceKind: VXEvidenceKind {
        if mode.contains("ceiling") { return .diagnostic }
        if lever != nil { return .singleLeverAB }
        return .profileAB
    }
    public var scene: VXScene? { context?.scene }
    public var cacheApplied: Bool? { context?.cacheApplied }
    public var effectiveCacheIdentity: String? { cacheIdentity ?? context?.versions?.cacheIdentity }
    public var cacheState: VXCacheCondition? { context?.cache?.state }
    public var manifestFingerprint: String? { context?.manifest?.fingerprint }
    public var p99MS: Double? { context?.frameSummary?.p99FrameTimeMS }
    public var medianFPS: Double { p50MS > 0 ? 1_000 / p50MS : 0 }
    public var onePercentLowFPS: Double? { context?.frameSummary?.onePercentLowFPS }
    public var timeToFirstFrameSeconds: Double? { context?.startup?.timeToFirstFrameSeconds }
    public var warmState: String? {
        guard let warm = context?.pipeline?.warmCompleted else { return nil }
        return warm ? "completed" : "partial"
    }
}

public enum VXEvidenceKind: String, Codable, Sendable {
    case profileAB = "profile-ab"
    case singleLeverAB = "single-lever-ab"
    case diagnostic
}

public enum VXABVerdict: String, Codable, Sendable {
    case needMoreRuns
    case candidateFaster
    case noMeasuredDifference
    case candidateSlower
    case invalid
}

public struct VXABEvaluation: Equatable, Sendable {
    public var verdict: VXABVerdict
    public var baselineRuns: Int
    public var candidateRuns: Int
    public var requiredRuns: Int
    public var p50DeltaPercent: Double
    /// Optional because p99, memory and startup evidence is new Rank 6 data. A missing value is
    /// reported as unavailable rather than invented.
    public var p99DeltaPercent: Double? = nil
    public var peakRSSDeltaPercent: Double? = nil
    public var startupDeltaPercent: Double? = nil
    public var scene: VXScene? = nil
    public var cacheState: VXCacheCondition? = nil
    /// The bootstrap 95 % interval of the p50 difference, in percent. Zero-width until both
    /// sides have at least one run.
    public var intervalLowPercent: Double
    public var intervalHighPercent: Double
    public var reasons: [String]
    /// Non-fatal measurement caveats (for example a missing GPU sampler). A warning never turns a
    /// valid verdict into an invalid one; a reason does.
    public var warnings: [String] = []

    public var summary: String {
        switch verdict {
        case .needMoreRuns:
            return "A/B needs more runs: \(baselineRuns) checkout, \(candidateRuns) optimised; "
                + "\(requiredRuns) ten-minute runs each are needed before a verdict."
        case .invalid:
            return "A/B cannot be decided: " + reasons.joined(separator: "; ") + "."
        case .candidateFaster, .noMeasuredDifference, .candidateSlower:
            let delta = String(format: "%+.1f", p50DeltaPercent)
            let interval = String(format: "%+.1f to %+.1f", intervalLowPercent, intervalHighPercent)
            let label: String
            switch verdict {
            case .candidateFaster: label = "optimised is faster"
            case .candidateSlower: label = "optimised is slower"
            default: label = "no measured difference"
            }
            var detail = "\(label): median frame time \(delta)% (95 % interval \(interval)%, "
                + "\(baselineRuns) checkout vs \(candidateRuns) optimised runs"
            if let p99DeltaPercent {
                detail += String(format: ", p99 %+.1f%%", p99DeltaPercent)
            }
            if let peakRSSDeltaPercent {
                detail += String(format: ", peak RSS %+.1f%%", peakRSSDeltaPercent)
            }
            if let startupDeltaPercent {
                detail += String(format: ", TTFF %+.1f%%", startupDeltaPercent)
            }
            detail += ")."
            if !warnings.isEmpty { detail += " " + warnings.joined(separator: "; ") + "." }
            return detail
        }
    }
}

/// The interleaved A/B the runtime's own docs ask for: five complete ten-minute runs a side, so
/// a fanless Mac's heat cannot pass for a change, every run at least a minute of frame lines, the
/// same build, and draws close enough that the two sides measured the same scene. A verdict
/// needs a bootstrap 95 % interval that does not hold zero and at least a 5 % median change.
public enum VXABPolicy {
    /// Five 10-minute runs a side is the protocol: a fanless Mac can drift 20 % between two
    /// runs of the same switches, so three is enough to look and not enough to decide.
    public static let minimumRuns = 5
    /// The runtime prints one frame report line every five seconds, so 120 raw report windows are
    /// the ten minutes of title time the protocol asks for. The default five-window warm-up is
    /// excluded from the summary, so this must be checked against raw windows, not measured ones.
    public static let minimumFramesPerRun = 120
    /// Ten minutes of wall clock: the protocol's run length. A run recorded before the duration
    /// field existed cannot prove it, so it does not count as evidence.
    public static let minimumRunSeconds: Double = 600
    /// The bench's own draw warning is 5 %; this leaves room for a scene that streams a little.
    public static let drawsTolerance = 0.10
    /// The low-detail experiment deliberately changes the draw count, so its tolerance is wider.
    public static let lowDetailDrawsTolerance = 0.30
    public static let minimumDeltaPercent = 5.0
    public static let bootstrapIterations = 2_000

    public static func evaluate(runs allRuns: [VXABRun], titleID: String? = nil) -> VXABEvaluation {
        do {
            var payload: [String: Any] = ["runs": try allRuns.map { try RustBackend.jsonObject($0) }]
            if let titleID { payload["titleID"] = titleID }
            let result = try RustBackend.jsonCommand("vx-ab-evaluate", payload: payload)
            let read = try RustBackend.decodeJSON(ABEvaluationRead.self, from: result)
            return VXABEvaluation(verdict: read.verdict, baselineRuns: read.baselineRuns,
                                  candidateRuns: read.candidateRuns, requiredRuns: read.requiredRuns,
                                  p50DeltaPercent: read.p50DeltaPercent,
                                  p99DeltaPercent: read.p99DeltaPercent,
                                  peakRSSDeltaPercent: read.peakRSSDeltaPercent,
                                  startupDeltaPercent: read.startupDeltaPercent,
                                  scene: read.scene, cacheState: read.cacheState,
                                  intervalLowPercent: read.intervalLowPercent,
                                  intervalHighPercent: read.intervalHighPercent,
                                  reasons: read.reasons, warnings: read.warnings ?? [])
        } catch {
            return VXABEvaluation(verdict: .invalid,
                                  baselineRuns: allRuns.filter(\.isBaseline).count,
                                  candidateRuns: allRuns.filter(\.isCandidate).count,
                                  requiredRuns: VXABPolicy.minimumRuns,
                                  p50DeltaPercent: 0,
                                  intervalLowPercent: 0, intervalHighPercent: 0,
                                  reasons: ["the Rust VORTEX backend could not evaluate the A/B runs"],
                                  warnings: [])
        }
    }

    private struct ABEvaluationRead: Decodable {
        let verdict: VXABVerdict
        let baselineRuns: Int
        let candidateRuns: Int
        let requiredRuns: Int
        let p50DeltaPercent: Double
        let p99DeltaPercent: Double?
        let peakRSSDeltaPercent: Double?
        let startupDeltaPercent: Double?
        let scene: VXScene?
        let cacheState: VXCacheCondition?
        let intervalLowPercent: Double
        let intervalHighPercent: Double
        let reasons: [String]
        let warnings: [String]?
    }

    /// Resamples each side's run medians, 2,000 times with a fixed seed, in Rust so the same
    /// evidence always gives the same interval; nothing here reaches for a random system source.
    static func bootstrapInterval(_ baseline: [Double], _ candidate: [Double]) -> (low: Double, high: Double) {
        do {
            let result = try RustBackend.jsonCommand("vx-ab-bootstrap", payload: [
                "baseline": baseline,
                "candidate": candidate,
            ])
            guard let object = result as? [String: Any],
                  let low = (object["low"] as? NSNumber)?.doubleValue,
                  let high = (object["high"] as? NSNumber)?.doubleValue else {
                return (0, 0)
            }
            return (low, high)
        } catch {
            return (0, 0)
        }
    }

    /// The lower median, the same frame the frame summary reports.
    static func median(_ values: [Double]) -> Double {
        guard !values.isEmpty else { return 0 }
        let sorted = values.sorted()
        return sorted[(sorted.count - 1) / 2]
    }
}

// MARK: - Resolution governor

public enum VXResolutionDecision: Equatable, Sendable {
    case hold(String)
    case lower(Double, String)
    case locked(String)


}

/// Watches the runtime's own frame report and changes the *next* launch's render scale only when
/// the frame is GPU-bound and slow. The render scale cannot be changed inside a live title, so
/// this is deliberately a between-runs governor. On the measured M5 Air, half the render scale
/// alone was slower (387 vs 332 ms), so a lowered run that does not beat its reference by 5 %
/// locks the lever instead of stepping further.
public enum VXResolutionGovernor {
    public static let floorScale = 0.5
    /// The title's Series X render scale; unset is this default.
    public static let defaultScale = 2.0 / 3.0
    public static let minimumWindowFrames = 30
    public static let targetFrameMS = 1_000.0 / 30.0
    public static let gpuShareThreshold = 0.60
    public static let minimumGain = 0.05

    public static func decide(samples: [VXFrameSample], currentScale: Double?,
                              state: VXTuningState) -> VXResolutionDecision {
        let payload: [String: Any] = [
            "samples": samples.map { ["frameTimeMS": $0.frameTimeMS, "gpuMS": $0.gpuMS] },
            "currentScale": currentScale ?? NSNull(),
            "resolutionLocked": state.resolutionLocked,
        ]
        guard let raw = try? RustBackend.jsonCommand("vx-resolution-governor", payload: payload),
              let object = raw as? [String: Any],
              let kind = object["kind"] as? String,
              let reason = object["reason"] as? String else {
            return .hold("the Rust VORTEX backend could not decide the render scale")
        }
        switch kind {
        case "lower":
            guard let scale = (object["scale"] as? NSNumber)?.doubleValue else {
                return .hold("the Rust VORTEX backend returned an invalid render scale")
            }
            return .lower(scale, reason)
        case "locked":
            return .locked(reason)
        default:
            return .hold(reason)
        }
    }
}

// MARK: - Pressure watchdog

/// The runtime's own host-GPU failure lines. The GPU is not the title: an allocator failure in
/// the title must not be reported as a GPU stop, and the queue stop that follows an out-of-memory
/// error must not replace its cause.
public enum VXGPUFailure: Equatable, Sendable {
    case outOfMemory
    case stoppedQueue

    public var summary: String {
        switch self {
        case .outOfMemory: return "The GPU ran out of memory."
        case .stoppedQueue: return "The GPU stopped running the title."
        }
    }
}

/// What the runtime's log says about a finished run. A run that hit an out-of-memory stop is not
/// a clean measurement, and a budget that caused one steps back rather than further up.
public struct VXRunSignals: Equatable, Sendable {
    public var outOfMemory: Bool
    public var stoppedQueue: Bool
    public var crashed: Bool
    public var titleExit: String?
    /// The Rust evidence helper could not read the log. The run is kept out of clean history,
    /// without claiming a title crash or GPU stop that the log did not establish.
    public var logUnreadable: Bool

    /// Reads the runtime's own failure and crash markers from Rust in a signals-only request.
    /// The runtime names `crashes.log` at start-up on a healthy run; only an actual unhandled
    /// exception (or a fatal report) marks the run as crashed. The GPU cause stays separate from
    /// a title allocator failure, and the later stopped-queue line does not hide the out-of-
    /// memory cause.
    public init(logText: String, titleExit: String?) throws {
        let read = try RustBackend.runSignals(text: logText)
        self.init(outOfMemory: read.outOfMemory,
                  stoppedQueue: read.stoppedQueue,
                  crashed: read.crashed,
                  titleExit: titleExit)
    }

    public init(outOfMemory: Bool, stoppedQueue: Bool, crashed: Bool, titleExit: String?,
                logUnreadable: Bool = false) {
        self.outOfMemory = outOfMemory
        self.stoppedQueue = stoppedQueue
        self.crashed = crashed
        self.titleExit = titleExit
        self.logUnreadable = logUnreadable
    }

    public var isClean: Bool {
        !outOfMemory && !stoppedQueue && !crashed && !logUnreadable
            && (titleExit == nil || titleExit == "0")
    }
}

public enum VXGPUBudgetLadder {
    public static let rungs = [2_560, 3_072, 4_096]

    /// The lowest budget the launcher will persist: 2,048 MB is documented to stop this title,
    /// so no automatic path may step below this rung.
    public static let floor = 2_560

    public static func advance(_ current: Int) -> Int {
        guard let raw = try? RustBackend.jsonCommand("vx-gpu-budget-ladder", payload: [
            "operation": "advance", "current": current,
        ]),
        let object = raw as? [String: Any],
        let budget = (object["budget"] as? NSNumber)?.intValue else { return current }
        return budget
    }

    /// One rung down, snapping an off-rung value (for example 3,584) to the next rung so the
    /// ladder never persists a budget it cannot climb back from.
    public static func regress(_ current: Int?) -> Int? {
        guard let raw = try? RustBackend.jsonCommand("vx-gpu-budget-ladder", payload: [
            "operation": "regress", "current": current ?? NSNull(),
        ]),
        let object = raw as? [String: Any] else { return current }
        if object["budget"] is NSNull { return nil }
        return (object["budget"] as? NSNumber)?.intValue ?? current
    }
}

/// A screening gate for one Rank 3 lever. It is stricter about attribution than about run count:
/// the baseline must be the unchanged checkout and every candidate must name exactly one lever.
/// A single comparable pair can reject a lever; calling a win still needs three pairs.
public struct VXSingleLeverEvaluation: Equatable, Sendable {
    public var verdict: VXABVerdict
    public var baselineRuns: Int
    public var candidateRuns: Int
    public var p50DeltaPercent: Double
    public var peakRSSDeltaPercent: Double?
    public var pressureDelta: Int?
    public var reasons: [String]
}

public enum VXSingleLeverAB {
    public static let minimumRuns = 3
    public static let maximumFrameRegressionPercent = 2.0
    public static let minimumRSSImprovementPercent = 5.0

    public static func evaluate(baseline: [VXABRun], candidate: [VXABRun]) -> VXSingleLeverEvaluation {
        do {
            let result = try RustBackend.jsonCommand("vx-single-lever-evaluate", payload: [
                "baseline": try baseline.map { try RustBackend.jsonObject($0) },
                "candidate": try candidate.map { try RustBackend.jsonObject($0) },
            ])
            let read = try RustBackend.decodeJSON(SingleLeverRead.self, from: result)
            return VXSingleLeverEvaluation(verdict: read.verdict, baselineRuns: read.baselineRuns,
                                           candidateRuns: read.candidateRuns,
                                           p50DeltaPercent: read.p50DeltaPercent,
                                           peakRSSDeltaPercent: read.peakRSSDeltaPercent,
                                           pressureDelta: read.pressureDelta,
                                           reasons: read.reasons)
        } catch {
            return VXSingleLeverEvaluation(verdict: .invalid,
                                           baselineRuns: baseline.count,
                                           candidateRuns: candidate.count,
                                           p50DeltaPercent: 0,
                                           peakRSSDeltaPercent: nil,
                                           pressureDelta: nil,
                                           reasons: ["the Rust VORTEX backend could not evaluate the single-lever runs"])
        }
    }

    private struct SingleLeverRead: Decodable {
        let verdict: VXABVerdict
        let baselineRuns: Int
        let candidateRuns: Int
        let p50DeltaPercent: Double
        let peakRSSDeltaPercent: Double?
        let pressureDelta: Int?
        let reasons: [String]
    }
}

// MARK: - Persisted state

/// The tuning that survives between runs. It is deliberately small and local: the budget ladder,
/// the governor's scale and its reference, the pressure thresholds, and the A/B evidence.
public struct VXTuningState: Codable, Equatable, Sendable {
    public var gpuBudgetMB: Int?
    public var renderScale: Double?
    /// The p50 the lowered run has to beat, taken when the scale was lowered.
    public var renderScaleReferenceP50: Double?
    public var resolutionLocked: Bool
    public var cleanRuns: Int
    public var pressureEvents: Int
    public var ramLow: Double?
    public var ramFree: Double?
    /// The performance side the next launch takes when `VX_PERFORMANCE_MODE` is unset.
    public var mode: String?
    /// The low-detail experiment for titles that do not force it, applied at the next launch.
    /// GTA VI's normal optimised launch uses low-detail.
    public var lowDetail: Bool
    /// A one-run black-screen diagnostic (`VICTORY_NO_DRAWS=1`) that measures the CPU ceiling.
    public var ceilingProbe: Bool
    /// The opt-in between-runs render-scale governor, off by default: its own measurement on a
    /// fanless Mac was inconclusive, so it is never applied without the user asking.
    public var resolutionGovernorEnabled: Bool
    /// Whether two clean runs may move the GPU budget up one rung, off by default.
    public var ladderEnabled: Bool
    /// The opt-in Rank 5 pipeline-ahead experiment. Off by default: its first measured pair
    /// showed no first-use stall reduction in the reachable scene, so it is never part of the
    /// automatic bundle until a gameplay A/B justifies it.
    public var pipelineAheadEnabled: Bool
    /// The opt-in single-memory-lever experiment for the next launch. Nil keeps the bundle.
    public var selectedLever: VXMemoryLever?
    /// The scene the next run measures. It is deliberately not inferred: an unrecorded scene stays
    /// unknown and A/B comparisons that need a scene remain invalid until the user chooses one.
    public var scene: VXScene?
    /// How many of the runtime's five-second report windows are excluded as warm-up before the
    /// summary is computed. The default is five reports (25 s); it is persisted so a run can be
    /// reproduced with the same exclusion and every report states the count.
    public var warmupFrames: Int
    public var runs: [VXABRun]
    public var lastRunAt: Date?

    public init(gpuBudgetMB: Int? = nil, renderScale: Double? = nil,
                renderScaleReferenceP50: Double? = nil, resolutionLocked: Bool = false,
                cleanRuns: Int = 0, pressureEvents: Int = 0, ramLow: Double? = nil,
                ramFree: Double? = nil, runs: [VXABRun] = [], lastRunAt: Date? = nil,
                lowDetail: Bool = false, ladderEnabled: Bool = false, mode: String? = nil,
                ceilingProbe: Bool = false, resolutionGovernorEnabled: Bool = false,
                pipelineAheadEnabled: Bool = false, selectedLever: VXMemoryLever? = nil,
                scene: VXScene? = nil,
                warmupFrames: Int = VXFrameLog.defaultWarmupFrames) {
        // 2,048 MB is documented to stop this title; an older state or a hand-edited file is
        // raised to the safe floor before it can ever reach a launch.
        self.gpuBudgetMB = gpuBudgetMB.map { max(VXGPUBudgetLadder.floor, $0) }
        self.renderScale = renderScale
        self.renderScaleReferenceP50 = renderScaleReferenceP50
        self.resolutionLocked = resolutionLocked
        self.cleanRuns = cleanRuns
        self.pressureEvents = pressureEvents
        self.ramLow = ramLow
        self.ramFree = ramFree
        self.runs = runs
        self.lastRunAt = lastRunAt
        self.lowDetail = lowDetail
        self.ladderEnabled = ladderEnabled
        self.mode = mode
        self.ceilingProbe = ceilingProbe
        self.resolutionGovernorEnabled = resolutionGovernorEnabled
        self.pipelineAheadEnabled = pipelineAheadEnabled
        self.selectedLever = selectedLever
        self.scene = scene
        self.warmupFrames = max(0, warmupFrames)
    }

    public static let none = VXTuningState()
    public static let maximumRuns = 100

    private enum CodingKeys: String, CodingKey {
        case gpuBudgetMB, renderScale, renderScaleReferenceP50, resolutionLocked, cleanRuns,
             pressureEvents, ramLow, ramFree, runs, lastRunAt, lowDetail, ladderEnabled, mode,
             ceilingProbe, resolutionGovernorEnabled, pipelineAheadEnabled, selectedLever, scene,
             warmupFrames
    }

    // A file written by an older build misses the fields that came later; each missing field
    // takes its default instead of making the whole state unreadable.
    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        gpuBudgetMB = try values.decodeIfPresent(Int.self, forKey: .gpuBudgetMB)
        renderScale = try values.decodeIfPresent(Double.self, forKey: .renderScale)
        renderScaleReferenceP50 = try values.decodeIfPresent(Double.self, forKey: .renderScaleReferenceP50)
        resolutionLocked = try values.decodeIfPresent(Bool.self, forKey: .resolutionLocked) ?? false
        cleanRuns = try values.decodeIfPresent(Int.self, forKey: .cleanRuns) ?? 0
        pressureEvents = try values.decodeIfPresent(Int.self, forKey: .pressureEvents) ?? 0
        ramLow = try values.decodeIfPresent(Double.self, forKey: .ramLow)
        ramFree = try values.decodeIfPresent(Double.self, forKey: .ramFree)
        runs = try values.decodeIfPresent([VXABRun].self, forKey: .runs) ?? []
        lastRunAt = try values.decodeIfPresent(Date.self, forKey: .lastRunAt)
        lowDetail = try values.decodeIfPresent(Bool.self, forKey: .lowDetail) ?? false
        ladderEnabled = try values.decodeIfPresent(Bool.self, forKey: .ladderEnabled) ?? false
        mode = try values.decodeIfPresent(String.self, forKey: .mode)
        ceilingProbe = try values.decodeIfPresent(Bool.self, forKey: .ceilingProbe) ?? false
        resolutionGovernorEnabled = try values.decodeIfPresent(Bool.self, forKey: .resolutionGovernorEnabled) ?? false
        pipelineAheadEnabled = try values.decodeIfPresent(Bool.self, forKey: .pipelineAheadEnabled) ?? false
        selectedLever = try values.decodeIfPresent(VXMemoryLever.self, forKey: .selectedLever)
        scene = try values.decodeIfPresent(VXScene.self, forKey: .scene)
        warmupFrames = max(0, try values.decodeIfPresent(Int.self, forKey: .warmupFrames)
            ?? VXFrameLog.defaultWarmupFrames)
        if let budget = gpuBudgetMB, budget < VXGPUBudgetLadder.floor {
            gpuBudgetMB = VXGPUBudgetLadder.floor
        }
    }

    /// Appends one report, capped so a long-lived install cannot grow the file without bound.
    public mutating func record(_ run: VXABRun) {
        runs.append(run)
        if runs.count > Self.maximumRuns { runs.removeFirst(runs.count - Self.maximumRuns) }
        lastRunAt = run.startedAt
    }

    private var policyStateObject: [String: Any] {
        var object: [String: Any] = [
            "resolutionLocked": resolutionLocked,
            "cleanRuns": cleanRuns,
            "pressureEvents": pressureEvents,
            "ceilingProbe": ceilingProbe,
            "resolutionGovernorEnabled": resolutionGovernorEnabled,
            "ladderEnabled": ladderEnabled,
        ]
        if let gpuBudgetMB { object["gpuBudgetMB"] = gpuBudgetMB }
        if let renderScale { object["renderScale"] = renderScale }
        if let renderScaleReferenceP50 { object["renderScaleReferenceP50"] = renderScaleReferenceP50 }
        if let ramLow { object["ramLow"] = ramLow }
        if let ramFree { object["ramFree"] = ramFree }
        return object
    }

    private mutating func applyPolicyState(_ object: Any?) {
        guard let state = object as? [String: Any] else { return }
        gpuBudgetMB = (state["gpuBudgetMB"] as? NSNumber)?.intValue
        renderScale = (state["renderScale"] as? NSNumber)?.doubleValue
        renderScaleReferenceP50 = (state["renderScaleReferenceP50"] as? NSNumber)?.doubleValue
        if let value = state["resolutionLocked"] as? Bool { resolutionLocked = value }
        if let value = (state["cleanRuns"] as? NSNumber)?.intValue { cleanRuns = value }
        if let value = (state["pressureEvents"] as? NSNumber)?.intValue { pressureEvents = value }
        ramLow = (state["ramLow"] as? NSNumber)?.doubleValue
        ramFree = (state["ramFree"] as? NSNumber)?.doubleValue
        if let value = state["ceilingProbe"] as? Bool { ceilingProbe = value }
        if let value = state["resolutionGovernorEnabled"] as? Bool { resolutionGovernorEnabled = value }
        if let value = state["ladderEnabled"] as? Bool { ladderEnabled = value }
    }

    /// A clean run counts towards the budget ladder; an out-of-memory stop steps the budget back.
    public mutating func recordRun(signals: VXRunSignals, ladderEnabled: Bool) {
        guard let raw = try? RustBackend.jsonCommand("vx-tuning-record-run", payload: [
            "state": policyStateObject,
            "clean": signals.isClean,
            "outOfMemory": signals.outOfMemory,
            "stoppedQueue": signals.stoppedQueue,
            "ladderEnabled": ladderEnabled,
        ]) else { return }
        applyPolicyState(raw)
    }

    /// One finished run, applied in one serialized place: the A/B evidence, the opt-in governor,
    /// the ceiling probe's one-shot life, and the ladder. `samples` is the runtime's own frame
    /// report, parsed once by the caller.
    public mutating func recordReport(_ run: VXABRun?, samples: [VXFrameSample], signals: VXRunSignals,
                                      optimised: Bool, ceilingProbe wasCeilingProbe: Bool,
                                      plannedBudget: Int, ladderRequested: Bool) {
        let payload: [String: Any] = [
            "state": policyStateObject,
            "hasRun": run != nil,
            "runFrames": run?.frames ?? 0,
            "runP50MS": run?.p50MS ?? 0,
            "samples": samples.map { ["frameTimeMS": $0.frameTimeMS, "gpuMS": $0.gpuMS] },
            "optimised": optimised,
            "wasCeilingProbe": wasCeilingProbe,
            "plannedBudget": plannedBudget,
            "ladderRequested": ladderRequested,
            "signalsClean": signals.isClean,
            "outOfMemory": signals.outOfMemory,
            "stoppedQueue": signals.stoppedQueue,
        ]
        guard let raw = try? RustBackend.jsonCommand("vx-tuning-record-report", payload: payload),
              let object = raw as? [String: Any] else { return }
        applyPolicyState(object["state"])
        if (object["recordedRun"] as? Bool) == true, let run { record(run) }
    }

    /// macOS memory pressure: raise the thresholds the runtime gives host textures up at, and at
    /// the second event lower the GPU budget one step, once, never below the 2,560 MB floor that
    /// 2,048 MB is documented to fail below. These are the documented 0.20/0.26 thresholds that
    /// lowered a 24 GB Mac's wired peak; they leave more headroom on 8 GB.
    public mutating func recordPressure() {
        guard let raw = try? RustBackend.jsonCommand("vx-tuning-record-pressure", payload: [
            "state": policyStateObject,
        ]) else { return }
        applyPolicyState(raw)
    }

    /// After a run at a lowered scale: keep it only when the median improved by at least 5 %,
    /// otherwise return to the title's own scale and lock the lever for this Mac.
    public mutating func settleResolution(p50MS: Double) {
        guard let raw = try? RustBackend.jsonCommand("vx-tuning-settle-resolution", payload: [
            "state": policyStateObject,
            "p50MS": p50MS,
        ]) else { return }
        applyPolicyState(raw)
    }

    /// The persisted levers and the run counts for one title (nil counts every title).
    public func summary(titleID: String? = nil) -> String {
        var parts: [String] = []
        if let mode { parts.append("next launch: \(mode)") }
        if let gpuBudgetMB { parts.append("GPU budget \(gpuBudgetMB) MB") }
        if let renderScale {
            parts.append("render scale \(VXTuning.scaleText(renderScale))")
        } else {
            parts.append("render scale: the title's own")
        }
        if resolutionLocked { parts.append("resolution lever locked: a lower scale did not measure faster") }
        if pressureEvents > 0 { parts.append("\(pressureEvents) memory-pressure event(s)") }
        if lowDetail { parts.append("low-detail draws") }
        if ceilingProbe { parts.append("CPU ceiling probe armed") }
        if resolutionGovernorEnabled { parts.append("render-scale governor on") }
        if ladderEnabled { parts.append("GPU budget ladder on") }
        if pipelineAheadEnabled { parts.append("pipeline ahead on (experimental)") }
        if let scene { parts.append("scene \(scene.rawValue)") }
        let relevant = titleID.map { id in runs.filter { $0.titleID == id } } ?? runs
        let checkout = relevant.filter(\.isBaseline).count
        let candidate = relevant.filter(\.isCandidate).count
        if !relevant.isEmpty { parts.append("\(checkout) checkout / \(candidate) optimised run(s)") }
        return parts.joined(separator: " · ")
    }

    /// The verdict for one title (or, with nil, the newest title that has evidence). A note about
    /// title A must never show title B's verdict.
    public func abEvaluation(titleID: String? = nil) -> VXABEvaluation {
        VXABPolicy.evaluate(runs: runs, titleID: titleID)
    }
}

/// A versioned JSON file beside the performance store. It never touches a game dump, a save or
/// a `.Elvora` store.
public struct VXTuningStore: Sendable {
    public let folder: URL

    public init(folder: URL = PerformanceStore.defaultFolder) {
        self.folder = folder
    }

    public var file: URL { folder.appendingPathComponent("vx-tuning.json") }

    /// The only read-modify-write path, serialized so a pressure notice, a panel toggle and a
    /// finished run cannot each load the file and overwrite one another's change.
    private static let mutationLock = NSLock()

    @discardableResult
    public func update(_ body: (inout VXTuningState) -> Void,
                       fileManager: FileManager = .default) throws -> VXTuningState {
        Self.mutationLock.lock()
        defer { Self.mutationLock.unlock() }
        var state = load(fileManager: fileManager)
        body(&state)
        try save(state, fileManager: fileManager)
        return state
    }

    public func load(fileManager: FileManager = .default) -> VXTuningState {
        guard let data = try? Data(contentsOf: file) else { return .none }
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .secondsSince1970
        return (try? decoder.decode(VXTuningState.self, from: data)) ?? .none
    }

    public func save(_ state: VXTuningState, fileManager: FileManager = .default) throws {
        try fileManager.createDirectory(at: folder, withIntermediateDirectories: true)
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .secondsSince1970
        encoder.outputFormatting = [.sortedKeys, .prettyPrinted]
        try encoder.encode(state).write(to: file, options: .atomic)
    }

    /// Forgets the ladder, governor, pressure thresholds and A/B history; the next launch returns
    /// to the default side for this Mac, which is the 8 GB ladder for GTA VI on 8 GB.
    public func reset(fileManager: FileManager = .default) {
        Self.mutationLock.lock()
        defer { Self.mutationLock.unlock() }
        try? fileManager.removeItem(at: file)
    }
}

// MARK: - Storage and session hygiene

/// Where the dump and the runtime's cache live. A network volume is a warning, not a refusal:
/// it turns every package read into a wait, and the runtime documents DirectStorage workers for
/// a share. A different local volume is reported, and low free space is named without blocking a
/// run the user chose.
public struct VXStorageReport: Equatable, Sendable {
    public var sameVolume: Bool
    public var dumpLocal: Bool
    public var cacheLocal: Bool
    public var freeGB: Int
    /// False when the volume did not report a capacity, so 0 GB is not read as a full disk.
    public var freeKnown: Bool
    public var dumpVolume: String?
    public var cacheVolume: String?
    public var isReady: Bool { dumpLocal && cacheLocal }
    public var issues: [String] {
        var values: [String] = []
        if !dumpLocal { values.append("the game dump is on a network volume") }
        if !cacheLocal { values.append("the runtime cache is on a network volume") }
        return values
    }

    public var summary: String {
        var text = "Game on \(dumpVolume ?? "an unknown volume")"
        if !sameVolume { text += ", cache on \(cacheVolume ?? "another volume")" }
        text += freeKnown ? " · \(freeGB) GB free" : " · free space unavailable"
        if !issues.isEmpty { text += " · " + issues.joined(separator: "; ") }
        if sameVolume, freeKnown, freeGB < 10 { text += " · little free space for shader caches" }
        return text
    }
}

public enum VXStorage {
    public static func report(dump: URL, cache: URL, fileManager: FileManager = .default) -> VXStorageReport {
        _ = fileManager
        do {
            let result = try RustBackend.jsonCommand("vx-storage-report", payload: [
                "dump": dump.path,
                "cache": cache.path,
            ])
            guard let object = result as? [String: Any],
                  let sameVolume = object["sameVolume"] as? Bool,
                  let dumpLocal = object["dumpLocal"] as? Bool,
                  let cacheLocal = object["cacheLocal"] as? Bool,
                  let freeGB = (object["freeGB"] as? NSNumber)?.intValue,
                  let freeKnown = object["freeKnown"] as? Bool else {
                return unavailableStorageReport()
            }
            let dumpVolume = object["dumpVolume"] as? String
            let cacheVolume = object["cacheVolume"] as? String
            return VXStorageReport(sameVolume: sameVolume, dumpLocal: dumpLocal,
                                   cacheLocal: cacheLocal, freeGB: freeGB, freeKnown: freeKnown,
                                   dumpVolume: dumpVolume, cacheVolume: cacheVolume)
        } catch {
            return unavailableStorageReport()
        }
    }

    private static func unavailableStorageReport() -> VXStorageReport {
        VXStorageReport(sameVolume: false, dumpLocal: false, cacheLocal: false,
                        freeGB: 0, freeKnown: false, dumpVolume: nil, cacheVolume: nil)
    }
}

/// The state the panel shows for one identity. It is deliberately evidence, not a speed claim:
/// a warm cache only means the pipeline records exist, not that a run is faster.
public enum VXCacheCondition: String, Codable, CaseIterable, Hashable, Sendable {
    case cold, recorded, warm, partial, stale
}

/// How warm the runtime's own shader cache is, so a first run's compile time is not mistaken for
/// a regression. The cache is app-owned and outside both the dump and the Wine prefix.
public struct VXCacheReport: Equatable, Sendable {
    public var bytes: Int64
    public var files: Int
    /// The scan stopped at its bound, so the count is a floor, not the whole cache.
    public var reachedLimit: Bool
    /// Bytes in `shaders/`, `pipelines/`; `libraryBytes` is only the host pipeline library.
    public var shadersBytes: Int64
    public var pipelinesBytes: Int64
    public var libraryBytes: Int64
    public var earlyCount: Int
    public var warmDoneCount: Int
    public var warmBadCount: Int
    /// The runtime fingerprint used to scope the two newer counts. Nil means no completed warm
    /// has supplied one, so the raw counts above remain display-only legacy evidence.
    public var warmFingerprint: String?
    public var warmCurrentDoneCount: Int
    public var warmCurrentBadCount: Int
    public var warmForeignCount: Int
    public var warmMalformedCount: Int
    public var warmLedgerUnreadable: Bool
    public var prebuilt: Bool
    /// The launcher's own marker says the prebuilt index came from a failed or partial run. A
    /// present index alone must not open the pipeline-ahead gate in that state.
    public var prebuildPartial: Bool
    /// The shared D3DMetal cache is reported, never owned or quarantined by this identity.
    public var driverBytes: Int64?
    public var driverModified: Date?
    /// From the runtime's own log: true/false when it said the host pipeline library loaded or was
    /// rejected, nil before any such run. This is evidence, not a speed claim.
    public var libraryMapped: Bool?
    /// Set when the Rust reporter could not run. The report is unknown state, not an empty cache.
    public var reportError: String?

    public init(bytes: Int64, files: Int,
                reachedLimit: Bool = false,
                shadersBytes: Int64 = 0,
                pipelinesBytes: Int64 = 0,
                libraryBytes: Int64 = 0,
                earlyCount: Int = 0,
                warmDoneCount: Int = 0,
                warmBadCount: Int = 0,
                warmFingerprint: String? = nil,
                warmCurrentDoneCount: Int = 0,
                warmCurrentBadCount: Int = 0,
                warmForeignCount: Int = 0,
                warmMalformedCount: Int = 0,
                warmLedgerUnreadable: Bool = false,
                prebuilt: Bool = false,
                prebuildPartial: Bool = false,
                driverBytes: Int64? = nil,
                driverModified: Date? = nil,
                libraryMapped: Bool? = nil,
                reportError: String? = nil) {
        self.bytes = bytes
        self.files = files
        self.reachedLimit = reachedLimit
        self.shadersBytes = shadersBytes
        self.pipelinesBytes = pipelinesBytes
        self.libraryBytes = libraryBytes
        self.earlyCount = earlyCount
        self.warmDoneCount = warmDoneCount
        self.warmBadCount = warmBadCount
        self.warmFingerprint = warmFingerprint
        self.warmCurrentDoneCount = warmCurrentDoneCount
        self.warmCurrentBadCount = warmCurrentBadCount
        self.warmForeignCount = warmForeignCount
        self.warmMalformedCount = warmMalformedCount
        self.warmLedgerUnreadable = warmLedgerUnreadable
        self.prebuilt = prebuilt
        self.prebuildPartial = prebuildPartial
        self.driverBytes = driverBytes
        self.driverModified = driverModified
        self.libraryMapped = libraryMapped
        self.reportError = reportError
    }

    public var isCold: Bool { reportError == nil && files == 0 }

    public var isOverRetentionBudget: Bool {
        bytes > VXCacheRetention.identityBudgetBytes || files >= VXCacheRetention.identityBudgetFiles
    }

    public var cacheState: VXCacheCondition {
        if reportError != nil { return .stale }
        if isCold { return .cold }
        // A partial prebuild is not a complete prepared state, even when the warm counts exist.
        if prebuildPartial { return .partial }
        // An unreadable ledger is unknown state. Never turn it into "never warmed" or "warm".
        if warmLedgerUnreadable { return .stale }
        if warmFingerprint != nil {
            if warmCurrentBadCount > 0 { return .partial }
            if warmCurrentDoneCount > 0 || prebuilt { return .warm }
        } else {
            // A legacy cache has no recorded runtime fingerprint. Keep its raw counts visible,
            // but the warm result remains the only owner of the prepared decision.
            if warmBadCount > 0 { return .partial }
            if warmDoneCount > 0 || prebuilt { return .warm }
        }
        if pipelinesBytes == 0 { return .stale }
        return .recorded
    }

    public var summary: String {
        if let reportError { return "shader cache report unavailable: \(reportError)" }
        if isCold { return "shader cache empty: the first run compiles pipelines" }
        let count = reachedLimit ? "at least \(files)" : "\(files)"
        return "shader cache \(bytes / (1 << 20)) MB in \(count) file(s)"
    }

    /// A compact second line for the panel: the pipeline records the warm-up would use, plus the
    /// shared driver cache. Neither is proof that a warm run will be faster.
    public var detail: String {
        var parts = [summary, "state \(cacheState.rawValue)"]
        if !isCold {
            let shaders = max(0, shadersBytes) / (1 << 20)
            let pipelines = max(0, pipelinesBytes) / (1 << 20)
            if let fingerprint = warmFingerprint {
                parts.append("records \(earlyCount) early · \(warmCurrentDoneCount) warm-done · \(warmCurrentBadCount) warm-bad for \(fingerprint) · \(warmForeignCount) foreign · \(warmMalformedCount) malformed")
            } else {
                parts.append("records \(earlyCount) early · \(warmDoneCount) warm-done · \(warmBadCount) warm-bad (legacy, unscoped)")
            }
            if prebuilt { parts.append("prebuilt pipeline set present") }
            if prebuildPartial { parts.append("prebuild partial marker present") }
        }
        if let driverBytes {
            parts.append("D3DMetal shared cache \(driverBytes / (1 << 20)) MB")
        } else {
            parts.append("D3DMetal shared cache not found")
        }
        if let libraryMapped {
            parts.append("host library mapped \(libraryMapped ? "true" : "false")")
        }
        if isOverRetentionBudget {
            parts.append("RETENTION BUDGET EXCEEDED (\(VXCacheRetention.identityBudgetBytes / (1 << 20)) MB); quarantine explicitly, no automatic deletion")
        }
        return parts.joined(separator: " · ")
    }
}

public enum VXCacheRetention {
    /// A reported ceiling, not an eviction: the identity cache is app-owned evidence and Rank 3
    /// never deletes or relocates it. Crossing this line is shown to the user, who can quarantine
    /// the identity explicitly. On an 8 GB Mac 2 GiB is already three times the measured 675 MB
    /// driver cache.
    public static let identityBudgetBytes: Int64 = 2 * 1024 * 1024 * 1024
    public static let identityBudgetFiles = 50_000
}

/// A cooperative stop for a bounded cache measurement. A display refresh can replace a scan
/// before it finishes; the scan checks this between files so an old identity does not keep
/// walking a large cache beside the current one.
public final class VXCacheScanCancellation: @unchecked Sendable {
    private let lock = NSLock()
    private var cancelled = false

    public init() {}

    public func cancel() {
        lock.lock()
        cancelled = true
        lock.unlock()
    }

    public var isCancelled: Bool {
        lock.lock()
        defer { lock.unlock() }
        return cancelled
    }
}

public enum VXCache {
    public static let maximumFiles = VXCacheRetention.identityBudgetFiles

    private static func report(from read: RustBackend.CacheReportRead) -> VXCacheReport {
        VXCacheReport(bytes: read.bytes, files: read.files, reachedLimit: read.reachedLimit,
                      shadersBytes: read.shadersBytes, pipelinesBytes: read.pipelinesBytes,
                      libraryBytes: read.libraryBytes, earlyCount: read.earlyCount,
                      warmDoneCount: read.warmDoneCount, warmBadCount: read.warmBadCount,
                      warmFingerprint: read.warmFingerprint,
                      warmCurrentDoneCount: read.warmCurrentDoneCount,
                      warmCurrentBadCount: read.warmCurrentBadCount,
                      warmForeignCount: read.warmForeignCount,
                      warmMalformedCount: read.warmMalformedCount,
                      warmLedgerUnreadable: read.warmLedgerUnreadable,
                      prebuilt: read.prebuilt, prebuildPartial: read.prebuildPartial,
                      driverBytes: read.driverBytes, driverModified: read.driverModified,
                      libraryMapped: read.libraryMapped)
    }

    /// Reads the app-owned identity cache. Nothing is created here, and the shared D3DMetal
    /// cache is only measured when a driver URL is supplied. Passing `log` also reads the host
    /// library mapping line in the same Rust process.
    public static func report(cache: URL, driver: URL? = nil, limit: Int = maximumFiles,
                              libraryMapped: Bool? = nil,
                              runtimeFingerprint: String? = nil,
                              log: URL? = nil,
                              isCancelled: @escaping @Sendable () -> Bool = { false }) -> VXCacheReport {
        do {
            let read = try RustBackend.cacheReport(cache: cache, driver: driver, limit: limit,
                                                    libraryMapped: libraryMapped,
                                                    runtimeFingerprint: runtimeFingerprint,
                                                    log: log,
                                                    initiallyCancelled: isCancelled(),
                                                    cancelled: isCancelled)
            return report(from: read)
        } catch {
            return VXCacheReport(bytes: 0, files: 0, libraryMapped: libraryMapped,
                                 reportError: error.localizedDescription)
        }
    }

    /// The old prefix scan remains a fallback for a cache that predates the identity layout, and
    /// for readiness before a cache context can be built.
    public static func report(prefix: URL, limit: Int = maximumFiles) -> VXCacheReport {
        do {
            return report(from: try RustBackend.cacheReportPrefix(prefix: prefix, limit: limit))
        } catch {
            return VXCacheReport(bytes: 0, files: 0, reportError: error.localizedDescription)
        }
    }

    /// The runtime's own evidence that the host pipeline library mapped. Read the last 512 KiB so
    /// a long log does not become one allocation; nil means no such line has been seen.
    public static func libraryMapped(log: URL?) -> Bool? {
        guard let log else { return nil }
        do {
            return try RustBackend.libraryMapped(log: log)
        } catch {
            return nil
        }
    }
}

/// Run logs are small, but a checkout can accumulate years of them. Only logs older than two
/// weeks go, and the newest one always stays; a run of another VORTEX title is never pruned for being
/// past a count, and the runner never deletes a game file.
public enum VXSessionHygiene {
    public static let maximumAge: TimeInterval = 14 * 24 * 60 * 60

    public static func logs(in folder: URL, fileManager: FileManager = .default) -> [URL] {
        guard let entries = try? fileManager.contentsOfDirectory(at: folder, includingPropertiesForKeys: [.contentModificationDateKey],
                                                                  options: [.skipsHiddenFiles]) else { return [] }
        return entries.filter { $0.lastPathComponent.hasPrefix("run-") && $0.pathExtension == "log" }
    }

    public static func warmLogs(in folder: URL, fileManager: FileManager = .default) -> [URL] {
        guard let entries = try? fileManager.contentsOfDirectory(at: folder, includingPropertiesForKeys: [.contentModificationDateKey],
                                                                  options: [.skipsHiddenFiles]) else { return [] }
        return entries.filter { $0.lastPathComponent.hasPrefix("warm-") && $0.pathExtension == "log" }
    }

    @discardableResult
    public static func pruneWarmLogs(in folder: URL, olderThan age: TimeInterval = maximumAge,
                                     now: Date = Date(), fileManager: FileManager = .default) -> Int {
        let expired = expired(warmLogs(in: folder, fileManager: fileManager),
                              olderThan: age, now: now, fileManager: fileManager)
        var removed = 0
        for url in expired where (try? fileManager.removeItem(at: url)) != nil { removed += 1 }
        return removed
    }

    /// The logs that may go: anything older than `maximumAge`, except the newest log. A log with
    /// no readable date is old enough to remove, but still never the newest.
    public static func expired(_ logs: [URL], olderThan age: TimeInterval = maximumAge,
                               now: Date = Date(), fileManager: FileManager = .default) -> [URL] {
        let dated = logs.map { url -> (URL, Date) in
            let date = (try? url.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate ?? .distantPast
            return (url, date)
        }.sorted { $0.1 > $1.1 }
        guard dated.count > 1 else { return [] }
        let newest = dated[0].0
        let cutoff = now.addingTimeInterval(-age)
        return dated.compactMap { url, date in
            guard url != newest, date < cutoff else { return nil }
            return url
        }
    }

    @discardableResult
    public static func pruneLogs(in folder: URL, olderThan age: TimeInterval = maximumAge,
                                 now: Date = Date(), fileManager: FileManager = .default) -> Int {
        let expired = expired(logs(in: folder, fileManager: fileManager),
                              olderThan: age, now: now, fileManager: fileManager)
        var removed = 0
        for url in expired where (try? fileManager.removeItem(at: url)) != nil { removed += 1 }
        return removed
    }
}

// MARK: - Incremental log tail

/// Reads only what the runtime appended since the last poll. The first poll takes the head that
/// carries the build/console/backend markers and the latest window; later polls take the new
/// bytes alone, so a long run does not re-read a growing log every two seconds.
public struct VXLogTail: Sendable {
    public private(set) var head: String = ""
    public private(set) var lines: [String] = []
    /// The title asked the platform for its player. The request line scrolls out of the short
    /// display tail quickly on a verbose run, so it is latched as the bytes arrive.
    public private(set) var sawUserRequest = false
    private var offset: UInt64 = 0
    private var pending: String = ""
    private let lineLimit: Int

    public init(lineLimit: Int = 400) {
        self.lineLimit = max(40, lineLimit)
    }

    /// The newest lines, for the panel.
    public var tail: [String] { Array(lines.suffix(40)) }

    /// Returns the newly appended lines. A missing or truncated log resets the reader instead of
    /// pretending the old bytes are new.
    @discardableResult
    public mutating func poll(_ url: URL, fileManager: FileManager = .default) -> [String] {
        guard let attributes = try? fileManager.attributesOfItem(atPath: url.path),
              let size = (attributes[.size] as? NSNumber)?.uint64Value else { return [] }
        if size < offset {
            self = VXLogTail(lineLimit: lineLimit)
        }
        guard let handle = try? FileHandle(forReadingFrom: url) else { return [] }
        defer { try? handle.close() }
        let start: UInt64
        if head.isEmpty {
            let headLength = min(size, UInt64(128 << 10))
            try? handle.seek(toOffset: 0)
            head = String(decoding: (try? handle.read(upToCount: Int(headLength))) ?? Data(), as: UTF8.self)
            // Scan the part between the head and the tail too: a reader created late on a long
            // run must not miss the request just because the title logged a lot before it.
            start = size > UInt64(256 << 10) ? size - UInt64(256 << 10) : 0
            if start > headLength {
                try? handle.seek(toOffset: headLength)
                let middle = (try? handle.read(upToCount: Int(start - headLength))) ?? Data()
                latch(String(decoding: middle, as: UTF8.self))
            }
            latch(head)
        } else {
            start = offset
        }
        guard size > start else { offset = size; return [] }
        try? handle.seek(toOffset: start)
        let data = (try? handle.readToEnd()) ?? Data()
        offset = size
        let text = pending + String(decoding: data, as: UTF8.self)
        let complete = text.hasSuffix("\n")
        var parts = text.split(separator: "\n", omittingEmptySubsequences: false).map(String.init)
        pending = complete ? "" : (parts.popLast() ?? "")
        if complete, parts.last?.isEmpty == true { parts.removeLast() }
        let fresh = parts.filter { !$0.isEmpty }
        latch(fresh.joined(separator: "\n"))
        lines.append(contentsOf: fresh)
        if lines.count > lineLimit { lines.removeFirst(lines.count - lineLimit) }
        return fresh
    }

    private mutating func latch(_ text: String) {
        if text.contains("XUserAddAsync") { sawUserRequest = true }
    }
}
