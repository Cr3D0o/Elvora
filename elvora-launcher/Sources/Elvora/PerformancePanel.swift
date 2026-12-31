import AppKit
import ElvoraCore
import Foundation

/// Cooperative cancellation for one detached Performance-lab read. A replaced or invalidated
/// snapshot cancels its token; the read stops between stores and between archive files instead
/// of continuing to decode work whose result can no longer be published.
final class PerformanceLabReadCancellation: @unchecked Sendable {
    private let lock = NSLock()
    private var cancelled = false

    func cancel() {
        lock.lock()
        cancelled = true
        lock.unlock()
    }

    var isCancelled: Bool {
        lock.lock()
        defer { lock.unlock() }
        return cancelled
    }
}

/// The display data for one Performance-lab build, read once off the main actor. The panel
/// renders only from this value, so selecting or searching the category never decodes a store in
/// a SwiftUI body. The cache measurement is separate because it can take longer than these
/// bounded store reads.
struct PerformanceLabSnapshot: Sendable {
    struct Activity: Sendable {
        var recording = false
        var warming = false
        var prebuilding = false

        init(phase: VXPreparationState.Phase? = nil) {
            recording = phase == .recording
            warming = phase == .warming
            prebuilding = phase == .prebuilding
        }
    }

    var runs: [PerformanceRun]
    var preparation: VXPreparationSnapshot?
    var activity: Activity
    var tuning: VXTuningState
    var evidenceRuns: [VXABRun]
    var titleID: String?
    var cache: VXCacheState?
    var cacheApplied: Bool?
    var log: URL?

    static let empty = PerformanceLabSnapshot(
        runs: [], preparation: nil, activity: Activity(), tuning: .none,
        evidenceRuns: [], titleID: nil, cache: nil, cacheApplied: nil, log: nil)

    /// The one store read behind the Performance lab. It runs on a detached task: the run
    /// history, exact manifest, warm/prebuild results, tuning history and evidence archive are
    /// decoded together and returned as plain display data.
    nonisolated static func read(
        titleID: String?, hasXbox: Bool,
        cache: VXCacheState?, live: VXPreparationState?, cacheApplied: Bool?, log: URL?,
        performanceStore: PerformanceStore = PerformanceStore(),
        tuningStore: VXTuningStore = VXTuningStore(),
        evidenceArchive: VXEvidenceArchive = VXEvidenceArchive(),
        manifestStore: VXManifestStore = VXManifestStore(),
        warmStore: VXWarmStore = VXWarmStore(),
        prebuildStore: VXPrebuildStore = VXPrebuildStore(),
        isCancelled: @Sendable () -> Bool = { false }
    ) -> PerformanceLabSnapshot {
        guard !isCancelled() else { return .empty }
        let preparation: VXPreparationSnapshot?
        let activity: Activity
        if hasXbox {
            let validated = VXPreparationSnapshot.validatedLive(
                live,
                cacheIdentity: cache?.identity.digest,
                cacheTitleID: cache?.identity.titleID
            )
            let needsFallback = validated?.result == nil || validated?.prebuild == nil
            let fallback = needsFallback
                ? VXPreparationSnapshot.read(cache: cache, manifestStore: manifestStore,
                                             warmStore: warmStore, prebuildStore: prebuildStore)
                : VXPreparationSnapshot()
            preparation = VXPreparationSnapshot(
                manifest: validated?.manifest ?? fallback.manifest,
                warm: validated?.result ?? fallback.warm,
                prebuild: validated?.prebuild ?? fallback.prebuild
            )
            // A phase from another identity's preparation must not label this title's rows as
            // recording or warming. Only the validated live state can supply the label.
            activity = Activity(phase: validated?.phase)
        } else {
            preparation = nil
            activity = Activity()
        }
        guard !isCancelled() else { return .empty }
        let runs = ((try? performanceStore.load()) ?? []).sorted { $0.startedAt > $1.startedAt }
        guard !isCancelled() else { return .empty }
        let tuning = tuningStore.load()
        guard !isCancelled() else { return .empty }
        let archived = evidenceArchive.all(limit: 500, isCancelled: isCancelled).map(\.run)
        guard !isCancelled() else { return .empty }
        let evidence = mergedRuns(archived: archived, tuning: tuning.runs, titleID: titleID)
        return PerformanceLabSnapshot(
            runs: runs, preparation: preparation, activity: activity,
            tuning: tuning, evidenceRuns: evidence, titleID: titleID,
            cache: cache, cacheApplied: cacheApplied, log: log
        )
    }

    /// The archive can contain a CLI `--record` run that is not in the compact tuning history.
    /// Merge both, preferring the archived document, and keep only the shown title's evidence.
    nonisolated static func mergedRuns(archived: [VXABRun], tuning: [VXABRun],
                                       titleID: String?) -> [VXABRun] {
        var seen = Set<UUID>()
        var merged: [VXABRun] = []
        for run in archived where seen.insert(run.id).inserted { merged.append(run) }
        for run in tuning where seen.insert(run.id).inserted { merged.append(run) }
        let relevant = titleID.map { id in merged.filter { $0.titleID == id } } ?? merged
        return relevant.sorted { $0.startedAt > $1.startedAt }
    }
}

