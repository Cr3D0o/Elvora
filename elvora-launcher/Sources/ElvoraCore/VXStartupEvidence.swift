import Foundation

/// The runtime's own counters for in-run pipeline-ahead work.
///
/// These are counts reported by the runtime, not estimates: `started` is a worker beginning a
/// compile, `completed` is a made host pipeline, and `reused` is a pipeline skipped because the
/// host prebuild already holds it. A missing or older summary line leaves the evidence nil.
public struct VXPipelineAheadEvidence: Codable, Equatable, Sendable {
    public var admitted: Int
    public var started: Int
    public var completed: Int
    public var failed: Int
    public var reused: Int
    public var skipped: Int
    public var paused: Int
    public var pending: Int
    public var queueLimit: Int
    public var firstUseCold: Int
    public var firstUseWaits: Int
    public var firstUseWaitMS: Double
    public var aheadReadyFirstUse: Int
    public var aheadWaits: Int
    public var aheadWaitMS: Double

    public init(admitted: Int = 0, started: Int = 0, completed: Int = 0, failed: Int = 0,
                reused: Int = 0, skipped: Int = 0, paused: Int = 0, pending: Int = 0,
                queueLimit: Int = 0, firstUseCold: Int = 0, firstUseWaits: Int = 0,
                firstUseWaitMS: Double = 0, aheadReadyFirstUse: Int = 0,
                aheadWaits: Int = 0, aheadWaitMS: Double = 0) {
        self.admitted = max(0, admitted)
        self.started = max(0, started)
        self.completed = max(0, completed)
        self.failed = max(0, failed)
        self.reused = max(0, reused)
        self.skipped = max(0, skipped)
        self.paused = max(0, paused)
        self.pending = max(0, pending)
        self.queueLimit = max(0, queueLimit)
        self.firstUseCold = max(0, firstUseCold)
        self.firstUseWaits = max(0, firstUseWaits)
        self.firstUseWaitMS = max(0, firstUseWaitMS)
        self.aheadReadyFirstUse = max(0, aheadReadyFirstUse)
        self.aheadWaits = max(0, aheadWaits)
        self.aheadWaitMS = max(0, aheadWaitMS)
    }

    public var summary: String {
        "\(started) started · \(completed) completed · \(reused) reused · \(skipped) skipped · "
            + "\(paused) paused · \(pending)/\(queueLimit) admitted · "
            + "\(firstUseCold) cold first use, \(aheadReadyFirstUse) ahead-ready · "
            + String(format: "%.1f ms ahead wait", aheadWaitMS)
    }

}

/// Time-to-first-frame evidence read from the runtime's own log.
///
/// The runtime prints a timestamp on every `frame presented` line. The log is created by Elvora
/// immediately before the script starts, so the first timestamp minus that creation time is the
/// startup interval the user actually waited through. Nothing is estimated: a log without the
/// timestamped line has no time-to-first-frame.
public struct VXStartupEvidence: Codable, Equatable, Sendable {
    public let timeToFirstFrameSeconds: Double
    public let firstFrameTimesMS: [Double]
    public let firstFrameAt: Date
    /// Present only when the runtime printed a pipeline-ahead summary.
    public let pipelineAhead: VXPipelineAheadEvidence?

    /// The p95 startup offset from the first ten timestamped frames. The runtime only prints
    /// `frame presented` at powers of two, so this is startup evidence, not pacing data. This is
    /// a display-only derivation from ten parsed values, so it stays beside the model.
    public var firstFrameP95MS: Double? {
        guard !firstFrameTimesMS.isEmpty else { return nil }
        let sorted = firstFrameTimesMS.sorted()
        let rank = Int((0.95 * Double(sorted.count)).rounded(.up)) - 1
        return sorted[min(max(rank, 0), sorted.count - 1)]
    }

    public init(timeToFirstFrameSeconds: Double, firstFrameTimesMS: [Double], firstFrameAt: Date,
                pipelineAhead: VXPipelineAheadEvidence? = nil) {
        self.timeToFirstFrameSeconds = timeToFirstFrameSeconds
        self.firstFrameTimesMS = firstFrameTimesMS
        self.firstFrameAt = firstFrameAt
        self.pipelineAhead = pipelineAhead
    }

    /// Reads the first timestamped frame line and the first ten frame timestamps in the log.
    /// `logCreatedAt` is the file creation date Elvora recorded when it started the run. Rust
    /// parses the timestamps and the ahead summary in one process; a missing or unreadable log
    /// still returns nil, while a backend failure is thrown instead of hidden.
    public static func read(log: URL, logCreatedAt: Date? = nil) throws -> VXStartupEvidence? {
        guard let text = try? String(contentsOf: log, encoding: .utf8) else { return nil }
        let created = logCreatedAt
            ?? (try? log.resourceValues(forKeys: [.creationDateKey]).creationDate)
        guard let created else { return nil }
        return try VXLogEvidence.read(logText: text, createdAt: created).startup
    }
}
