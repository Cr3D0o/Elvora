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
        // VORTEX is retired as an Xbox launcher. Its legacy pipeline recording must not start the
        // external VIctory/Wine process from Elvora; Xbox Play uses native ARCANE instead.
        show("VORTEX is retired from Xbox Play. ARCANE is the Xbox launcher.", symbol: "xbox.logo")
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

    /// VORTEX is retired from Xbox Play; its legacy warm never starts an external VIctory process.
    func warmVXSelection(_ game: Game) {
        _ = game
        show("VORTEX is retired from Xbox Play. The legacy warm is not started; ARCANE is the Xbox launcher.",
             symbol: "xbox.logo")
    }

    func cancelVXWarm() {
        xboxVXWarmCancellation?.cancel()
    }

    /// VORTEX is retired from Xbox Play; its legacy host prebuild never starts an external VIctory process.
    func prebuildVXSelection(_ game: Game) {
        _ = game
        show("VORTEX is retired from Xbox Play. The legacy prebuild is not started; ARCANE is the Xbox launcher.",
             symbol: "xbox.logo")
    }

    func cancelVXPrebuild() {
        xboxVXPrebuildCancellation?.cancel()
    }
}