/// Settings → Performance lab. It is deliberately a status and protocol screen, not a dashboard of
/// invented numbers: there is no claim until a comparable real GTA VI run is recorded.
extension AppModel {
    /// The panel draws immediately from the prepared value. While the first snapshot is loading,
    /// it shows stable placeholders rather than reading any store on the main actor.
    func performanceRows() -> [PanelRow] {
        guard let snapshot = cachedPerformanceLabSnapshot() else {
            return performanceLoadingRows()
        }
        return performanceRows(snapshot)
    }

    func performanceRows(_ snapshot: PerformanceLabSnapshot) -> [PanelRow] {
        let runs = snapshot.runs
        let real = runs.filter { $0.source == .realGTAVI }
        let hostCaptures = runs.filter { $0.provenance?.method == "vx-process-tree-ps" }
        let measuredDetail: String
        if let latest = real.first {
            measuredDetail = "\(real.count) real GTA VI run(s) recorded; latest profile \(latest.profile), \(latest.effectiveSamples.count) samples after warm-up. A verdict still needs three same-scene runs per profile."
        } else if let latest = hostCaptures.first {
            measuredDetail = "\(hostCaptures.count) partial VORTEX host capture(s); latest profile \(latest.profile), \(latest.effectiveSamples.count) samples after warm-up, no frame metrics. Host CPU/memory is evidence, not an FPS claim."
        } else {
            measuredDetail = "None recorded in this build. No FPS, frame-time, memory or CPU claim is made until three same-scene runs exist per profile."
        }
        var rows: [PanelRow] = [
            PanelRow(id: "performance-section", title: "Measurement-first optimisation",
                     detail: "Every technique is catalogued and gated by ARCANE or VORTEX and needs a real GTA VI A/B run before it can be called an improvement.",
                     kind: .info(""), section: true),
            PanelRow(id: "performance-real", title: "Measured GTA VI runs",
                     detail: measuredDetail,
                     symbol: "chart.xyaxis.line", kind: .info("\(runs.count) runs")),
            PanelRow(id: "performance-arcane", title: "ARCANE · PlayStation",
                     detail: "ARCANE has a real Metal window presenter and reusable frame path for its own frames. AGC/PM4 command lists and retail game frames are not wired yet; renderer, JIT, culling, LOD and streaming changes stay gated until a real game frame path exists.",
                     symbol: "gearshape.2", kind: .info("diagnostic only"), wraps: true),
            PanelRow(id: "performance-vx", title: "VORTEX · Xbox",
                     detail: "VORTEX drives the separate GPL VIctory process. GTA VI on an 8 GB Mac starts on the 8 GB memory ladder; other Macs and titles start on the untouched checkout. The ladder adds 16 MB texture heaps, no empty heap spare, a 30 s idle release and the 420 MiB shader arena. VX_PERFORMANCE_MODE still wins, and its effect is unmeasured until a real A/B run is compared.",
                     symbol: "xbox.logo", kind: .info("external runtime"), wraps: true),
            cacheRow(cache: snapshot.cache, cacheApplied: snapshot.cacheApplied,
                     log: snapshot.log, preparation: snapshot.preparation),
        ]
        rows.append(contentsOf: preparationRows(snapshot: snapshot.preparation,
                                                activity: snapshot.activity))
        rows.append(contentsOf: [
            PanelRow(id: "performance-models", title: "Mathematical models",
                     detail: "Amdahl, cost/break-even, complexity, workload, dependency graph, frame pacing, memory budget, cache and visibility models are in place.",
                     symbol: "function", kind: .info("\(PerformanceLab.techniques.count) techniques")),
            PanelRow(id: "performance-gates", title: "Evidence gates",
                     detail: "\(PerformanceLab.techniques.count) techniques are catalogued and gated. Models are modelled; engine changes are blocked until real frame data exists; comparisons reject synthetic, mismatched, unproven or under-sampled runs.",
                     symbol: "checkmark.shield", kind: .info("\(real.count) claimable sources"), wraps: true),
        ])
        let tuning = snapshot.tuning
        // Scope the tuning row to the title the panel is showing. A stopped run of another title
        // must not lend it its evidence.
        let titleID = snapshot.titleID
        let evidenceRuns = snapshot.evidenceRuns
        let runCount = evidenceRuns.count
        rows.append(PanelRow(id: "performance-vx-tuning", title: "8 GB VORTEX tuning and A/B evidence",
                             detail: tuning.summary(titleID: titleID) + ". "
                                 + tuning.abEvaluation(titleID: titleID).summary
                                 + leverScreening(tuning.runs)
                                 + latestPipelineAheadEvidence(tuning.runs, titleID: titleID),
                             symbol: "memorychip", kind: .info("\(runCount) run(s)"), wraps: true))
        if let latest = latestVXEvidence(evidenceRuns, titleID: titleID) {
            rows.append(PanelRow(id: "performance-vx-latest", title: "Latest VORTEX evidence",
                                 detail: vxEvidenceDetail(latest),
                                 symbol: "waveform.path.ecg",
                                 kind: .info(latest.scene?.title ?? "scene unknown"), wraps: true))
        }
        if let comparison = VXRunComparisonPolicy.latestPair(runs: evidenceRuns, titleID: titleID) {
            rows.append(PanelRow(id: "performance-vx-run-comparison", title: "Latest checkout vs optimised run",
                                 detail: comparison.summary + " " + comparison.warnings.joined(separator: " "),
                                 symbol: "arrow.left.arrow.right.circle",
                                 kind: .info(comparison.verdict.rawValue), wraps: true))
        }
        if let latest = latestVXEvidence(evidenceRuns, titleID: titleID) {
            rows.append(PanelRow(id: "performance-vx-export", title: "Export VORTEX evidence",
                                 detail: "Writes the latest run as a complete structured JSON document: raw report windows, scene, cache and manifest association, pipeline/system/startup counters, exact runtime/build identity and limitations. It is the same format `performance export` writes.",
                                 symbol: "square.and.arrow.down",
                                 kind: .action(destructive: false) { [weak self] in self?.exportVXEvidence(latest) }, wraps: true))
        }
        let sides: [(name: String, mode: VXPlay.PerformanceMode)] = [("Checkout default", .checkout),
                                                                     ("Optimised 8 GB ladder", .optimised)]
        let selectedSide = tuning.mode.flatMap(VXPlay.PerformanceMode.init(rawValue:))
            ?? VXPlay.defaultPerformanceMode(titleID: titleID,
                                             memory: ProcessInfo.processInfo.physicalMemory)
        rows.append(PanelRow(id: "performance-vx-mode", title: "VORTEX performance side (next launch)",
                             detail: "Alternate this with the other side for the A/B: five ten-minute runs each, launched alternately. Checkout leaves the runtime's own profile untouched; optimised applies the 8 GB memory ladder. GTA VI on an 8 GB Mac starts on the ladder unless you select Checkout default. VX_PERFORMANCE_MODE still wins when it is set.",
                             symbol: "arrow.left.arrow.right",
                             kind: .choice(options: sides.map { $0.name },
                                           selected: selectedSide == .optimised ? 1 : 0) { [weak self] index in
                                 self?.setVXPerformanceMode(sides[index].mode)
                             }, wraps: true))
        let sceneOptions = ["Not recorded"] + VXScene.allCases.filter(\.isKnown).map(\.title)
        let sceneIndex = tuning.scene.flatMap { scene in
            VXScene.allCases.filter(\.isKnown).firstIndex(of: scene).map { $0 + 1 }
        } ?? 0
        rows.append(PanelRow(id: "performance-vx-scene", title: "VORTEX scene (next run)",
                             detail: "The A/B compares only runs from the same scene. Elvora never infers gameplay from a frame rate or a menu screen: leave this unrecorded and the comparison stays invalid. Choose the scene the run actually shows.",
                             symbol: "rectangle.3.group",
                             kind: .choice(options: sceneOptions, selected: sceneIndex) { [weak self] index in
                                 self?.setVXScene(index == 0 ? nil : VXScene.allCases.filter(\.isKnown)[index - 1])
                             }, wraps: true))
        let warmups = [0, 5, 12, 30]
        let warmupLabels = ["None", "5 reports (25 s)", "12 reports (1 min)", "30 reports (2.5 min)"]
        rows.append(PanelRow(id: "performance-vx-warmup", title: "Warm-up excluded from the next run",
                             detail: "The runtime prints one report window every five seconds. The summary drops this many windows before p50/p95/p99 and the A/B percentages; raw windows are still archived and the report states the count.",
                             symbol: "hourglass",
                             kind: .choice(options: warmupLabels,
                                           selected: warmups.firstIndex(of: tuning.warmupFrames) ?? 1) { [weak self] index in
                                 self?.setVXWarmupFrames(warmups[index])
                             }, wraps: true))
        let leverOptions = ["Automatic 8 GB bundle"] + VXMemoryLever.allCases.map(\.title)
        rows.append(PanelRow(id: "performance-vx-lever", title: "VORTEX single memory lever (next launch)",
                             detail: "Opt in to exactly one documented memory switch over the checkout base. A candidate is kept only after comparable runs show lower RSS or pressure without a p50 regression; the automatic bundle remains the default. The next launch switches to the optimised side.",
                             symbol: "slider.horizontal.3",
                             kind: .choice(options: leverOptions,
                                           selected: tuning.selectedLever.flatMap { VXMemoryLever.allCases.firstIndex(of: $0).map { $0 + 1 } } ?? 0) { [weak self] index in
                                 self?.setVXMemoryLever(index == 0 ? nil : VXMemoryLever.allCases[index - 1])
                             }, wraps: true))
        rows.append(PanelRow(id: "performance-vx-pipeline-ahead", title: "VORTEX pipeline ahead (experimental)",
                             detail: "Off by default. When the title sets a pipeline, the runtime may start it before the first draw, bounded to 2,048 admitted-but-not-started jobs and paused by the memory-pressure watchdog. It requires a recorded manifest, a completed warm and a host prebuild for this exact cache identity. The measured menu/loading pair admitted 0 pipelines and held p50 33.10 ms both sides, so it is not part of the automatic bundle until gameplay evidence shows fewer first-use stalls.",
                             symbol: "clock.arrow.circlepath",
                             kind: .toggle(tuning.pipelineAheadEnabled) { [weak self] value in
                                 self?.setVXPipelineAhead(value)
                             }, wraps: true))
        rows.append(PanelRow(id: "performance-vx-lowdetail", title: "VORTEX low-detail draw experiment",
                             detail: "Leaves out CascadeShadows, HairStrand and VisHair at the next launch. This switch controls other titles; GTA VI's normal optimised launch uses it even when this is off. Checkout and a selected single lever stay clean. On an M5 Air it cut draws from 4,815 to 2,652 a frame and did not lower frame time; it is not a promised gain.",
                             symbol: "scissors", kind: .toggle(tuning.lowDetail) { [weak self] value in
                                 self?.setVXLowDetail(value)
                             }, wraps: true))
        rows.append(PanelRow(id: "performance-vx-ladder", title: "VORTEX GPU budget ladder",
                             detail: "On an 8 GB Mac it starts at 2,560 MB, moves up one rung (3,072, then 4,096) after two clean runs, and steps back after an out-of-memory stop. Off by default; 2,048 MB is known to stop this title. A larger Mac seeds the ladder from its own budget.",
                             symbol: "stairs", kind: .toggle(tuning.ladderEnabled) { [weak self] value in
                                 self?.setVXBudgetLadder(value)
                             }, wraps: true))
        rows.append(PanelRow(id: "performance-vx-governor", title: "VORTEX render-scale governor",
                             detail: "Off by default. After a GPU-bound run of at least two minutes, the next launch renders at 0.5; if that run is not 5 % faster, the lever reverts and locks. A live title cannot be resized, so this only ever changes the next launch.",
                             symbol: "arrow.down.right.and.arrow.up.left",
                             kind: .toggle(tuning.resolutionGovernorEnabled) { [weak self] value in
                                 self?.setVXResolutionGovernor(value)
                             }, wraps: true))
        rows.append(PanelRow(id: "performance-vx-ceiling", title: "VORTEX CPU ceiling probe (one run)",
                             detail: "Runs the optimised side with VICTORY_NO_DRAWS=1: every draw is dropped and the window stays black, but the title's own CPU work runs, so the frame time is the ceiling no GPU lever can raise. The switch turns itself off after that run; it does not apply to the checkout side.",
                             symbol: "rectangle.slash",
                             kind: .toggle(tuning.ceilingProbe) { [weak self] value in
                                 self?.setVXCeilingProbe(value)
                             }, wraps: true))
        rows.append(PanelRow(id: "performance-vx-reset", title: "Reset VORTEX tuning",
                             detail: "Forgets the GPU budget ladder, the render-scale lock, the pressure thresholds and the A/B history. The next launch returns to this Mac's default side; GTA VI on 8 GB returns to the memory ladder.",
                             symbol: "arrow.counterclockwise",
                             kind: .action(destructive: true) { [weak self] in self?.resetVXTuning() }))
        if let comparison = latestComparison(in: real) {
            let verdict = comparison.isClaimable ? comparison.verdict.rawValue : "inconclusive"
            let reasons = comparison.reasons.isEmpty ? "recorded-run gate met" : comparison.reasons.joined(separator: "; ")
            rows.append(PanelRow(id: "performance-comparison", title: "Latest recorded comparison",
                                 detail: "\(comparison.beforeRuns) baseline run(s) vs \(comparison.afterRuns) candidate run(s): \(reasons).",
                                 symbol: "arrow.left.arrow.right", kind: .info(verdict), wraps: true))
        }
        rows.append(PanelRow(id: "performance-protocol", title: "Real-run protocol",
                             detail: "Same title build, stage and scene; five ten-minute runs per VORTEX profile, warm-up excluded, the two sides launched alternately so the Mac's heat cannot favour one. ARCANE and VORTEX samples are never mixed.",
                             symbol: "list.number", kind: .info("5-run minimum"), wraps: true))
        return rows
    }

