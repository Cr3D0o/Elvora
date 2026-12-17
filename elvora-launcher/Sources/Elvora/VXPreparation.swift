import ElvoraCore
import Foundation

/// The visible preparation phase for one Xbox title. `warming` is local to the launcher; a
/// stopped or crashed warm is shown as partial from the persisted result instead.
struct VXPreparationState: Equatable, Sendable {
    enum Phase: String, Equatable, Sendable {
        case idle, recording, warming, prebuilding, failed
    }

    let gameID: String
    var phase: Phase
    var message: String?
    var manifest: VXManifest?
    var result: VXWarmResult?
    var prebuild: VXPrebuildResult? = nil

    var isBusy: Bool { phase == .warming || phase == .prebuilding }
}

/// One display-only read of the manifest and the two result stores. The performance panel needs
/// all three together; loading them through the individual accessors repeats the manifest scan
/// and decodes the warm/prebuild history more than once.
struct VXPreparationSnapshot: Sendable {
    var manifest: VXManifest?
    var warm: VXWarmResult?
    var prebuild: VXPrebuildResult?

    init(manifest: VXManifest? = nil, warm: VXWarmResult? = nil,
         prebuild: VXPrebuildResult? = nil) {
        self.manifest = manifest
        self.warm = warm
        self.prebuild = prebuild
    }

    /// Reads the exact manifest and both result stores for one cache identity. This is display
    /// data only; it is safe to call off the main actor and is used by the Performance lab's
    /// prepared snapshot so no store is decoded in a SwiftUI body.
    static func read(cache: VXCacheState?,
                     manifestStore: VXManifestStore = VXManifestStore(),
                     warmStore: VXWarmStore = VXWarmStore(),
                     prebuildStore: VXPrebuildStore = VXPrebuildStore()) -> VXPreparationSnapshot {
        guard let cache else { return VXPreparationSnapshot() }
        guard let manifest = manifestStore.loadLatest(titleID: cache.identity.titleID,
                                                     identity: cache.identity.digest) else {
            return VXPreparationSnapshot()
        }
        let warm = (try? warmStore.load())?.result(for: manifest)
        let prebuild = prebuildStore.result(for: manifest)
        return VXPreparationSnapshot(manifest: manifest, warm: warm, prebuild: prebuild)
    }

    /// Live preparation data may be used only for the cache it was prepared against. The
    /// manifest must match the current identity, and each result must belong to that exact
    /// manifest fingerprint; otherwise the matching field is dropped and the caller reads the
    /// current store. The phase and message stay for activity labels.
    static func validatedLive(_ live: VXPreparationState?,
                              cacheIdentity: String?,
                              cacheTitleID: String?) -> VXPreparationState? {
        guard let live, let manifest = live.manifest,
              let cacheIdentity, let cacheTitleID,
              manifest.identity == cacheIdentity,
              manifest.titleID == cacheTitleID else { return nil }
        var validated = live
        validated.result = live.result?.manifestFingerprint == manifest.fingerprint
            ? live.result
            : nil
        validated.prebuild = live.prebuild?.manifestFingerprint == manifest.fingerprint
            ? live.prebuild
            : nil
        return validated
    }
}

/// A cancellation flag read by the synchronous warm runner. NSLock keeps the main actor's
/// cancel and the runner's poll on different threads from racing.
final class VXWarmCancellation: @unchecked Sendable {
    private let lock = NSLock()
    private var value = false

    func cancel() {
        lock.lock()
        value = true
        lock.unlock()
    }

    var isCancelled: Bool {
        lock.lock()
        defer { lock.unlock() }
        return value
    }
}

/// Work done off the main actor for the two preparation phases. Errors cross as words because
/// `VXPlay.Failure` is not the only error a cache read can throw.
private enum VXPreparationOutcome: Sendable {
    case warmed(VXManifest, VXWarmResult)
    case prebuilt(VXManifest, VXPrebuildResult)
    case failed(String)
}

extension AppModel {
    /// The preparation counts for the picker. The dictionary is refreshed when the selection
    /// settles and after every warm, prebuild or recording outcome; the view never reads the
    /// manifest or result stores from its body.
    func vxPreparationProgress(for gameID: String) -> VXPreparationProgress? {
        vxPreparationProgressByGame[gameID]
    }

