import Foundation

// The measured, low-memory side of VORTEX. Everything here is either a switch documented by the
// runtime, a volume check, or a policy over the frame lines the runtime itself printed. Nothing
// predicts a frame rate: a run is evidence, and a change is kept only when two sides of an
// interleaved comparison disagree by more than the noise.

// MARK: - Switches

/// The extra switches the launcher applies for a small Mac. Every field is a documented VIctory
/// variable; a nil field is left unset, so the checkout's own profile stays the base. Values the
/// caller already put in the environment win, because `VXPlay` applies these with `setIfUnset`.
public struct VXTuning: Equatable, Sendable {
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
        // switches, so a measured difference can be attributed. The existing bundle remains the
        // default until a lever wins a comparable run.
        if let selected = lever ?? state.selectedLever {
            return selected.tuning(state: state, lowDetail: lowDetail)
        }
        if memoryGB > 8 {
            return VXTuning(pipelineAhead: state.pipelineAheadEnabled,
                            renderScale: state.renderScale, lowDetail: lowDetail,
                            ramLow: state.ramLow, ramFree: state.ramFree)
        }
        return VXTuning(textureHeapMB: 16, textureHeapSpare: 0, idleReleaseSeconds: 30,
                        shaderArena420MiB: true, writtenCache: true,
                        pipelineAhead: state.pipelineAheadEnabled,
                        renderScale: state.renderScale, lowDetail: lowDetail,
                        ramLow: state.ramLow, ramFree: state.ramFree)
    }

    /// The runtime's own low-detail draw set, measured on an M5 Air: 4,815 to 2,652 draws a frame
    /// for no frame-time gain there. It is an experiment offered to the user, never a default.
    public static let lowDetailDraws = "CascadeShadows,HairStrand,VisHair"

    /// Only the switches that are set, so a nil field cannot silently override the checkout.
    public var environment: [String: String] {
        var values: [String: String] = [:]
        if let textureHeapMB { values["VICTORY_TEXTURE_HEAP_MB"] = String(textureHeapMB) }
        if let textureHeapSpare { values["VICTORY_TEXTURE_HEAP_SPARE"] = String(textureHeapSpare) }
        if let idleReleaseSeconds { values["VICTORY_IDLE_RELEASE_S"] = String(idleReleaseSeconds) }
        if shaderArena420MiB { values["VICTORY_SHADER_ARENA_420MIB"] = "1" }
        if writtenCache { values["VICTORY_WRITTEN_CACHE"] = "1" }
        if pipelineAhead { values["VICTORY_PIPELINE_AHEAD"] = "1" }
        if lowDetail {
            values["VICTORY_LEAVE_OUT"] = Self.lowDetailDraws
            values["VICTORY_RENDER_SCALE"] = "0.5"
            values["VICTORY_UPSCALER"] = "6"
        } else if let renderScale {
            values["VICTORY_RENDER_SCALE"] = Self.scaleText(renderScale)
        }
        if let ramLow { values["VICTORY_RAM_LOW"] = Self.shareText(ramLow) }
        if let ramFree { values["VICTORY_RAM_FREE"] = Self.shareText(ramFree) }
        return values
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
        guard requested else { return .notRequested() }
        guard cacheApplied else { return .disabled("the identity cache is not active") }
        guard let manifest else { return .disabled("no recorded manifest exists for this identity") }
        guard manifest.version == VXManifest.schemaVersion else {
            return .disabled("the recorded manifest schema is not supported")
        }
        guard !manifest.truncated else { return .disabled("the recorded manifest is incomplete") }
        guard manifest.mode == mode else {
            return .disabled("the manifest is for \(manifest.mode), not \(mode)")
        }
        guard let warm else { return .disabled("no warm result exists for this manifest") }
        guard warm.state(for: manifest) == .warm else {
            return .disabled("the manifest is not completely warmed")
        }
        if cacheReport.prebuildPartial {
            return .disabled("the host pipeline prebuild is partial")
        }
        guard cacheReport.prebuilt else { return .disabled("the host pipeline prebuild is missing") }
        guard cacheReport.libraryBytes > 0 else { return .disabled("the host pipeline library is empty") }
        let mapped = libraryMapped ?? cacheReport.libraryMapped
        if mapped == false { return .disabled("the runtime refused the host pipeline library") }
        if let after = warm.hostLibraryBytesAfter, after > cacheReport.libraryBytes {
            return .disabled("the host pipeline library is older than the warm result")
        }
        guard let cacheURL else { return .disabled("the identity cache path is unavailable") }
        // A present-but-empty prebuilt list is not evidence: the runtime would ignore it or, worse,
        // ahead-compile every key that the prebuild was supposed to cover. Require at least one
        // runtime-shaped 32-hex key after the tag line, and a host library that still passes the
        // runtime's own seal, before the gate opens.
        let pipelines = cacheURL.appendingPathComponent("pipelines", isDirectory: true)
        let prebuiltIndex = pipelines.appendingPathComponent("prebuilt-pipelines.txt")
        guard VXPrebuildIndex.hasVerifiedKey(at: prebuiltIndex) else {
            return .disabled("the host pipeline prebuild has no verified keys")
        }
        let hostLibrary = pipelines.appendingPathComponent("host-pipelines.bin")
        guard VXPrebuildLibrary.verify(hostLibrary) else {
            return .disabled("the host pipeline library failed its seal check")
        }
        let pause = pauseFile(in: cacheURL)
        let environment = [
            "VICTORY_PIPELINE_AHEAD": "1",
            "VICTORY_PIPELINE_AHEAD_MAX": String(queueLimit),
            "VICTORY_PIPELINE_AHEAD_PAUSE_FILE": windowsPath(pause),
        ]
        return VXPipelineAheadDecision(status: .enabled,
                                       reason: "warm manifest and host pipeline library verified",
                                       queueLimit: queueLimit,
                                       pauseFile: pause,
                                       environment: environment)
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
        switch self {
        case .writtenCache:
            return VXTuning(writtenCache: true, renderScale: state.renderScale,
                            lowDetail: lowDetail, ramLow: state.ramLow, ramFree: state.ramFree,
                            lever: self)
        case .idleRelease:
            return VXTuning(idleReleaseSeconds: 30, renderScale: state.renderScale,
                            lowDetail: lowDetail, ramLow: state.ramLow, ramFree: state.ramFree,
                            lever: self)
        case .pipelineAhead:
            return VXTuning(pipelineAhead: true, renderScale: state.renderScale,
                            lowDetail: lowDetail, ramLow: state.ramLow, ramFree: state.ramFree,
                            lever: self)
        }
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
    /// so old evidence decodes; `VXABPolicy.rawReportWindows` falls back to `frames` when absent.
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
    /// Raw report windows for a run, falling back to the measured count for old evidence.
    public static func rawReportWindows(_ run: VXABRun) -> Int {
        run.rawFrameWindows ?? run.context?.frameSamples?.count ?? run.frames
    }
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
        // A title update starts a new comparison, and evidence from two VORTEX titles is never
        // pooled. Runs from an older build or title are kept as history but cannot be paired.
        // A run whose log carried no build marker does not get to choose the build.
        let latestTitle = titleID ?? allRuns.filter { !($0.titleID ?? "").isEmpty }
            .max { $0.startedAt < $1.startedAt }?.titleID
        let titled = latestTitle.map { title in allRuns.filter { $0.titleID == title } } ?? allRuns
        let knownBuild = titled.filter { !$0.build.isEmpty && $0.build != "unknown" }
            .max { $0.startedAt < $1.startedAt }?.build
        let runs = knownBuild.map { build in titled.filter { $0.build == build } } ?? titled
        let baseline = runs.filter(\.isBaseline)
        var candidate = runs.filter(\.isCandidate)
        // Low-detail is a different candidate configuration: only the latest candidate mode is
        // compared, so a toggle mid-series starts a new five-run set instead of pooling them.
        if let latestCandidateMode = candidate.max(by: { $0.startedAt < $1.startedAt })?.mode {
            candidate = candidate.filter { $0.mode == latestCandidateMode }
        }
        // Pipeline-ahead is a separate experiment. Unlike low-detail it does not change the mode
        // string, so a toggle mid-series would otherwise pool ahead-on and ahead-off candidates
        // and attribute both to one setting. Group by the actual status the launcher recorded,
        // not by the request: a requested-but-disabled gate did no ahead work and must not be
        // compared as if it had. Older runs without a status group together as unknown.
        let latestAhead = candidate.max(by: { $0.startedAt < $1.startedAt })?.pipelineAheadStatus
        candidate = candidate.filter { $0.pipelineAheadStatus == latestAhead }
        // A full-profile A/B must not pool a single-lever experiment or two different profiles.
        // The candidate's latest profile/switch set selects the series; every baseline and
        // candidate must then match it exactly.
        if let latestProfile = candidate.max(by: { $0.startedAt < $1.startedAt })?.profile {
            candidate = candidate.filter { $0.profile == latestProfile }
        }
        if let latestConfiguration = candidate.max(by: { $0.startedAt < $1.startedAt })?.configurationSummary {
            candidate = candidate.filter { $0.configurationSummary == latestConfiguration }
        }
        let required = minimumRuns
        guard baseline.count >= required, candidate.count >= required else {
            return VXABEvaluation(verdict: .needMoreRuns, baselineRuns: baseline.count,
                                  candidateRuns: candidate.count, requiredRuns: required,
                                  p50DeltaPercent: 0, intervalLowPercent: 0, intervalHighPercent: 0,
                                  reasons: [])
        }
        var reasons: [String] = []
        var warnings: [String] = []
        let all = baseline + candidate
        // The checkout side is the untouched control. It can never have run with the prepared
        // pipeline-ahead gate enabled; a run that did is not a valid baseline.
        if baseline.contains(where: { $0.pipelineAheadStatus == "enabled" }) {
            reasons.append("a checkout run had pipeline-ahead enabled")
        }
        if baseline.contains(where: { $0.lever != nil || !($0.leverSwitches ?? []).isEmpty }) {
            reasons.append("a checkout run enabled a candidate lever or switch")
        }
        if baseline.contains(where: { $0.profile != "checkout-default" }) {
            reasons.append("a checkout run used a non-default profile")
        }
        if candidate.contains(where: { $0.lever != nil }) {
            reasons.append("a candidate is a single-lever run; the profile A/B keeps that experiment separate")
        }
        let candidateConfigurations = Set(candidate.map(\.configurationSummary))
        if candidateConfigurations.count > 1 {
            reasons.append("candidate configurations differ; the profile A/B cannot attribute a result to one profile")
        }
        // A cold run compiles and creates pipelines that a warm run reuses. Comparing one to the
        // other measures the cache state, not the profile, so the two are never pooled.
        let cacheStates = Set(all.compactMap(\.cacheState))
        if all.contains(where: { $0.cacheApplied != true }) {
            reasons.append("the per-identity cache was not active for every run")
        }
        if all.contains(where: { $0.cacheState == nil }) {
            reasons.append("cache state was not recorded for every run")
        } else if cacheStates.count > 1 {
            reasons.append("cache states differ (\(cacheStates.map(\.rawValue).sorted().joined(separator: ", "))); compare like for like")
        }
        let cacheIdentities = Set(all.compactMap(\.effectiveCacheIdentity))
        if all.contains(where: { $0.effectiveCacheIdentity == nil }) {
            reasons.append("cache identity was not recorded for every run")
        } else if cacheIdentities.count > 1 {
            reasons.append("cache identities differ; the two sides used different runtime/cache identities")
        }
        let manifests = all.compactMap { $0.context?.manifest?.fingerprint }
        if manifests.count != all.count {
            reasons.append("a pipeline-manifest fingerprint was not recorded for every run")
        } else {
            let baselineManifests = Set(baseline.compactMap { $0.context?.manifest?.fingerprint })
            let candidateManifests = Set(candidate.compactMap { $0.context?.manifest?.fingerprint })
            if baselineManifests.count > 1 || candidateManifests.count > 1 {
                reasons.append("pipeline-manifest fingerprints changed within a side")
            }
        }
        let warmups = Set(all.compactMap { $0.context?.frameSummary?.skippedWarmupFrames })
        if all.contains(where: { $0.context?.frameSummary == nil }) {
            reasons.append("warm-up exclusion was not recorded for every run")
        } else if warmups.count > 1 {
            reasons.append("warm-up exclusions differ; the percentages cannot be compared")
        }
        // Draw counts remain a workload proxy, but a recorded scene is the direct evidence. An
        // unrecorded scene is not silently treated as gameplay.
        let scenes = Set(all.compactMap(\.scene).filter(\.isKnown))
        if all.contains(where: { $0.scene == nil || $0.scene?.isKnown != true }) {
            reasons.append("scene was not recorded for every run (gameplay, menu, loading or other)")
        } else if scenes.count > 1 {
            reasons.append("scenes differ (\(scenes.map(\.rawValue).sorted().joined(separator: ", "))); the runs are not comparable")
        }
        if all.contains(where: { rawReportWindows($0) < minimumFramesPerRun }) {
            reasons.append("a run has fewer than \(minimumFramesPerRun) raw report windows (warm-up included)")
        }
        if all.contains(where: { ($0.durationSeconds ?? 0) < minimumRunSeconds }) {
            reasons.append("a run is shorter than \(Int(minimumRunSeconds / 60)) minutes of wall clock")
        }
        if all.contains(where: { !$0.p50MS.isFinite || $0.p50MS <= 0 || $0.p95MS <= 0 }) {
            reasons.append("a run has no positive frame time")
        }
        // The protocol alternates the sides (A B A B, or A B B A). Five runs of one side in a
        // row let a fanless Mac's heat stand in for the change, so the newest ten runs must not
        // hold such a block.
        let ordered = (baseline + candidate)
            .sorted { $0.startedAt < $1.startedAt }
            .suffix(2 * minimumRuns)
        var longestRun = 0
        var streak = 0
        var previous: Bool?
        for run in ordered {
            let side = run.isBaseline
            streak = side == previous ? streak + 1 : 1
            previous = side
            longestRun = max(longestRun, streak)
        }
        if longestRun > 2 {
            reasons.append("the two sides were not alternated; a block of runs lets the Mac's heat bias the result")
        }
        let baselineDraws = median(baseline.map { Double($0.draws) })
        let candidateDraws = median(candidate.map { Double($0.draws) })
        let tolerance = all.contains(where: \.isLowDetail) ? lowDetailDrawsTolerance : drawsTolerance
        if baselineDraws <= 0 || candidateDraws <= 0 {
            reasons.append("draw workload was not recorded for both sides; the scenes cannot be proven equivalent")
        } else {
            let difference = abs(candidateDraws - baselineDraws) / baselineDraws
            if difference > tolerance {
                reasons.append(String(format: "draw counts differ by %.0f%%; the scenes are not comparable",
                                      difference * 100))
            }
        }
        guard reasons.isEmpty else {
            return VXABEvaluation(verdict: .invalid, baselineRuns: baseline.count,
                                  candidateRuns: candidate.count, requiredRuns: required,
                                  p50DeltaPercent: 0, intervalLowPercent: 0, intervalHighPercent: 0,
                                  reasons: reasons, warnings: warnings)
        }

        let baselineP50 = baseline.map(\.p50MS)
        let candidateP50 = candidate.map(\.p50MS)
        let baseMedian = median(baselineP50)
        let candidateMedian = median(candidateP50)
        let delta = baseMedian > 0 ? (candidateMedian - baseMedian) / baseMedian * 100 : 0
        let baselineP99 = baseline.compactMap(\.p99MS)
        let candidateP99 = candidate.compactMap(\.p99MS)
        let p99Delta: Double? = {
            guard !baselineP99.isEmpty, !candidateP99.isEmpty else { return nil }
            let base = median(baselineP99)
            let candidate = median(candidateP99)
            guard base > 0 else { return nil }
            return (candidate - base) / base * 100
        }()
        let baselineRSS = baseline.compactMap(\.peakResidentMB)
        let candidateRSS = candidate.compactMap(\.peakResidentMB)
        let rssDelta: Double? = {
            guard let base = baselineRSS.max(), base > 0, let candidate = candidateRSS.max() else { return nil }
            return (candidate - base) / base * 100
        }()
        let baselineStartup = baseline.compactMap(\.timeToFirstFrameSeconds)
        let candidateStartup = candidate.compactMap(\.timeToFirstFrameSeconds)
        let startupDelta: Double? = {
            guard !baselineStartup.isEmpty, !candidateStartup.isEmpty else { return nil }
            let base = median(baselineStartup)
            guard base > 0 else { return nil }
            return (median(candidateStartup) - base) / base * 100
        }()
        if p99Delta == nil {
            warnings.append("p99 is unavailable for both sides; the verdict uses p50 only")
        }
        if all.contains(where: { $0.context?.system?.gpuUtilizationPercent == nil }) {
            warnings.append("GPU utilisation was not measured; GPU time per report window is separate evidence")
        }
        let interval = bootstrapInterval(baselineP50, candidateP50)
        let verdict: VXABVerdict
        if interval.low <= 0, interval.high >= 0 {
            verdict = .noMeasuredDifference
        } else if abs(delta) < minimumDeltaPercent {
            verdict = .noMeasuredDifference
        } else if delta < 0 {
            verdict = .candidateFaster
        } else {
            verdict = .candidateSlower
        }
        return VXABEvaluation(verdict: verdict, baselineRuns: baseline.count,
                              candidateRuns: candidate.count, requiredRuns: required,
                              p50DeltaPercent: delta, p99DeltaPercent: p99Delta,
                              peakRSSDeltaPercent: rssDelta, startupDeltaPercent: startupDelta,
                              scene: scenes.first, cacheState: cacheStates.first,
                              intervalLowPercent: interval.low,
                              intervalHighPercent: interval.high, reasons: [], warnings: warnings)
    }

    /// Resamples each side's run medians, 2,000 times with a fixed seed, so the same evidence
    /// always gives the same interval; nothing here reaches for a random system source.
    static func bootstrapInterval(_ baseline: [Double], _ candidate: [Double]) -> (low: Double, high: Double) {
        guard !baseline.isEmpty, !candidate.isEmpty else { return (0, 0) }
        var generator = SplitMix64(seed: 0x5EED_1234_ABCD_9876)
        var differences: [Double] = []
        differences.reserveCapacity(bootstrapIterations)
        for _ in 0..<bootstrapIterations {
            let base = resample(baseline, using: &generator)
            let candidateSample = resample(candidate, using: &generator)
            let baseMedian = median(base)
            differences.append(baseMedian > 0 ? (median(candidateSample) - baseMedian) / baseMedian * 100 : 0)
        }
        differences.sort()
        let low = percentile(differences, 0.025)
        let high = percentile(differences, 0.975)
        return (low, high)
    }

    private static func resample(_ values: [Double], using generator: inout SplitMix64) -> [Double] {
        guard !values.isEmpty else { return [] }
        return (0..<values.count).map { _ in values[generator.index(values.count)] }
    }

    /// The lower median, the same frame the frame summary reports.
    static func median(_ values: [Double]) -> Double {
        guard !values.isEmpty else { return 0 }
        let sorted = values.sorted()
        return sorted[(sorted.count - 1) / 2]
    }

    static func percentile(_ sorted: [Double], _ fraction: Double) -> Double {
        guard !sorted.isEmpty else { return 0 }
        let rank = Int((fraction * Double(sorted.count)).rounded(.up)) - 1
        return sorted[min(max(rank, 0), sorted.count - 1)]
    }
}