    /// Stable rows for the moment before the first snapshot arrives. They use only values already
    /// on the main actor (the selected game's cache identity) and start no store read or cache
    /// measurement, so drawing the panel cannot block.
    private func performanceLoadingRows() -> [PanelRow] {
        let cache = currentVXCache
        let cacheDetail: String
        if let cache {
            cacheDetail = "\(cache.identity.short) · \(cache.layout.cacheURL.path)\nReading the run history, preparation records and VORTEX tuning in the background. This screen fills in when the snapshot is ready."
        } else {
            cacheDetail = "No VORTEX plan is recorded in this launcher session. The next Play keys its shader cache by title, build, runtime, profile and host under ~/Library/Caches/Elvora/Victory/<title>/<identity>/cache."
        }
        return [
            PanelRow(id: "performance-section", title: "Measurement-first optimisation",
                     detail: "Every technique is catalogued and gated by ARCANE or VORTEX and needs a real GTA VI A/B run before it can be called an improvement.",
                     kind: .info(""), section: true),
            PanelRow(id: "performance-real", title: "Measured GTA VI runs",
                     detail: "Reading the local run history in the background. No FPS, frame-time, memory or CPU claim is made until the snapshot is ready and three same-scene runs exist per profile.",
                     symbol: "hourglass", kind: .info("reading"), wraps: true),
            PanelRow(id: "performance-arcane", title: "ARCANE · PlayStation",
                     detail: "ARCANE has a real Metal window presenter and reusable frame path for its own frames. AGC/PM4 command lists and retail game frames are not wired yet; renderer, JIT, culling, LOD and streaming changes stay gated until a real game frame path exists.",
                     symbol: "gearshape.2", kind: .info("diagnostic only"), wraps: true),
            PanelRow(id: "performance-vx", title: "VORTEX · Xbox",
                     detail: "VORTEX drives the separate GPL VIctory process. Its effect is unmeasured until a real A/B run is compared.",
                     symbol: "xbox.logo", kind: .info("external runtime"), wraps: true),
            PanelRow(id: "performance-vx-cache", title: "VORTEX cache identity",
                     detail: cacheDetail, symbol: "externaldrive",
                     kind: .info(cache == nil ? "not planned" : "reading"), wraps: true),
            PanelRow(id: "performance-models", title: "Mathematical models",
                     detail: "Amdahl, cost/break-even, complexity, workload, dependency graph, frame pacing, memory budget, cache and visibility models are in place.",
                     symbol: "function", kind: .info("\(PerformanceLab.techniques.count) techniques")),
            PanelRow(id: "performance-gates", title: "Evidence gates",
                     detail: "\(PerformanceLab.techniques.count) techniques are catalogued and gated. The local evidence snapshot is still loading.",
                     symbol: "checkmark.shield", kind: .info("reading"), wraps: true),
            PanelRow(id: "performance-vx-tuning", title: "8 GB VORTEX tuning and A/B evidence",
                     detail: "Reading the persisted tuning and A/B evidence in the background. This line fills in when the snapshot is ready.",
                     symbol: "hourglass", kind: .info("reading"), wraps: true),
            PanelRow(id: "performance-protocol", title: "Real-run protocol",
                     detail: "Same title build, stage and scene; five ten-minute runs per VORTEX profile, warm-up excluded, the two sides launched alternately so the Mac's heat cannot favour one. ARCANE and VORTEX samples are never mixed.",
                     symbol: "list.number", kind: .info("5-run minimum"), wraps: true),
        ]
    }