    /// Reads the exact manifest, warm and prebuild records for one Xbox title and combines them
    /// into the bar's measured counts. Only an exact-fingerprint warm and prebuild count. The JSON
    /// stores are read off the main actor so a large warm history cannot stall the picker while it
    /// settles on a title.
    func refreshVXPreparationProgress(for game: Game) {
        guard game.xbox != nil else {
            if vxPreparationProgressByGame[game.id] != nil {
                vxPreparationProgressByGame[game.id] = nil
            }
            return
        }
        let id = game.id
        let generation = (vxPreparationRefreshGeneration[id] ?? 0) + 1
        vxPreparationRefreshGeneration[id] = generation
        let preparation = xboxVXPreparation?.gameID == id ? xboxVXPreparation : nil
        let activity: VXPreparationActivity
        switch preparation?.phase {
        case .recording: activity = .recording
        case .warming: activity = .warming
        case .prebuilding: activity = .prebuilding
        default: activity = .idle
        }
        let cache = vxCacheState(for: id)
        // The active cache is authoritative. A preparation state left from an older build, runtime
        // or performance side must not lend its manifest to the new cold identity.
        let currentManifest: VXManifest? = {
            guard let manifest = preparation?.manifest else { return nil }
            guard let cache else { return manifest }
            guard manifest.identity == cache.identity.digest,
                  manifest.titleID == cache.identity.titleID else { return nil }
            return manifest
        }()
        let immediateWarm = preparation?.result
        let immediatePrebuild = preparation?.prebuild
        guard currentManifest != nil || cache != nil else {
            let progress = VXPreparationProgress.make(manifest: nil, warm: nil, prebuild: nil,
                                                      activity: activity)
            if vxPreparationProgressByGame[id] != progress {
                vxPreparationProgressByGame[id] = progress
                invalidateVXCacheReport()
                invalidatePerformanceLabSnapshot()
            }
            return
        }
        guard let titleID = cache?.identity.titleID ?? currentManifest?.titleID,
              let identity = cache?.identity.digest ?? currentManifest?.identity else { return }
        Task { [weak self] in
            let progress = await Task.detached(priority: .utility) { () -> VXPreparationProgress in
                let manifest = currentManifest ?? VXManifestStore().loadLatest(titleID: titleID,
                                                                              identity: identity)
                let warm = immediateWarm ?? manifest.flatMap {
                    (try? VXWarmStore().load())?.result(for: $0)
                }
                let prebuild = immediatePrebuild ?? manifest.flatMap {
                    VXPrebuildStore().result(for: $0)
                }
                return VXPreparationProgress.make(manifest: manifest, warm: warm,
                                                  prebuild: prebuild, activity: activity)
            }.value
            guard let self else { return }
            // Only the newest refresh for this title may publish, and only while its cache
            // identity is still the current one. Both checks are needed: the same identity can be
            // refreshed while warm or prebuild moves to another stage.
            guard self.vxPreparationRefreshGeneration[id] == generation,
                  self.vxPreparationIdentity(for: id) == identity else { return }
            if self.vxPreparationProgressByGame[id] != progress {
                self.vxPreparationProgressByGame[id] = progress
                self.invalidateVXCacheReport()
                self.invalidatePerformanceLabSnapshot()
            }
            if self.vxPerformanceOverlay != nil, self.xboxVX?.gameID == id {
                self.updateVXPerformanceOverlay()
            }
        }
    }

    /// The cache identity the picker should count against. An explicit preparation state with a
    /// manifest wins; otherwise the live run or readiness for exactly this title. A different
    /// selected game's cache is never borrowed for another game ID.
    func vxCacheState(for gameID: String) -> VXCacheState? {
        if let state = xboxVX, state.gameID == gameID { return state.cache }
        if xboxVXReadinessGameID == gameID { return xboxVXReadiness?.cache }
        return nil
    }

    func vxPreparationIdentity(for gameID: String) -> String? {
        if let cache = vxCacheState(for: gameID) { return cache.identity.digest }
        if let preparation = xboxVXPreparation, preparation.gameID == gameID,
           let manifest = preparation.manifest { return manifest.identity }
        return nil
    }

