import Foundation

/// The live VORTEX figures for the in-game overlay, built only from the runtime's own frame
/// report lines and the launcher's read-only host-process samples.
///
/// The runtime prints one aggregate frame report roughly every five seconds; it does not print a
/// line per presented frame. Every `samples` entry is therefore an average over one report window,
/// not a single frame. Values that the runtime did not print stay absent instead of being invented:
/// there is no GPU utilization, VRAM or texture counter here that the runtime did not measure.
public struct VXLiveStats: Equatable, Sendable {
    /// Keep an hour of five-second report windows. The graph shows only the newest 60.
    public static let maximumSamples = 720
    public static let graphWindowCount = 60
    public static let reportWindowSeconds = VXFrameSummary.reportWindowSeconds

    public let startedAt: Date
    public private(set) var samples: [VXFrameSample]
    /// Host CPU for the runtime's process tree, from the launcher's periodic `ps` sample.
    public private(set) var hostCPUPercent: Double?
    /// Host resident memory for the tree, in MiB.
    public private(set) var residentMB: Double?
    /// Host physical footprint for the tree, in MiB, when the kernel reports it.
    public private(set) var footprintMB: Double?
    /// The last live frame parse failure, so the overlay can show an error instead of an empty
    /// graph when the Rust helper cannot run.
    public private(set) var parseError: String?

    public init(startedAt: Date = Date()) {
        self.startedAt = startedAt
        self.samples = []
        self.parseError = nil
    }

    /// Parses frame report lines and appends only the ones the runtime actually measured. Returns
    /// how many report windows were appended. The oldest windows are dropped at the retention cap.
    @discardableResult
    public mutating func append(_ lines: [String]) -> Int {
        // Only candidate report lines cross the backend boundary; one process parses the batch.
        let candidates = lines.filter {
            $0.contains("ms/frame") || ($0.contains(" fps,") && $0.contains("draws/frame"))
        }
        guard !candidates.isEmpty else { return 0 }
        let parsed: [VXFrameSample]
        do {
            parsed = try VXFrameLog.samples(in: candidates.joined(separator: "\n"))
        } catch {
            parseError = "Live frame reports could not be parsed: \(error.localizedDescription)"
            return 0
        }
        parseError = nil
        guard !parsed.isEmpty else { return 0 }
        samples.append(contentsOf: parsed)
        if samples.count > Self.maximumSamples {
            samples.removeFirst(samples.count - Self.maximumSamples)
        }
        return parsed.count
    }

    /// The convenience form for a block of new log text. Only complete measured lines parse.
    @discardableResult
    public mutating func append(text: String) -> Int {
        append(text.split(separator: "\n", omittingEmptySubsequences: false).map(String.init))
    }

    /// Records the latest host-process sample. A nil field leaves the previous measured value in
    /// place; a negative value is clamped to zero rather than becoming negative evidence.
    public mutating func updateHost(cpuPercent: Double?, residentMB: Double?, footprintMB: Double?) {
        if let cpuPercent { self.hostCPUPercent = max(0, cpuPercent) }
        if let residentMB { self.residentMB = max(0, residentMB) }
        if let footprintMB { self.footprintMB = max(0, footprintMB) }
    }

    /// The newest report window, exactly as the runtime printed it.
    public var latest: VXFrameSample? { samples.last }

    public var sampleCount: Int { samples.count }

    /// The newest report window's average frame rate. Nil until a positive frame time is seen.
    public var latestFPS: Double? {
        guard let frame = currentFrameMS, frame > 0 else { return nil }
        return 1_000 / frame
    }

    public var currentFrameMS: Double? {
        guard let latest, latest.frameTimeMS > 0 else { return nil }
        return latest.frameTimeMS
    }

    public var latestGPUMS: Double? { latest?.gpuMS }
    public var latestPreparingMS: Double? { latest?.preparingMS }
    public var latestDrawsPerFrame: Int? { latest?.drawsPerFrame }