/// A seeded generator, so a comparison's interval is reproducible in a test and on a rerun.
struct SplitMix64 {
    private var state: UInt64

    init(seed: UInt64) { state = seed }

    mutating func next() -> UInt64 {
        state &+= 0x9E37_79B9_7F4A_7C15
        var value = state
        value = (value ^ (value >> 30)) &* 0xBF58_476D_1CE4_E5B9
        value = (value ^ (value >> 27)) &* 0x94D0_49BB_1331_11EB
        return value ^ (value >> 31)
    }

    mutating func index(_ upper: Int) -> Int {
        guard upper > 0 else { return 0 }
        return Int(next() % UInt64(upper))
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
        if state.resolutionLocked {
            return .locked("a lowered render scale did not improve the measured frame time on this Mac")
        }
        let measured = samples.filter { $0.frameTimeMS > 0 }
        guard measured.count >= minimumWindowFrames else {
            return .hold("fewer than \(minimumWindowFrames) measured frames")
        }
        let medianFrame = VXABPolicy.median(measured.map(\.frameTimeMS))
        guard medianFrame > targetFrameMS else {
            return .hold(String(format: "the median is %.1f ms, at or above 30 fps", medianFrame))
        }
        let gpuShare = medianFrame > 0 ? VXABPolicy.median(measured.map(\.gpuMS)) / medianFrame : 0
        guard gpuShare >= gpuShareThreshold else {
            return .hold(String(format: "only %.0f%% of the frame is GPU work, so fewer pixels cannot help",
                                gpuShare * 100))
        }
        let current = currentScale ?? defaultScale
        guard current > floorScale else {
            return .hold("the render scale is already at its \(VXTuning.scaleText(floorScale)) floor")
        }
        return .lower(floorScale, String(format: "the frame is GPU-bound (%.0f%% GPU) and its median is %.1f ms",
                                         gpuShare * 100, medianFrame))
    }
}