    /// The cache identity and placement for the last planned run. The quarantine row is an
    /// explicit move, never a delete; it is omitted until a plan has recorded an identity.
    /// The cache measurement runs off the main actor and is cached in `AppModel`, so building
    /// this row never walks the identity's shader cache.
    private func cacheRow(cache: VXCacheState?, cacheApplied: Bool?, log: URL?,
                          preparation: VXPreparationSnapshot?) -> PanelRow {
        guard let cache else {
            return PanelRow(id: "performance-vx-cache", title: "VORTEX cache identity",
                            detail: "No VORTEX plan is recorded in this launcher session. The next Play keys its shader cache by title, build, runtime, profile and host under ~/Library/Caches/Elvora/Victory/<title>/<identity>/cache.",
                            symbol: "externaldrive", kind: .info("not planned"), wraps: true)
        }
        let report = cachedVXCacheReport(for: cache, log: log, preparation: preparation)
        let cacheDetail = report?.detail
            ?? "Measuring this identity's shader cache in the background (bounded at \(VXCacheRetention.identityBudgetFiles) files). Settings stays responsive; this line fills in when the measurement finishes."
        let pending: String
        switch cacheApplied {
        case false:
            pending = "\nThis identity has no wide-store lists yet; this run uses the Wine prefix to seed them, and the cache starts on the next run."
        case nil:
            pending = "\nFault tracking needs wide-store lists; a first run without them uses the Wine prefix and applies this cache on the next run."
        case true:
            pending = ""
        }
        return PanelRow(id: "performance-vx-cache", title: "VORTEX cache identity",
                        detail: "\(cache.identity.short) · \(cache.layout.cacheURL.path)\n\(cacheDetail)\(pending)\nQuarantine moves only this identity's cache into \(cache.layout.quarantineRoot.path); it never deletes it, touches the Wine prefix, saves or the shared D3DMetal cache.",
                        symbol: "externaldrive",
                        kind: .action(destructive: false) { [weak self] in self?.quarantineVXCache() },
                        wraps: true)
    }

