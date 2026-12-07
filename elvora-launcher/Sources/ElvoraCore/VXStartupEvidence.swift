import Foundation

/// Time-to-first-frame evidence read from the runtime's own log.
///
/// The runtime prints a timestamp on every `frame presented` line. The log is created by Elvora
/// immediately before the script starts, so the first timestamp minus that creation time is the
/// startup interval the user actually waited through. Nothing is estimated: a log without the
/// timestamped line has no time-to-first-frame.
public struct VXStartupEvidence: Equatable, Sendable {
    public let timeToFirstFrameSeconds: Double
    public let firstFrameTimesMS: [Double]
    public let firstFrameAt: Date

    public init(timeToFirstFrameSeconds: Double, firstFrameTimesMS: [Double], firstFrameAt: Date) {
        self.timeToFirstFrameSeconds = timeToFirstFrameSeconds
        self.firstFrameTimesMS = firstFrameTimesMS
        self.firstFrameAt = firstFrameAt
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
                                 firstFrameAt: first)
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