// MARK: - Pressure watchdog

/// The runtime's own host-GPU failure lines. The GPU is not the title: an allocator failure in
/// the title must not be reported as a GPU stop, and the queue stop that follows an out-of-memory
/// error must not replace its cause.
public enum VXGPUFailure: Equatable, Sendable {
    case outOfMemory
    case stoppedQueue

    public init?(logText: String) {
        if logText.contains("kIOGPUCommandBufferCallbackErrorOutOfMemory")
            || (logText.contains("MTL4CommandQueueErrorDomain")
                && logText.contains("Insufficient Memory")) {
            self = .outOfMemory
        } else if logText.contains("host GPU failure")
            || logText.contains("host queue stopped running work") {
            self = .stoppedQueue
        } else {
            return nil
        }
    }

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

    public init(logText: String, titleExit: String?) {
        let text = logText
        let gpu = VXGPUFailure(logText: text)
        outOfMemory = text.contains("OutOfMemory") || text.contains("out of memory")
            || text.contains("out-of-memory") || gpu == .outOfMemory
        stoppedQueue = text.contains("host queue stopped running work") || gpu == .stoppedQueue
        // The runtime names `crashes.log` at start-up on a healthy run; only an actual unhandled
        // exception (or a fatal report) marks the run as crashed.
        crashed = text.contains("unhandled exception") || text.contains("fatal error")
        self.titleExit = titleExit
    }