    /// The Rank 2 recording and bounded warm rows. The manifest is a selection, not a host PSO
    /// library: the row says so, and the host-library byte count is shown unchanged or flagged.
    private func preparationRows(snapshot: VXPreparationSnapshot?,
                                 activity: PerformanceLabSnapshot.Activity) -> [PanelRow] {
        guard let game = selectedGame, game.xbox != nil, let snapshot else { return [] }
        let manifest = snapshot.manifest
        let result = snapshot.warm
        let state = result?.state(for: manifest) ?? (manifest == nil ? .cold : .recorded)
        let recording = activity.recording
        let warming = activity.warming
        let prebuilding = activity.prebuilding
        let prebuild = snapshot.prebuild
        let manifestDetail: String
        if let manifest {
            let truncated = manifest.truncated ? " · first-pass cap reached, tail omitted" : ""
            manifestDetail = "\(manifest.keys.count) key(s) · mode \(manifest.mode) · fingerprint \(manifest.shortFingerprint)\(truncated). The selection is archived only after a clean exit."
        } else {
            manifestDetail = "No recorded selection. Legacy manifest data is read-only; Xbox Play starts the VORTEX runtime directly."
        }
        var rows = [PanelRow(id: "performance-vx-manifest",
                             title: recording ? "Recording VORTEX pipeline manifest" : "VORTEX legacy pipeline manifest (legacy action disabled)",
                             detail: manifestDetail + (recording ? " Recording is running now." : ""),
                             symbol: "list.bullet.rectangle",
                             kind: .action(destructive: false) { [weak self] in
                                 guard let self, !warming, !prebuilding else { return }
                                 self.recordVXManifest(game)
                             }, wraps: true)]
        var warmDetail: String
        switch state {
        case .cold:
            warmDetail = "No cache identity or manifest is available. Record a clean run first."
        case .recorded:
            warmDetail = "Manifest recorded; no completed warm is associated with this exact fingerprint."
        case .warming:
            warmDetail = "Warming now: only the selected keys, at most 2,000, with two workers (one after memory pressure)."
        case .partial:
            warmDetail = "The last warm for this fingerprint was partial. Bad or crashed pipelines are never reported as warmed; a refused pipeline has no host pipeline to make."
        case .warm:
            warmDetail = "Warm for this exact fingerprint."
        case .stale:
            warmDetail = "A warm exists for a different manifest fingerprint. It is not reused for this selection."
        }
        if let result {
            let growth = result.driverCacheGrowthBytes.map { ByteCountFormatter.string(fromByteCount: $0, countStyle: .file) } ?? "unavailable"
            let host = result.hostLibraryChanged
                ? "HOST LIBRARY CHANGED by \(result.hostLibraryBytesAfter ?? 0) bytes"
                : "host pipeline library unchanged"
            let ttff = result.timeToFirstFrameSeconds.map { String(format: "%.2f s to first frame", $0) } ?? "no prepared-launch first frame attached"
            let refused = result.refused > 0 ? ", \(result.refused) refused (no host pipeline)" : ""
            let memory = result.peakResidentMB.map { String(format: "; peak RSS %.0f MB", $0) } ?? ""
            let footprint = result.peakFootprintMB.map { String(format: "; footprint %.0f MB", $0) } ?? ""
            let pressure = result.pressureEvents.map { $0 > 0 ? "; \($0) pressure event(s)" : "; no pressure event" } ?? ""
            let swap = result.peakSystemSwapUsedMB.map { "; peak system swap \($0) MB" } ?? ""
            warmDetail = "\(warmDetail) \(result.made) made, \(result.selectedKnownKeys) selected known, \(result.bad) bad\(refused) in \(String(format: "%.1f", result.durationSeconds)) s; driver cache \(growth); \(host); \(ttff)\(memory)\(footprint)\(swap)\(pressure)."
        }
        rows.append(PanelRow(id: "performance-vx-warm",
                             title: warming ? "VORTEX driver-cache warm running" : "VORTEX legacy warm (legacy action disabled)",
                             detail: warmDetail,
                             symbol: "flame",
                             kind: .action(destructive: false) { [weak self] in
                                 guard let self, !prebuilding else { return }
                                 if warming { self.cancelVXWarm() } else { self.warmVXSelection(game) }
                             }, wraps: true))

        var prebuildDetail: String
        if let prebuild {
            let library = "\(prebuild.libraryBytesBefore ?? 0) → \(prebuild.libraryBytesAfter ?? 0) bytes"
            let backup = prebuild.backupVerified ? "backup verified at \(prebuild.backupPath ?? "unknown")" : "no verified backup"
            let failure = prebuild.failure.map { "; \($0)" } ?? ""
            let status: String
            if prebuild.effectiveStatus == .failed {
                status = " · FAILED"
            } else if prebuild.effectiveStatus == .partial {
                status = " · PARTIAL"
            } else {
                status = ""
            }
            let promoted = prebuild.pendingLibraryPromoted ? " · pending library promoted" : ""
            prebuildDetail = "\(prebuild.matchedKeys)/\(prebuild.requestedKeys) matched (\(prebuild.unmatchedKeys) unmatched) · \(prebuild.successfulKeys ?? 0) successful · \(prebuild.newlyBuilt) newly built · \(prebuild.alreadyPrebuilt) already prebuilt · \(prebuild.refused) refused\(status)\(promoted) · \(String(format: "%.1f", prebuild.durationSeconds)) s · host library \(library) · \(backup)\(failure)."
        } else {
            prebuildDetail = "No host-library prebuild recorded for this exact manifest. Legacy prebuild data is read-only; Xbox Play starts the VORTEX runtime directly."
        }
        if prebuilding {
            prebuildDetail = "Prebuilding only the recorded selection from one verified shader archive; two workers (one after memory pressure). " + prebuildDetail
        }
        rows.append(PanelRow(id: "performance-vx-prebuild",
                             title: prebuilding ? "VORTEX host-pipeline prebuild running" : "VORTEX legacy prebuild (legacy action disabled)",
                             detail: prebuildDetail,
                             symbol: "shippingbox",
                             kind: .action(destructive: false) { [weak self] in
                                 guard let self else { return }
                                 if prebuilding { self.cancelVXPrebuild() } else { self.prebuildVXSelection(game) }
                             }, wraps: true))
        return rows
    }

