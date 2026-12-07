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

    /// The last `pipeline ahead summary` line the log carries, or nil when the runtime never
    /// printed one. ANSI colour, timestamps, field order and extra fields are tolerated; a
    /// malformed value becomes zero rather than rejecting the whole line.
    public static func read(logText: String) -> VXPipelineAheadEvidence? {
        let marker = "pipeline ahead summary"
        for line in logText.split(whereSeparator: \.isNewline).reversed() {
            let plain = line.replacingOccurrences(of: "\u{001B}\\[[0-9;]*m",
                                                  with: "",
                                                  options: .regularExpression)
            guard let range = plain.range(of: marker) else { continue }
            let values = fields(in: String(plain[range.upperBound...]))
            return VXPipelineAheadEvidence(
                admitted: integer(values["admitted"] ?? values["queued"]),
                started: integer(values["started"] ?? values["started_when_set"]),
                completed: integer(values["completed"]),
                failed: integer(values["failed"]),
                reused: integer(values["reused"]),
                skipped: integer(values["skipped"]),
                paused: integer(values["paused"]),
                pending: integer(values["pending"]),
                queueLimit: integer(values["queue_limit"] ?? values["queue"] ?? values["queue_max"]),
                firstUseCold: integer(values["first_use_cold"]),
                firstUseWaits: integer(values["first_use_waits"]),
                firstUseWaitMS: number(values["first_use_wait_ms"] ?? values["first_use_cold_ms"]
                    ?? values["first_use_ms"]),
                aheadReadyFirstUse: integer(values["ahead_ready"] ?? values["ahead_ready_first_use"]
                    ?? values["ahead_first_use_ready"]),
                aheadWaits: integer(values["ahead_waits"] ?? values["ahead_first_use_waits"]),
                aheadWaitMS: number(values["ahead_wait_ms"] ?? values["ahead_first_use_wait_ms"]
                    ?? values["ahead_first_use_ms"]))
        }
        return nil
    }

    private static func fields(in text: String) -> [String: String] {
        var values: [String: String] = [:]
        for token in text.split(whereSeparator: \.isWhitespace) {
            let parts = token.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false)
            guard parts.count == 2 else { continue }
            let key = parts[0].trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            let value = parts[1].trimmingCharacters(in: CharacterSet(charactersIn: ",;()[]{}\u{001B}"))
            guard !key.isEmpty, !value.isEmpty else { continue }
            values[key] = value
        }
        return values
    }

    private static func integer(_ raw: String?) -> Int {
        guard let raw else { return 0 }
        let cleaned = raw.replacingOccurrences(of: "_", with: "")
            .replacingOccurrences(of: ",", with: "")
        if let value = Int(cleaned) { return value }
        if let value = Double(cleaned) { return Int(value.rounded()) }
        return 0
    }

    private static func number(_ raw: String?) -> Double {
        guard let raw else { return 0 }
        let cleaned = raw.replacingOccurrences(of: "_", with: "")
            .replacingOccurrences(of: ",", with: "")
        return Double(cleaned) ?? 0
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
    /// `frame presented` at powers of two, so this is startup evidence, not pacing data.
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
    /// `logCreatedAt` is the file creation date Elvora recorded when it started the run.
    public static func read(log: URL, logCreatedAt: Date? = nil) -> VXStartupEvidence? {
        guard let text = try? String(contentsOf: log, encoding: .utf8) else { return nil }
        let created = logCreatedAt
            ?? (try? log.resourceValues(forKeys: [.creationDateKey]).creationDate)
        guard let created else { return nil }
        let lines = text.split(whereSeparator: \.isNewline).map(String.init)
        let timestamps = lines.compactMap(frameTimestamp)
        guard let first = timestamps.first else { return nil }
        let seconds = first.timeIntervalSince(created)
        // A clock adjustment can make the subtraction negative. Do not turn that into a
        // plausible-looking startup number.
        guard seconds.isFinite, seconds >= 0 else { return nil }
        let offsets = timestamps.prefix(10).map { max(0, $0.timeIntervalSince(created) * 1_000) }
        return VXStartupEvidence(timeToFirstFrameSeconds: seconds,
                                 firstFrameTimesMS: offsets,
                                 firstFrameAt: first,
                                 pipelineAhead: VXPipelineAheadEvidence.read(logText: text))
    }

    /// A `frame presented` line starts with the runtime's RFC 3339 timestamp, for example
    /// `2026-12-05T23:39:58.145236Z  INFO victory_gpu::queue: frame presented ...`.
    private static func frameTimestamp(_ line: String) -> Date? {
        guard line.contains("frame presented") else { return nil }
        // The runtime's log carries ANSI colour when it is written to a file, so the timestamp
        // is not necessarily at byte zero. Find the RFC 3339 token itself.
        let pattern = #"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z"#
        guard let regex = try? NSRegularExpression(pattern: pattern),
              let match = regex.firstMatch(in: line, range: NSRange(line.startIndex..., in: line)),
              let range = Range(match.range, in: line) else { return nil }
        let stamp = String(line[range])
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        if let date = formatter.date(from: stamp) { return date }
        // A runtime build without fractional seconds is still a real timestamp.
        formatter.formatOptions = [.withInternetDateTime]
        return formatter.date(from: stamp)
    }
}