    func refreshVXPreparationProgress(gameID: String) {
        guard let game = games.first(where: { $0.id == gameID }) else { return }
        refreshVXPreparationProgress(for: game)
    }

    /// Starts the one deliberate recording run. The runtime book is only enabled for this plan.
    func recordVXManifest(_ game: Game) {
        guard xboxVX?.isLive != true, xboxVXStopTask == nil,
              xboxVXWarmTask == nil, xboxVXPrebuildTask == nil else {
            show("Finish the current VORTEX run, warm or prebuild before recording another manifest.",
                 symbol: "exclamationmark.triangle.fill")
            return
        }
        xboxVXPreparation = VXPreparationState(gameID: game.id, phase: .recording,
                                               message: "Recording the early pipeline selection; this run is not an A/B measurement.",
                                               manifest: currentVXManifest(gameID: game.id),
                                               result: nil)
        refreshVXPreparationProgress(for: game)
        show("Recording VORTEX pipeline selection. A clean title exit is required.", symbol: "record.circle")
        // A pipeline recording is evidence: it must reproduce the title's own first screen and
        // must not receive a synthetic player choice.
        playViaVX(game, recordPipelines: true)
    }

    /// Reads the manifest and exact warm result for the title's current cache. This is display
    /// only; the warm action builds a fresh plan and reloads its own mode.
    func currentVXManifest(gameID: String) -> VXManifest? {
        guard let cache = vxCacheState(for: gameID) else { return nil }
        return VXManifestStore().loadLatest(titleID: cache.identity.titleID,
                                            identity: cache.identity.digest)
    }

    func currentVXWarmResult(gameID: String) -> VXWarmResult? {
        guard let manifest = currentVXManifest(gameID: gameID) else { return nil }
        return (try? VXWarmStore().load())?.result(for: manifest)
    }

    func currentVXPrebuildResult(gameID: String) -> VXPrebuildResult? {
        guard let manifest = currentVXManifest(gameID: gameID) else { return nil }
        return VXPrebuildStore().result(for: manifest)
    }