    /// Persisted warm-up exclusion, applied at the next launch. Raw report windows are always
    /// archived, so changing it later can reproduce a different summary from the same run.
    func setVXWarmupFrames(_ count: Int) {
        _ = try? VXTuningStore().update { $0.warmupFrames = max(0, count) }
        invalidatePerformanceLabSnapshot()
        show("Next VORTEX report excludes \(max(0, count)) warm-up report window(s).", symbol: "hourglass")
    }

    /// The scene is a persisted choice, read at the next launch. It is never guessed from the
    /// title's current screen; an unrecorded scene cannot become an A/B claim.
    func setVXScene(_ scene: VXScene?) {
        _ = try? VXTuningStore().update { $0.scene = scene }
        invalidatePerformanceLabSnapshot()
        show(scene.map { "Next VORTEX run will be labelled \($0.title)." }
                ?? "Next VORTEX run has no recorded scene; scene-dependent comparisons stay invalid.",
             symbol: "rectangle.3.group")
    }

    private func latestVXEvidence(_ runs: [VXABRun], titleID: String?) -> VXABRun? {
        let relevant = titleID.map { id in runs.filter { $0.titleID == id } } ?? runs
        return relevant.max { $0.startedAt < $1.startedAt }
    }

    private func vxEvidenceDetail(_ run: VXABRun) -> String {
        var parts = ["\(run.frames) report windows after warm-up; p50 \(String(format: "%.2f", run.p50MS)) ms"]
        if let summary = run.context?.frameSummary {
            parts.append(String(format: "p95 %.2f ms · p99 %.2f ms · max %.2f ms · 1%% low %.1f fps · report CV %.1f%%",
                                summary.p95FrameTimeMS, summary.p99FrameTimeMS, summary.maxFrameTimeMS,
                                summary.onePercentLowFPS, summary.frameTimeCVPercent))
            if let dropped = summary.droppedPerFrameMedian {
                parts.append(String(format: "dropped draws %.2f/frame", dropped))
            } else {
                parts.append("dropped draws not reported")
            }
            if let slow = summary.slowWindowSummary {
                parts.append(slow)
            }
        }
        if let system = run.context?.system { parts.append(system.summary) }
        if let startup = run.context?.startup {
            parts.append(String(format: "TTFF %.2f s", startup.timeToFirstFrameSeconds))
        }
        if let cache = run.context?.cache {
            parts.append("cache \(cache.state.rawValue)\(run.cacheApplied == true ? " active" : " inactive")")
        }
        if let manifest = run.context?.manifest { parts.append("manifest \(manifest.shortFingerprint)") }
        if let pipeline = run.context?.pipeline { parts.append(pipeline.summary) }
        if let tuning = run.context?.tuningSummary { parts.append("optimisations: \(tuning)") }
        if let versions = run.context?.versions { parts.append(versions.summary) }
        let limitations = run.context?.declaredLimitations ?? []
        if !limitations.isEmpty { parts.append("Limits: " + limitations.prefix(2).joined(separator: " ")) }
        return parts.joined(separator: " · ") + "."
    }

