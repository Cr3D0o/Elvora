import Foundation

/// The one policy for turning a clean VORTEX run into a manifest and for attaching a prepared
/// launch's first frame to the exact warm result. The app and the CLI both call this, so a
/// ceiling probe or a forced stop cannot be archived as a normal selection in one surface while
/// the other refuses it.
public enum VXManifestRecorder {
    /// A recording run must have the book enabled, an active identity cache, no ceiling probe and
    /// a clean title exit (the caller passes `clean` from the runtime's own signals).
    public static func archive(plan: VXPlay.Plan,
                               build: String,
                               runToken: String,
                               clean: Bool,
                               store: VXManifestStore = VXManifestStore()) throws -> VXManifest? {
        guard clean, plan.recordPipelines, plan.cacheApplied,
              !plan.performance.ceilingProbe, let cache = plan.cache else { return nil }
        let early = cache.layout.cacheURL.appendingPathComponent("pipelines/early-pipelines.txt")
        guard FileManager.default.fileExists(atPath: early.path) else { return nil }
        return try store.archive(earlyPipelines: early,
                                  titleID: cache.identity.titleID,
                                  build: build,
                                  identity: cache.identity.digest,
                                  mode: VXPrepareRunner.mode(plan),
                                  sourceRunToken: runToken,
                                  clean: clean)
    }

    /// Attaches a first-frame measurement only to a clean prepared launch, and only to a warm
    /// result for the same manifest. A cold run, a ceiling probe or a crashed launch leaves the
    /// previous result alone.
    @discardableResult
    public static func attachStartup(plan: VXPlay.Plan,
                                     log: URL,
                                     runToken: String,
                                     clean: Bool,
                                     manifestStore: VXManifestStore = VXManifestStore(),
                                     warmStore: VXWarmStore = VXWarmStore()) throws -> VXWarmResult? {
        guard clean, plan.cacheApplied, !plan.recordPipelines,
              !plan.performance.ceilingProbe, let cache = plan.cache else { return nil }
        guard let manifest = try manifestStore.load(titleID: cache.identity.titleID,
                                                    identity: cache.identity.digest,
                                                    mode: VXPrepareRunner.mode(plan)) else { return nil }
        guard let result = try warmStore.load().result(for: manifest),
              result.state(for: manifest).isPrepared else { return nil }
        guard result.preparedRunToken == nil else { return result }
        guard let evidence = VXStartupEvidence.read(log: log) else { return result }
        try warmStore.attachStartup(manifest: manifest,
                                    timeToFirstFrameSeconds: evidence.timeToFirstFrameSeconds,
                                    firstFrameTimesMS: evidence.firstFrameTimesMS,
                                    preparedRunToken: runToken)
        return try warmStore.load().result(for: manifest)
    }
}