    public init(outOfMemory: Bool, stoppedQueue: Bool, crashed: Bool, titleExit: String?) {
        self.outOfMemory = outOfMemory
        self.stoppedQueue = stoppedQueue
        self.crashed = crashed
        self.titleExit = titleExit
    }

    public var isClean: Bool {
        !outOfMemory && !stoppedQueue && !crashed && (titleExit == nil || titleExit == "0")
    }
}

public enum VXGPUBudgetLadder {
    public static let rungs = [2_560, 3_072, 4_096]

    /// The lowest budget the launcher will persist: 2,048 MB is documented to stop this title,
    /// so no automatic path may step below this rung.
    public static let floor = 2_560

    public static func advance(_ current: Int) -> Int {
        guard let index = rungs.firstIndex(of: current), index + 1 < rungs.count else { return current }
        return rungs[index + 1]
    }

    /// One rung down, snapping an off-rung value (for example 3,584) to the next rung so the
    /// ladder never persists a budget it cannot climb back from.
    public static func regress(_ current: Int?) -> Int? {
        guard let current else { return nil }
        if let index = rungs.firstIndex(of: current) {
            return index > 0 ? rungs[index - 1] : current
        }
        return rungs.last(where: { $0 < current }) ?? floor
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
        var reasons: [String] = []
        let all = baseline + candidate
        let cacheStates = Set(all.compactMap(\.cacheState))
        if all.contains(where: { $0.cacheApplied != true }) {
            reasons.append("the per-identity cache was not active for every run")
        }
        if all.contains(where: { $0.cacheState == nil }) {
            reasons.append("cache state was not recorded for every run")
        } else if cacheStates.count > 1 {
            reasons.append("cache states differ; a cold run cannot be compared with a warm one")
        }
        let cacheIdentities = Set(all.compactMap(\.effectiveCacheIdentity))
        if all.contains(where: { $0.effectiveCacheIdentity == nil }) {
            reasons.append("cache identity was not recorded for every run")
        } else if cacheIdentities.count > 1 {
            reasons.append("cache identities differ")
        }
        let manifests = all.compactMap { $0.context?.manifest?.fingerprint }
        if manifests.count != all.count {
            reasons.append("a pipeline-manifest fingerprint was not recorded for every run")
        } else {
            let baselineManifests = Set(baseline.compactMap { $0.context?.manifest?.fingerprint })
            let candidateManifests = Set(candidate.compactMap { $0.context?.manifest?.fingerprint })
            if baselineManifests.count > 1 || candidateManifests.count > 1 {
                reasons.append("pipeline-manifest fingerprints changed within a side")
            }
        }
        let warmups = Set(all.compactMap { $0.context?.frameSummary?.skippedWarmupFrames })
        if all.contains(where: { $0.context?.frameSummary == nil }) {
            reasons.append("warm-up exclusion was not recorded for every run")
        } else if warmups.count > 1 {
            reasons.append("warm-up exclusions differ")
        }
        let scenes = Set(all.compactMap(\.scene).filter(\.isKnown))
        if all.contains(where: { $0.scene == nil || $0.scene?.isKnown != true }) {
            reasons.append("scene was not recorded for every run")
        } else if scenes.count > 1 {
            reasons.append("scenes differ; the runs are not comparable")
        }
        let baselineLevers = Set(baseline.compactMap(\.lever).filter { !$0.isEmpty })
        let candidateLevers = Set(candidate.compactMap(\.lever).filter { !$0.isEmpty })
        if baseline.isEmpty || candidate.isEmpty { reasons.append("both sides need a run") }
        if !baselineLevers.isEmpty { reasons.append("baseline runs name a lever") }
        if baseline.contains(where: { !($0.leverSwitches ?? []).isEmpty }) {
            reasons.append("baseline runs set a candidate switch")
        }
        if baseline.contains(where: { $0.profile != "checkout-default" }) {
            reasons.append("baseline runs used a non-default profile")
        }
        if Set(candidate.map(\.profile)).count > 1 {
            reasons.append("candidate profiles differ; the lever cannot be attributed")
        }
        if candidateLevers.count != 1 { reasons.append("candidate must name exactly one lever") }
        let candidateSwitchSets = candidate.map { Set($0.leverSwitches ?? []) }
        if candidateSwitchSets.contains(where: \.isEmpty) {
            reasons.append("candidate has no switch evidence")
        } else if Set(candidateSwitchSets).count != 1 || (candidateSwitchSets.first?.count ?? 0) != 1 {
            reasons.append("every candidate run must set the same single environment switch")
        }
        if let first = baseline.first {
            if first.draws <= 0 {
                reasons.append("baseline draw workload was not recorded")
            }
            let mismatched = (baseline + candidate).contains { run in
                run.build != first.build || run.titleID != first.titleID
                    || (run.cacheIdentity != nil && first.cacheIdentity != nil && run.cacheIdentity != first.cacheIdentity)
                    || abs(run.draws - first.draws) > max(1, first.draws / 10)
                    || abs(run.frames - first.frames) > max(1, first.frames / 10)
            }
            if mismatched { reasons.append("build, title, cache, draws or frame reports differ") }
            if all.contains(where: { $0.durationSeconds == nil }) {
                reasons.append("a run has no recorded wall-clock duration")
            } else if let short = (baseline + candidate).first(where: { ($0.durationSeconds ?? 0) < 60 }) {
                reasons.append("run \(short.id.uuidString) is shorter than 60 seconds")
            }
            if all.contains(where: { VXABPolicy.rawReportWindows($0) < VXABPolicy.minimumFramesPerRun }) {
                reasons.append("a run has fewer than \(VXABPolicy.minimumFramesPerRun) raw report windows")
            }
        }
        let baselineP50 = median(baseline.map(\.p50MS))
        let candidateP50 = median(candidate.map(\.p50MS))
        let p50Delta = baselineP50 > 0 ? (baselineP50 - candidateP50) / baselineP50 * 100 : 0
        let baselineRSS = baseline.compactMap(\.peakResidentMB).max()
        let candidateRSS = candidate.compactMap(\.peakResidentMB).max()
        let rssDelta: Double? = {
            guard let baselineRSS, baselineRSS > 0, let candidateRSS else { return nil }
            return (baselineRSS - candidateRSS) / baselineRSS * 100
        }()
        let baselinePressure = baseline.compactMap(\.pressureEvents).max()
        let candidatePressure = candidate.compactMap(\.pressureEvents).max()
        let pressureDelta: Int? = {
            guard let baselinePressure, let candidatePressure else { return nil }
            return baselinePressure - candidatePressure
        }()
        if p50Delta < -maximumFrameRegressionPercent {
            reasons.append("p50 frame time regressed by \(String(format: "%.1f", -p50Delta))%")
        }
        if let pressureDelta, pressureDelta < 0 {
            reasons.append("memory pressure increased by \(abs(pressureDelta)) event(s)")
        }
        let rssImproved = (rssDelta ?? 0) >= minimumRSSImprovementPercent
        let pressureImproved = (pressureDelta ?? 0) > 0
        if !rssImproved && !pressureImproved {
            reasons.append("no measured memory or pressure improvement")
        }
        let verdict: VXABVerdict
        if !reasons.isEmpty {
            verdict = .invalid
        } else if baseline.count < minimumRuns || candidate.count < minimumRuns {
            verdict = .needMoreRuns
        } else if p50Delta <= maximumFrameRegressionPercent && (rssImproved || pressureImproved) {
            verdict = .candidateFaster
        } else {
            verdict = .noMeasuredDifference
        }
        return VXSingleLeverEvaluation(verdict: verdict, baselineRuns: baseline.count,
                                       candidateRuns: candidate.count, p50DeltaPercent: p50Delta,
                                       peakRSSDeltaPercent: rssDelta, pressureDelta: pressureDelta,
                                       reasons: reasons)
    }