    /// Saves the newest evidence document. The run comes from the prepared snapshot, so creating
    /// the row and opening the panel reads no store. A run that predates the archive is exported
    /// from its compact form; it says raw samples are unavailable instead of inventing them.
    func exportVXEvidence(_ latest: VXABRun) {
        let panel = NSSavePanel()
        panel.nameFieldStringValue = "vortex-evidence-\(latest.id.uuidString).json"
        panel.prompt = "Export evidence"
        guard panel.runModal() == .OK, let url = panel.url else { return }
        let archive = VXEvidenceArchive()
        Task { [weak self] in
            let document = await Task.detached(priority: .utility) {
                archive.load(id: latest.id) ?? VXEvidenceDocument(run: latest)
            }.value
            do {
                try await Task.detached(priority: .utility) {
                    try document.write(to: url)
                }.value
                self?.show("VORTEX evidence exported to \(url.lastPathComponent).",
                           symbol: "square.and.arrow.down")
            } catch {
                self?.show("The VORTEX evidence could not be written: \(error.localizedDescription)",
                           symbol: "exclamationmark.triangle.fill")
            }
        }
    }

    /// The A/B side is a persisted choice, read at the next launch; a live title is untouched.
    func setVXPerformanceMode(_ mode: VXPlay.PerformanceMode) {
        _ = try? VXTuningStore().update { $0.mode = mode.rawValue }
        invalidatePerformanceLabSnapshot()
        show(mode == .optimised ? "Next VORTEX launch: optimised 8 GB ladder."
                                : "Next VORTEX launch: checkout default.",
             symbol: "arrow.left.arrow.right")
    }