    /// Mean of the slowest 1% of report windows, as the same nearest-count rule the finished-run
    /// summary uses. This is a report-window low, not a per-frame 1% low.
    public var onePercentLowFPS: Double? {
        let frameTimes = samples.map(\.frameTimeMS).filter { $0 > 0 }
        guard !frameTimes.isEmpty else { return nil }
        let sorted = frameTimes.sorted()
        let slowCount = max(1, sorted.count / 100)
        let mean = sorted.suffix(slowCount).reduce(0, +) / Double(slowCount)
        guard mean > 0 else { return nil }
        return 1_000 / mean
    }

    /// The longest measured report window in this live session.
    public var longestFrameMS: Double? {
        samples.map(\.frameTimeMS).filter { $0 > 0 }.max()
    }

    /// The mean report-window frame time in frames a second. Like every figure here, it is an
    /// aggregate-window average rather than a per-frame capture.
    public var averageFPS: Double? {
        let frameTimes = samples.map(\.frameTimeMS).filter { $0 > 0 }
        guard !frameTimes.isEmpty else { return nil }
        let mean = frameTimes.reduce(0, +) / Double(frameTimes.count)
        guard mean > 0 else { return nil }
        return 1_000 / mean
    }

    /// The newest 60 positive report-window frame times, oldest first, for the overlay sparkline.
    public var graphFrameTimes: [Double] {
        var values: [Double] = []
        values.reserveCapacity(Self.graphWindowCount)
        for sample in samples.reversed() where sample.frameTimeMS > 0 {
            values.append(sample.frameTimeMS)
            if values.count == Self.graphWindowCount { break }
        }
        return values.reversed()
    }

    public func sessionSeconds(now: Date = Date()) -> Double {
        max(0, now.timeIntervalSince(startedAt))
    }
}

/// What a preparation job is doing right now. The counts remain the last measured ones while a
/// job runs; the panel can show an indeterminate line rather than pretending live compile counts.
public enum VXPreparationActivity: Equatable, Sendable {
    case idle, recording, warming, prebuilding
}

/// The selected pipeline work that remains before a VORTEX title has both a warmed driver cache
/// and the host pipeline library prebuilt from the exact same manifest.
///
/// Readiness is never guessed from the presence of a file or from a stale/partial result. Only an
/// exact-fingerprint warm marked `warm` counts as warmed, and a prebuild contributes exactly the
/// selected keys its successful index reports. Keys the runtime does not know, or that the
/// prebuild refused, are reported as unavailable rather than as work still to be done.
public struct VXPreparationProgress: Equatable, Sendable {
    public enum Stage: Equatable, Sendable {
        case noSelection, recording, warming, prebuilding, needsWarm, needsPrebuild, ready
    }

    public let stage: Stage
    public let selectedShaders: Int
    public let warmTotal: Int
    public let warmReady: Int
    public let warmRemaining: Int
    public let warmKnown: Int
    public let warmSkipped: Int
    public let warmState: VXWarmState?
    public let hostTotal: Int
    public let hostReady: Int
    public let hostRemaining: Int
    public let hostUnavailable: Int
    public let hostRefused: Int
    public let hasSelection: Bool
    public let fraction: Double?
    public let warmIsStale: Bool
    public let prebuildIsStale: Bool
    public let manifestTruncated: Bool