    private static func median(_ values: [Double]) -> Double {
        let sorted = values.sorted()
        guard !sorted.isEmpty else { return 0 }
        return sorted[sorted.count / 2]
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

    /// A clean run counts towards the budget ladder; an out-of-memory stop steps the budget back.
    public mutating func recordRun(signals: VXRunSignals, ladderEnabled: Bool) {
        if signals.isClean {
            cleanRuns += 1
            guard ladderEnabled, cleanRuns >= 2 else { return }
            gpuBudgetMB = VXGPUBudgetLadder.advance(gpuBudgetMB ?? 2_560)
            cleanRuns = 0
        } else {
            cleanRuns = 0
            // Only a ladder the user enabled may rewrite the stored budget; an explicit
            // environment budget or another Mac's measured set is not ours to lower.
            if ladderEnabled, signals.outOfMemory || signals.stoppedQueue {
                gpuBudgetMB = VXGPUBudgetLadder.regress(gpuBudgetMB ?? 2_560)
            }
        }
    }

    /// One finished run, applied in one serialized place: the A/B evidence, the opt-in governor,
    /// the ceiling probe's one-shot life, and the ladder. `samples` is the runtime's own frame
    /// report, parsed once by the caller.
    public mutating func recordReport(_ run: VXABRun?, samples: [VXFrameSample], signals: VXRunSignals,
                                      optimised: Bool, ceilingProbe wasCeilingProbe: Bool,
                                      plannedBudget: Int, ladderRequested: Bool) {
        // Only a completed run is evidence. An out-of-memory stop or a crash printed frame lines
        // too, but the scene did not finish, so it cannot be one of the protocol's five runs.
        // The ceiling probe is explicit (a failed probe may have no summary at all).
        if let run, signals.isClean, !wasCeilingProbe {
            record(run)
            if optimised, resolutionGovernorEnabled, run.frames >= 120 {
                settleResolution(p50MS: run.p50MS)
                if renderScale == nil, !resolutionLocked {
                    let measured = Array(samples.dropFirst(60))
                    let decision = VXResolutionGovernor.decide(samples: measured, currentScale: nil, state: self)
                    if case .lower(let scale, _) = decision {
                        renderScale = scale
                        renderScaleReferenceP50 = run.p50MS
                    }
                }
            }
        }
        if wasCeilingProbe { ceilingProbe = false }
        // A black-screen diagnostic is not a performance run: it neither advances nor regresses
        // the budget ladder, and its clean exit says nothing about a normal launch.
        if optimised, !wasCeilingProbe {
            // Seed from what this launch actually used, so enabling the ladder on a larger Mac
            // can never step its budget down to the 8 GB rung.
            if (ladderEnabled || ladderRequested), gpuBudgetMB == nil, plannedBudget > 0 {
                gpuBudgetMB = plannedBudget
            }
            recordRun(signals: signals, ladderEnabled: ladderEnabled || ladderRequested)
        }
    }

    /// macOS memory pressure: raise the thresholds the runtime gives host textures up at, and at
    /// the second event lower the GPU budget one step, once, never below the 2,560 MB floor that
    /// 2,048 MB is documented to fail below. These are the documented 0.20/0.26 thresholds that
    /// lowered a 24 GB Mac's wired peak; they leave more headroom on 8 GB.
    public mutating func recordPressure() {
        pressureEvents += 1
        ramLow = 0.20
        ramFree = 0.26
        if pressureEvents == 2, let budget = gpuBudgetMB, budget > VXGPUBudgetLadder.floor {
            gpuBudgetMB = max(VXGPUBudgetLadder.floor, VXGPUBudgetLadder.regress(budget) ?? VXGPUBudgetLadder.floor)
        }
    }

    /// After a run at a lowered scale: keep it only when the median improved by at least 5 %,
    /// otherwise return to the title's own scale and lock the lever for this Mac.
    public mutating func settleResolution(p50MS: Double) {
        guard let reference = renderScaleReferenceP50, reference > 0, p50MS > 0 else { return }
        let gain = (reference - p50MS) / reference
        if gain < VXResolutionGovernor.minimumGain {
            renderScale = nil
            renderScaleReferenceP50 = nil
            resolutionLocked = true
        } else {
            // The experiment answered once; a later hot run must not undo a measured gain.
            renderScaleReferenceP50 = nil
        }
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
        let dumpValues = values(of: existingAncestor(dump, fileManager: fileManager), fileManager: fileManager)
        let cacheValues = values(of: existingAncestor(cache, fileManager: fileManager), fileManager: fileManager)
        let sameVolume = dumpValues.volume == nil || cacheValues.volume == nil
            ? true : dumpValues.volume == cacheValues.volume
        return VXStorageReport(sameVolume: sameVolume,
                               dumpLocal: dumpValues.local ?? true,
                               cacheLocal: cacheValues.local ?? true,
                               freeGB: Int((dumpValues.free ?? 0) / (1 << 30)),
                               freeKnown: dumpValues.free != nil,
                               dumpVolume: dumpValues.name,
                               cacheVolume: cacheValues.name)
    }

    private static func values(of url: URL, fileManager: FileManager) -> (name: String?, volume: String?, local: Bool?, free: Int64?) {
        guard let values = try? url.resourceValues(forKeys: [.volumeNameKey, .volumeURLKey,
                                                             .volumeIsLocalKey,
                                                             .volumeAvailableCapacityForImportantUsageKey]) else {
            return (nil, nil, nil, nil)
        }
        return (values.volumeName, values.volume?.standardizedFileURL.path,
                values.volumeIsLocal, values.volumeAvailableCapacityForImportantUsage)
    }

    private static func existingAncestor(_ url: URL, fileManager: FileManager) -> URL {
        var candidate = url.standardizedFileURL
        while !fileManager.fileExists(atPath: candidate.path) {
            let parent = candidate.deletingLastPathComponent()
            if parent.path == candidate.path { break }
            candidate = parent
        }
        return candidate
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
                libraryMapped: Bool? = nil) {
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
    }

    public var isCold: Bool { files == 0 }

    public var isOverRetentionBudget: Bool {
        bytes > VXCacheRetention.identityBudgetBytes || files >= VXCacheRetention.identityBudgetFiles
    }

    public var cacheState: VXCacheCondition {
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

    /// Reads the app-owned identity cache. Nothing is created here, and the shared D3DMetal
    /// cache is only measured when a driver URL is supplied.
    public static func report(cache: URL, driver: URL? = nil, limit: Int = maximumFiles,
                              libraryMapped: Bool? = nil,
                              runtimeFingerprint: String? = nil,
                              fileManager: FileManager = .default,
                              isCancelled: @Sendable () -> Bool = { false }) -> VXCacheReport {
        var report = VXCacheReport(bytes: 0, files: 0, libraryMapped: libraryMapped)
        let root = cache.standardizedFileURL
        let rootPrefix = root.path.hasSuffix("/") ? root.path : root.path + "/"
        var records: [String: URL] = [:]
        if let enumerator = fileManager.enumerator(at: root,
                                                   includingPropertiesForKeys: [.totalFileAllocatedSizeKey,
                                                                                .fileSizeKey,
                                                                                .isRegularFileKey],
                                                   options: [.skipsHiddenFiles]) {
            for case let file as URL in enumerator {
                if isCancelled() { return report }
                guard report.files < limit else {
                    report.reachedLimit = true
                    break
                }
                guard let values = try? file.resourceValues(forKeys: [.totalFileAllocatedSizeKey,
                                                                     .fileSizeKey,
                                                                     .isRegularFileKey]),
                      values.isRegularFile == true else { continue }
                let size = Int64(values.totalFileAllocatedSize ?? values.fileSize ?? 0)
                report.bytes += size
                report.files += 1

                let path = file.standardizedFileURL.path
                let relative = path.hasPrefix(rootPrefix) ? String(path.dropFirst(rootPrefix.count)) : file.lastPathComponent
                if relative.hasPrefix("shaders/") { report.shadersBytes += size }
                if relative.hasPrefix("pipelines/") {
                    report.pipelinesBytes += size
                    switch relative {
                    case "pipelines/host-pipelines.bin": report.libraryBytes = size
                    case "pipelines/early-pipelines.txt": records[relative] = file
                    case "pipelines/warm-done.txt": records[relative] = file
                    case "pipelines/warm-bad.txt": records[relative] = file
                    case "pipelines/prebuilt-pipelines.txt": report.prebuilt = true
                    case "pipelines/prebuild-partial.txt": report.prebuildPartial = true
                    default: break
                    }
                }
            }
        }
        report.earlyCount = lineCount(records["pipelines/early-pipelines.txt"], fileManager: fileManager)
        report.warmDoneCount = lineCount(records["pipelines/warm-done.txt"], fileManager: fileManager)
        report.warmBadCount = lineCount(records["pipelines/warm-bad.txt"], fileManager: fileManager)
        if let runtimeFingerprint, !runtimeFingerprint.isEmpty {
            let ledger = VXWarmLedger.read(cache: root, fingerprint: runtimeFingerprint,
                                           fileManager: fileManager)
            report.warmFingerprint = runtimeFingerprint
            report.warmCurrentDoneCount = ledger.currentDone
            report.warmCurrentBadCount = ledger.currentBad
            report.warmForeignCount = ledger.foreign
            report.warmMalformedCount = ledger.malformed
            report.warmLedgerUnreadable = ledger.unreadable
        }
        if report.prebuilt == false {
            report.prebuilt = fileManager.fileExists(atPath: root.appendingPathComponent("pipelines/prebuilt-pipelines.txt").path)
        }
        // Check the marker explicitly as well: a bounded scan might stop before its directory
        // entry, and any marker still means the index is not a complete-manifest claim.
        if !report.prebuildPartial {
            report.prebuildPartial = VXPrebuildPartialMarker.isPresent(cache: root, fileManager: fileManager)
        }
        // An empty or malformed list is not a prebuild. The gate checks this separately; the
        // panel and cache-state line must not call an empty file "present" either.
        if report.prebuilt {
            report.prebuilt = VXPrebuildIndex.hasVerifiedKey(at: root.appendingPathComponent("pipelines/prebuilt-pipelines.txt"))
        }
        // A partial marker wins over a present index. The index can list keys the library held
        // before this run, so its presence alone is not evidence that the selected manifest is
        // fully prepared.
        if report.prebuildPartial {
            report.prebuilt = false
        }
        if let driver {
            let measured = measure(driver, limit: limit, fileManager: fileManager,
                                   isCancelled: isCancelled)
            report.driverBytes = measured.bytes
            report.driverModified = measured.modified
        }
        return report
    }

    /// The D3DMetal cache is a directory keyed by executable name. A single file is accepted too,
    /// so the report remains usable with an explicit cache file in a test or a future runtime.
    private static func measure(_ url: URL, limit: Int,
                                fileManager: FileManager,
                                isCancelled: @Sendable () -> Bool = { false }) -> (bytes: Int64, modified: Date?) {
        guard fileManager.fileExists(atPath: url.path) else { return (0, nil) }
        var bytes: Int64 = 0
        var files = 0
        var modified: Date?
        let keys: [URLResourceKey] = [.totalFileAllocatedSizeKey, .fileSizeKey,
                                      .isRegularFileKey, .contentModificationDateKey]
        if let enumerator = fileManager.enumerator(at: url,
                                                   includingPropertiesForKeys: keys,
                                                   options: [.skipsHiddenFiles]) {
            for case let file as URL in enumerator {
                if isCancelled() { break }
                guard files < limit else { break }
                guard let values = try? file.resourceValues(forKeys: Set(keys)),
                      values.isRegularFile == true else { continue }
                files += 1
                bytes += Int64(values.totalFileAllocatedSize ?? values.fileSize ?? 0)
                if let date = values.contentModificationDate,
                   modified == nil || date > modified! { modified = date }
            }
        } else if let values = try? url.resourceValues(forKeys: Set(keys)) {
            bytes = Int64(values.totalFileAllocatedSize ?? values.fileSize ?? 0)
            modified = values.contentModificationDate
        }
        return (bytes, modified)
    }

    /// The old prefix scan remains a fallback for a cache that predates the identity layout, and
    /// for readiness before a cache context can be built.
    public static func report(prefix: URL, limit: Int = maximumFiles,
                              fileManager: FileManager = .default) -> VXCacheReport {
        let users = prefix.appendingPathComponent("drive_c/users")
        guard let accounts = try? fileManager.contentsOfDirectory(at: users, includingPropertiesForKeys: nil) else {
            return VXCacheReport(bytes: 0, files: 0)
        }
        var best = VXCacheReport(bytes: 0, files: 0)
        for account in accounts {
            let cache = account.appendingPathComponent("AppData/Local/victory/cache")
            let candidate = report(cache: cache, limit: limit, fileManager: fileManager)
            if candidate.bytes > best.bytes { best = candidate }
        }
        return best
    }

    /// The runtime's own evidence that the host pipeline library mapped. Read the last 512 KiB so
    /// a long log does not become one allocation; nil means no such line has been seen.
    public static func libraryMapped(log: URL?, fileManager: FileManager = .default) -> Bool? {
        guard let log,
              let size = try? log.resourceValues(forKeys: [.fileSizeKey]).fileSize,
              let handle = try? FileHandle(forReadingFrom: log) else { return nil }
        defer { try? handle.close() }
        let offset = max(0, size - 512 * 1_024)
        try? handle.seek(toOffset: UInt64(offset))
        guard let data = try? handle.readToEnd(),
              let text = String(data: data, encoding: .utf8) else { return nil }
        for line in text.split(whereSeparator: \.isNewline).reversed() {
            let lower = line.lowercased()
            if lower.contains("host pipeline library rejected") { return false }
            if lower.contains("host pipeline library loaded") {
                return lower.contains("mapped=true") || lower.contains("mapped true")
            }
        }
        return nil
    }

    private static func lineCount(_ url: URL?, fileManager: FileManager) -> Int {
        guard let url,
              let values = try? url.resourceValues(forKeys: [.fileSizeKey]),
              (values.fileSize ?? 0) <= 8 << 20,
              let data = try? Data(contentsOf: url),
              let text = String(data: data, encoding: .utf8) else { return 0 }
        return text.split(whereSeparator: \.isNewline).filter { !$0.isEmpty }.count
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