    /// Selects one documented memory lever for the next launch, or restores the automatic bundle.
    /// A live title is untouched; the optimised side is selected so the lever can actually apply.
    func setVXMemoryLever(_ lever: VXMemoryLever?) {
        _ = try? VXTuningStore().update {
            $0.selectedLever = lever
            if lever != nil { $0.mode = VXPlay.PerformanceMode.optimised.rawValue }
        }
        invalidatePerformanceLabSnapshot()
        if let lever {
            show("Next VORTEX launch: single lever \(lever.title).", symbol: "slider.horizontal.3")
        } else {
            show("Next VORTEX launch: automatic 8 GB bundle.", symbol: "slider.horizontal.3")
        }
    }

    /// The Rank 5 ahead experiment is off unless the user chooses it, and the prepared-cache
    /// gate still has to pass at launch; the toggle alone does not bypass a missing warm.
    func setVXPipelineAhead(_ on: Bool) {
        _ = try? VXTuningStore().update { $0.pipelineAheadEnabled = on }
        invalidatePerformanceLabSnapshot()
        show(on ? "VORTEX pipeline ahead is on for the next prepared launch; the warm gate still applies."
                : "VORTEX pipeline ahead is off.",
             symbol: "clock.arrow.circlepath")
    }

    /// The low-detail experiment is a persisted choice, applied at the next launch; changing it
    /// now cannot alter a title that is already running. GTA VI's optimised side always uses it.
    func setVXLowDetail(_ on: Bool) {
        _ = try? VXTuningStore().update { $0.lowDetail = on }
        invalidatePerformanceLabSnapshot()
        show(on ? "VORTEX low-detail draws are on for the next launch; GTA VI's normal optimised launch uses them."
                : "VORTEX low-detail draws are off for other titles; GTA VI's normal optimised launch still uses them.",
             symbol: "scissors")
    }

    /// The budget ladder steps up only after two clean runs; a stop must be explicit.
    func setVXBudgetLadder(_ on: Bool) {
        _ = try? VXTuningStore().update { $0.ladderEnabled = on }
        invalidatePerformanceLabSnapshot()
        show(on ? "VORTEX GPU budget ladder is on." : "VORTEX GPU budget ladder is off.", symbol: "stairs")
    }

    /// The governor is an experiment with an inconclusive own measurement, so it is opt-in.
    func setVXResolutionGovernor(_ on: Bool) {
        _ = try? VXTuningStore().update { $0.resolutionGovernorEnabled = on }
        invalidatePerformanceLabSnapshot()
        show(on ? "VORTEX render-scale governor is on." : "VORTEX render-scale governor is off.",
             symbol: "arrow.down.right.and.arrow.up.left")
    }

    /// One black-screen run measures the CPU ceiling; it turns itself off when the run settles.
    func setVXCeilingProbe(_ on: Bool) {
        _ = try? VXTuningStore().update { $0.ceilingProbe = on }
        invalidatePerformanceLabSnapshot()
        show(on ? "Next VORTEX launch is a CPU ceiling probe (the window stays black)."
                : "VORTEX CPU ceiling probe is off.",
             symbol: "rectangle.slash")
    }

    func resetVXTuning() {
        VXTuningStore().reset()
        invalidatePerformanceLabSnapshot()
        show("VORTEX tuning reset; the next launch returns to this Mac's default side.", symbol: "arrow.counterclockwise")
    }

    /// The newest run's runtime counters, when it printed a pipeline-ahead summary. A switch that
    /// was on but admitted nothing is shown as zero, not as a success.
    private func latestPipelineAheadEvidence(_ runs: [VXABRun], titleID: String?) -> String {
        let relevant = titleID.map { id in runs.filter { $0.titleID == id } } ?? runs
        guard let latest = relevant.last, let summary = latest.pipelineAheadSummary else { return "" }
        return " Last run pipeline ahead: \(summary)."
    }

    private func leverScreening(_ runs: [VXABRun]) -> String {
        let baseline = runs.filter { $0.isBaseline && $0.lever == nil }
        let candidate = runs.filter { $0.lever != nil }
        guard !candidate.isEmpty else { return "" }
        let evaluation = VXSingleLeverAB.evaluate(baseline: baseline, candidate: candidate)
        let reasons = evaluation.reasons.isEmpty ? "no blocking reason" : evaluation.reasons.joined(separator: "; ")
        return " Single-lever screening: \(evaluation.verdict.rawValue), p50 \(String(format: "%+.1f", evaluation.p50DeltaPercent))%, \(reasons)."
    }

    private func latestComparison(in runs: [PerformanceRun]) -> PerformanceComparison? {
        let groups = Dictionary(grouping: runs, by: \.profile)
        guard let baseline = groups.first(where: { $0.key.contains("checkout") })?.value else { return nil }
        for (profile, candidate) in groups where profile != baseline.first?.profile {
            if let comparison = PerformanceLab.compare(before: baseline, after: candidate) {
                return comparison
            }
        }
        return nil
    }
}