    /// Warms only the recorded selection, bounded to two workers and 2,000 keys. The plan is
    /// prepared off the main actor so the cache identity, mode and Windows path are exact.
    func warmVXSelection(_ game: Game) {
        guard let image = game.xbox else {
            show("This title has no Xbox executable to prepare.", symbol: "exclamationmark.triangle.fill")
            return
        }
        guard xboxVX?.isLive != true, xboxVXStopTask == nil else {
            show("Stop the VORTEX title before warming its pipeline selection.", symbol: "stop.circle")
            return
        }
        guard xboxVXWarmTask == nil else {
            show("A VORTEX pipeline warm is already running.", symbol: "hourglass")
            return
        }
        guard xboxVXPrebuildTask == nil else {
            show("A VORTEX host prebuild is already running; wait for it before warming.", symbol: "hourglass")
            return
        }
        let cancellation = VXWarmCancellation()
        xboxVXWarmCancellation = cancellation
        xboxVXPreparation = VXPreparationState(gameID: game.id, phase: .warming,
                                               message: "Warming the recorded selection only; the host pipeline library is not rebuilt.",
                                               manifest: currentVXManifest(gameID: game.id),
                                               result: currentVXWarmResult(gameID: game.id))
        refreshVXPreparationProgress(for: game)
        show("Warming VORTEX driver cache from the recorded manifest.", symbol: "flame")
        let id = game.id
        xboxVXWarmTask = Task { [weak self] in
            let outcome = await Task.detached(priority: .userInitiated) { () -> VXPreparationOutcome in
                do {
                    let plan = try VXPlay.preparePlay(executable: image.path,
                                                      tuning: VXTuningStore().load(),
                                                      titleID: game.titleID,
                                                      build: game.version)
                    guard plan.cacheApplied, let cache = plan.cache else {
                        return .failed("This identity has no active wide-store lists yet. Run it once, cleanly, so Rank 1 can seed them; then record a manifest.")
                    }
                    let store = VXManifestStore()
                    let mode = VXPrepareRunner.mode(plan)
                    guard let manifest = try store.load(titleID: cache.identity.titleID,
                                                        identity: cache.identity.digest,
                                                        mode: mode) else {
                        return .failed("No recorded pipeline manifest for this title, cache identity and performance side. Record a clean run first.")
                    }
                    try VXWarmPolicy.validate(manifest)
                    let pressure = VXMemoryTelemetry.pressureLevel()
                    let result = try VXPrepareRunner.run(plan: plan,
                                                         manifest: manifest,
                                                         manifestURL: store.textURL(titleID: cache.identity.titleID,
                                                                                    identity: cache.identity.digest,
                                                                                    mode: mode),
                                                         driverCacheURL: cache.layout.driverCacheURL,
                                                         jobs: VXMemoryControl.warmWorkers(pressureLevel: pressure),
                                                         memoryLimitMB: VXWarmPolicy.maximumWarmResidentMB,
                                                         shouldCancel: { cancellation.isCancelled })
                    try VXWarmStore().record(result)
                    return .warmed(manifest, result)
                } catch {
                    return .failed(error.localizedDescription)
                }
            }.value
            guard let self, self.xboxVXPreparation?.gameID == id else { return }
            self.xboxVXWarmTask = nil
            self.xboxVXWarmCancellation = nil
            switch outcome {
            case .warmed(let manifest, let result):
                self.xboxVXPreparation = VXPreparationState(gameID: id,
                                                            phase: result.succeeded ? .idle : .failed,
                                                            message: result.failure,
                                                            manifest: manifest,
                                                            result: result)
                self.refreshVXPreparationProgress(gameID: id)
                if result.succeeded {
                    let growth = result.driverCacheGrowthBytes.map { ByteCountFormatter.string(fromByteCount: $0, countStyle: .file) } ?? "unknown"
                    self.show("VORTEX warmed \(result.made) selected pipeline(s) in \(Int(result.durationSeconds)) s; driver cache grew \(growth).",
                              symbol: "flame")
                } else {
                    self.show("VORTEX warm finished partially: \(result.failure ?? "the runtime did not complete")",
                              symbol: "exclamationmark.triangle.fill")
                }
            case .failed(let message):
                self.xboxVXPreparation = VXPreparationState(gameID: id, phase: .failed, message: message,
                                                            manifest: self.currentVXManifest(gameID: id),
                                                            result: self.currentVXWarmResult(gameID: id))
                self.refreshVXPreparationProgress(gameID: id)
                self.show("VORTEX warm did not start: \(message)", symbol: "exclamationmark.triangle.fill")
            case .prebuilt:
                break
            }
        }
    }

    func cancelVXWarm() {
        xboxVXWarmCancellation?.cancel()
    }