    public static func make(manifest: VXManifest?,
                            warm: VXWarmResult?,
                            prebuild: VXPrebuildResult?,
                            activity: VXPreparationActivity) -> VXPreparationProgress {
        guard let manifest else {
            return VXPreparationProgress(stage: activity == .recording ? .recording : .noSelection,
                                         selectedShaders: 0, warmTotal: 0, warmReady: 0,
                                         warmRemaining: 0, warmKnown: 0, warmSkipped: 0,
                                         warmState: nil, hostTotal: 0, hostReady: 0,
                                         hostRemaining: 0, hostUnavailable: 0, hostRefused: 0,
                                         hasSelection: false, fraction: nil,
                                         warmIsStale: false, prebuildIsStale: false,
                                         manifestTruncated: false)
        }

        let selected = max(0, manifest.keys.count)
        let matchingWarm = warm.flatMap { $0.manifestFingerprint == manifest.fingerprint ? $0 : nil }
        let matchingPrebuild = prebuild.flatMap { $0.manifestFingerprint == manifest.fingerprint ? $0 : nil }
        let prebuildStatus = matchingPrebuild?.effectiveStatus
        let warmState = matchingWarm?.state(for: manifest)

        // The runtime's selected-known count is the meaningful warming target. A legacy zero has
        // no measured denominator: keep the selected count visible as the target, but never claim
        // those shaders are warmed just because the record's status says the job ended.
        let known = min(selected, max(0, matchingWarm?.selectedKnownKeys ?? 0))
        let measuredKnown = known > 0
        let warmTotal = measuredKnown ? known : selected
        let warmPrepared = warmState == .warm && measuredKnown
        let warmReady = warmPrepared ? warmTotal : 0
        let warmRemaining = max(0, warmTotal - warmReady)
        let warmSkipped = min(selected, max(0, matchingWarm?.skippedKeys ?? 0))

        let hostRequested = matchingPrebuild.map {
            $0.requestedKeys > 0 ? $0.requestedKeys : selected
        } ?? selected
        let matched = max(0, matchingPrebuild?.matchedKeys ?? 0)
        let refused = matchingPrebuild.map { min(max(0, $0.refused), max(matched, 0)) } ?? 0
        // Only matched keys the runtime did not refuse are actionable. Unmatched and refused keys
        // cannot be made by another run and are not counted as remaining work.
        let hostTotal: Int
        let hostReady: Int
        let hostRemaining: Int
        let hostUnavailable: Int
        if let matchingPrebuild {
            hostTotal = matched > 0 ? max(0, matched - refused) : selected
            let successful = matchingPrebuild.successfulKeys
                ?? (matchingPrebuild.effectiveStatus == .succeeded ? matched : 0)
            let measuredReady = min(hostTotal, max(0, successful))
            // A failed record contributes no ready host work even if its successful-key index
            // still holds every selected key; the index alone is not proof of a complete run.
            hostReady = matchingPrebuild.effectiveStatus == .failed ? 0 : measuredReady
            hostRemaining = max(0, hostTotal - hostReady)
            hostUnavailable = max(0, hostRequested - hostTotal)
        } else {
            hostTotal = selected
            hostReady = 0
            hostRemaining = selected
            hostUnavailable = 0
        }

        let warmIsStale = warm != nil && matchingWarm == nil
        let prebuildIsStale = prebuild != nil && matchingPrebuild == nil

        let stage: Stage
        switch activity {
        case .recording: stage = .recording
        case .warming: stage = .warming
        case .prebuilding: stage = .prebuilding
        case .idle:
            if !warmPrepared {
                stage = .needsWarm
            } else if prebuildStatus != .succeeded || hostRemaining > 0 {
                stage = .needsPrebuild
            } else {
                stage = .ready
            }
        }

        let total = warmTotal + hostTotal
        let fraction = total > 0
            ? min(1, max(0, Double(warmReady + hostReady) / Double(total)))
            : nil

        return VXPreparationProgress(stage: stage,
                                     selectedShaders: selected,
                                     warmTotal: warmTotal,
                                     warmReady: warmReady,
                                     warmRemaining: warmRemaining,
                                     warmKnown: known,
                                     warmSkipped: warmSkipped,
                                     warmState: warmState,
                                     hostTotal: hostTotal,
                                     hostReady: hostReady,
                                     hostRemaining: hostRemaining,
                                     hostUnavailable: hostUnavailable,
                                     hostRefused: refused,
                                     hasSelection: true,
                                     fraction: fraction,
                                     warmIsStale: warmIsStale,
                                     prebuildIsStale: prebuildIsStale,
                                     manifestTruncated: manifest.truncated)
    }
}