    /// Builds only the selected host pipeline library from the original dump's shader archive.
    /// It is deliberately separate from the driver-cache warm and never runs on Play.
    func prebuildVXSelection(_ game: Game) {
        guard let image = game.xbox else {
            show("This title has no Xbox executable to prebuild.", symbol: "exclamationmark.triangle.fill")
            return
        }
        guard xboxVX?.isLive != true, xboxVXStopTask == nil, xboxVXWarmTask == nil else {
            show("Stop the VORTEX title or warm before prebuilding the host library.", symbol: "stop.circle")
            return
        }
        guard xboxVXPrebuildTask == nil else {
            show("A VORTEX host prebuild is already running.", symbol: "hourglass")
            return
        }
        let cancellation = VXWarmCancellation()
        xboxVXPrebuildCancellation = cancellation
        xboxVXPreparation = VXPreparationState(gameID: game.id, phase: .prebuilding,
                                               message: "Prebuilding only the recorded selection from the verified shader archive.",
                                               manifest: currentVXManifest(gameID: game.id),
                                               result: currentVXWarmResult(gameID: game.id),
                                               prebuild: currentVXPrebuildResult(gameID: game.id))
        refreshVXPreparationProgress(for: game)
        show("Prebuilding VORTEX host pipelines from the recorded selection.", symbol: "shippingbox")
        let id = game.id
        xboxVXPrebuildTask = Task { [weak self] in
            let outcome = await Task.detached(priority: .userInitiated) { () -> VXPreparationOutcome in
                do {
                    let plan = try VXPlay.preparePlay(executable: image.path,
                                                      tuning: VXTuningStore().load(),
                                                      titleID: game.titleID,
                                                      build: game.version)
                    guard plan.cacheApplied, let cache = plan.cache else {
                        return .failed("This identity has no active cache; host prebuild was not started.")
                    }
                    let store = VXManifestStore()
                    let mode = VXPrepareRunner.mode(plan)
                    guard let manifest = try store.load(titleID: cache.identity.titleID,
                                                        identity: cache.identity.digest,
                                                        mode: mode) else {
                        return .failed("No recorded pipeline manifest for this title, cache identity and performance side. Record a clean run first.")
                    }
                    guard let packRoot = try VXPrebuildPolicy.packRoot(for: plan) else {
                        return .failed("No regular Game/shaders.rpf exists beside the original title executable; host prebuild was not started.")
                    }
                    let pressure = VXMemoryTelemetry.pressureLevel()
                    let result = try VXPrebuildRunner.run(plan: plan,
                                                          manifest: manifest,
                                                          manifestURL: store.textURL(titleID: cache.identity.titleID,
                                                                                     identity: cache.identity.digest,
                                                                                     mode: mode),
                                                          packRoot: packRoot,
                                                          jobs: VXPrebuildPolicy.workers(pressureLevel: pressure),
                                                          memoryLimitMB: VXPrebuildPolicy.maximumResidentMB,
                                                          shouldCancel: { cancellation.isCancelled })
                    try VXPrebuildStore().record(result)
                    return .prebuilt(manifest, result)
                } catch {
                    return .failed(error.localizedDescription)
                }
            }.value
            guard let self, self.xboxVXPreparation?.gameID == id else { return }
            self.xboxVXPrebuildTask = nil
            self.xboxVXPrebuildCancellation = nil
            switch outcome {
            case .prebuilt(let manifest, let result):
                // A refusal is a real, expected outcome (the runtime cannot translate a compute
                // pipeline), not a failed run. The persisted effective status is authoritative:
                // a completed full-count record marked failed must stay failed.
                let status = result.effectiveStatus
                let partialSuccess = status == .partial
                let complete = status == .succeeded
                let failureMessage = result.failure
                    ?? "The prebuild record is marked \(status.rawValue)."
                self.xboxVXPreparation = VXPreparationState(gameID: id,
                                                            phase: complete || partialSuccess ? .idle : .failed,
                                                            message: partialSuccess
                                                                ? "Partial: \(result.successfulKeys ?? 0)/\(result.requestedKeys) selected pipeline(s) ready; \(result.refused) refused; \(max(0, result.matchedKeys - (result.successfulKeys ?? 0))) matched but missing."
                                                                : (complete ? nil : failureMessage),
                                                            manifest: manifest,
                                                            result: self.currentVXWarmResult(gameID: id),
                                                            prebuild: result)
                self.refreshVXPreparationProgress(gameID: id)
                if complete {
                    self.show("VORTEX host prebuild matched \(result.matchedKeys)/\(result.requestedKeys) key(s); \(result.newlyBuilt) newly built.",
                              symbol: "shippingbox")
                } else if partialSuccess {
                    self.show("VORTEX host prebuild finished partially: \(result.successfulKeys ?? 0)/\(result.requestedKeys) selected ready, \(result.refused) refused.",
                              symbol: "exclamationmark.triangle.fill")
                } else {
                    self.show("VORTEX host prebuild could not complete: \(failureMessage)",
                              symbol: "exclamationmark.triangle.fill")
                }
            case .failed(let message):
                self.xboxVXPreparation = VXPreparationState(gameID: id, phase: .failed, message: message,
                                                            manifest: self.currentVXManifest(gameID: id),
                                                            result: self.currentVXWarmResult(gameID: id),
                                                            prebuild: self.currentVXPrebuildResult(gameID: id))
                self.refreshVXPreparationProgress(gameID: id)
                self.show("VORTEX host prebuild could not complete: \(message)", symbol: "exclamationmark.triangle.fill")
            case .warmed:
                break
            }
        }
    }

    func cancelVXPrebuild() {
        xboxVXPrebuildCancellation?.cancel()
    }
}
