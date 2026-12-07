import Foundation

/// One host frame line from a VIctory runtime log, exactly as the runtime measured it. Elvora reads
/// these numbers; it never estimates a frame the runtime did not print.
public struct VXFrameSample: Equatable, Sendable {
    public let frameTimeMS: Double
    public let preparingMS: Double
    public let gpuMS: Double
    public let drawsPerFrame: Int

    public init(frameTimeMS: Double, preparingMS: Double, gpuMS: Double, drawsPerFrame: Int) {
        self.frameTimeMS = frameTimeMS
        self.preparingMS = preparingMS
        self.gpuMS = gpuMS
        self.drawsPerFrame = drawsPerFrame
    }

    private static let pattern = try? NSRegularExpression(
        pattern: "[0-9]+(?:\\.[0-9]+)? fps, ([0-9]+(?:\\.[0-9]+)?) ms/frame \\(([0-9]+(?:\\.[0-9]+)?) preparing.*?;\\s*([0-9]+(?:\\.[0-9]+)?) on the GPU;.*?\\), ([0-9]+) draws/frame")

    /// Parses `30.0 fps, 33.4 ms/frame (0.8 preparing: ...; 7.7 on the GPU; ...), 11 draws/frame`.
    /// A line that does not carry every field is skipped rather than filled in.
    public static func parse(_ line: String) -> VXFrameSample? {
        guard let pattern else { return nil }
        let range = NSRange(line.startIndex..., in: line)
        guard let match = pattern.firstMatch(in: line, options: [], range: range) else { return nil }
        func number(_ index: Int) -> Double? {
            guard let range = Range(match.range(at: index), in: line) else { return nil }
            return Double(line[range])
        }
        guard let frameTime = number(1), let preparing = number(2),
              let gpu = number(3), let draws = number(4) else { return nil }
        return VXFrameSample(frameTimeMS: frameTime, preparingMS: preparing,
                             gpuMS: gpu, drawsPerFrame: Int(draws))
    }
}

/// The measured frames of one run, after the warm-up frames are dropped. The percentiles are
/// nearest-rank over the frames the runtime printed; nothing here is modelled.
public struct VXFrameSummary: Equatable, Sendable {
    public let frames: Int
    public let skippedWarmupFrames: Int
    /// Frame lines after the warm-up that carried no positive frame time. They are not measured
    /// evidence, so they are excluded from every other field and counted here instead of vanishing.
    public let unmeasurableFrames: Int
    public let medianFrameTimeMS: Double
    public let p95FrameTimeMS: Double
    public let maxFrameTimeMS: Double
    public let medianPreparingMS: Double
    public let medianGPUMS: Double
    public let medianDrawsPerFrame: Int

    public var medianFPS: Double { medianFrameTimeMS > 0 ? 1_000 / medianFrameTimeMS : 0 }

    /// The same evidence as JSON fields, without the path or a recorded flag.
    public var fields: [String: Any] {
        ["frames": frames,
         "skipped_warmup_frames": skippedWarmupFrames,
         "unmeasurable_frames": unmeasurableFrames,
         "median_frame_time_ms": medianFrameTimeMS,
         "median_fps": medianFPS,
         "p95_frame_time_ms": p95FrameTimeMS,
         "max_frame_time_ms": maxFrameTimeMS,
         "median_preparing_ms": medianPreparingMS,
         "median_gpu_ms": medianGPUMS,
         "median_draws_per_frame": medianDrawsPerFrame]
    }

    /// The one-line human report. It is built here so the CLI and the tests cannot drift apart.
    public var report: String {
        var text = "\(frames) frames (first \(skippedWarmupFrames) skipped)"
        if unmeasurableFrames > 0 {
            text += ", \(unmeasurableFrames) unmeasurable left out"
        }
        text += String(format: " · p50 %.2f ms (%.1f fps) · p95 %.2f ms · max %.2f ms · prep %.1f ms · GPU %.1f ms · %d draws/frame",
                       medianFrameTimeMS, medianFPS, p95FrameTimeMS, maxFrameTimeMS,
                       medianPreparingMS, medianGPUMS, medianDrawsPerFrame)
        return text
    }
}

/// Why a finished log did not become a frame summary. Every case carries the counts it saw, so a
/// refusal explains the log instead of guessing at it.
public enum VXFrameLogError: Error, Equatable {
    case notFound(path: String)
    /// The path exists but its bytes are not UTF-8 text. A file that is there is not "missing".
    case unreadable(path: String)
    case noFrames(path: String)
    case noPositiveFrameTime(path: String, lines: Int)
    case nothingMeasurableAfterWarmup(path: String, lines: Int, warmup: Int)

    public var isNotFound: Bool {
        if case .notFound = self { return true }
        return false
    }

    public var message: String {
        switch self {
        case .notFound(let path):
            return "VORTEX log not found: \(path)"
        case .unreadable(let path):
            return "\(path) exists but could not be read as UTF-8 text. A VORTEX log is the runtime's text output."
        case .noFrames(let path):
            return "No host frame lines were found in \(path). A run only reports the frames the runtime measured; this log has none."
        case .noPositiveFrameTime(let path, let lines):
            return "\(path) has \(lines) frame line(s), but none with a positive frame time. There is nothing measured to summarise."
        case .nothingMeasurableAfterWarmup(let path, let lines, let warmup):
            return "\(path) has \(lines) frame line(s); nothing measurable is left after the \(warmup)-frame warm-up. Pass --warmup 0 to include the earlier frames."
        }
    }
}

/// Reads the runtime's own frame report out of a finished VORTEX log. This is the only path in Elvora
/// that turns a log into frame times, and it reports exactly what the runtime printed.
public enum VXFrameLog {
    /// The warm-up Elvora's own command uses when the caller does not pass one. The library
    /// itself never defaults this; the constant is shared so the command and its help agree.
    public static let defaultWarmupFrames = 5

    public static func samples(in text: String) -> [VXFrameSample] {
        text.split(separator: "\n").compactMap { VXFrameSample.parse(String($0)) }
    }

    /// Reads `path`, then summarises it. A missing file, a log without frame lines, a log whose
    /// frame times are all zero and a log that the warm-up empties are four different answers.
    public static func read(path: String, warmupFrames: Int = defaultWarmupFrames) throws -> VXFrameSummary {
        guard FileManager.default.fileExists(atPath: path) else {
            throw VXFrameLogError.notFound(path: path)
        }
        guard let text = try? String(contentsOfFile: path, encoding: .utf8) else {
            throw VXFrameLogError.unreadable(path: path)
        }
        return try summary(in: text, path: path, warmupFrames: warmupFrames)
    }

    /// Summarises `text`, reporting a refusal with the exact counts it saw.
    public static func summary(in text: String, path: String, warmupFrames: Int) throws -> VXFrameSummary {
        let samples = samples(in: text)
        guard !samples.isEmpty else { throw VXFrameLogError.noFrames(path: path) }
        guard samples.contains(where: { $0.frameTimeMS > 0 }) else {
            throw VXFrameLogError.noPositiveFrameTime(path: path, lines: samples.count)
        }
        guard let summary = summarize(samples, warmupFrames: warmupFrames) else {
            throw VXFrameLogError.nothingMeasurableAfterWarmup(
                path: path, lines: samples.count, warmup: max(0, warmupFrames))
        }
        return summary
    }

    /// The caller owns the warm-up policy; the library does not default it.
    public static func summarize(_ samples: [VXFrameSample], warmupFrames: Int) -> VXFrameSummary? {
        let warmup = max(0, warmupFrames)
        // A frame the runtime printed without a positive time is not measured evidence, and it is
        // not counted as one: every field below describes the same set of frames.
        let afterWarmup = samples.dropFirst(warmup)
        let measured = afterWarmup.filter { $0.frameTimeMS > 0 }
        guard !measured.isEmpty else { return nil }
        let frameTimes = measured.map(\.frameTimeMS).sorted()
        let preparing = measured.map(\.preparingMS).sorted()
        let gpu = measured.map(\.gpuMS).sorted()
        let draws = measured.map(\.drawsPerFrame).sorted()
        return VXFrameSummary(frames: measured.count,
                              skippedWarmupFrames: warmup,
                              unmeasurableFrames: afterWarmup.count - measured.count,
                              medianFrameTimeMS: percentile(frameTimes, 0.5),
                              p95FrameTimeMS: percentile(frameTimes, 0.95),
                              maxFrameTimeMS: frameTimes[frameTimes.count - 1],
                              medianPreparingMS: percentile(preparing, 0.5),
                              medianGPUMS: percentile(gpu, 0.5),
                              medianDrawsPerFrame: lowerMedian(draws))
    }

    /// Nearest rank: with 20 frames the 95th percentile is the 19th sorted frame, not an
    /// interpolation that no frame reached.
    private static func percentile(_ sorted: [Double], _ fraction: Double) -> Double {
        guard !sorted.isEmpty else { return 0 }
        let rank = Int((fraction * Double(sorted.count)).rounded(.up)) - 1
        return sorted[min(max(rank, 0), sorted.count - 1)]
    }

    /// The lower median, the same frame `percentile(_, 0.5)` picks, without a detour through
    /// `Double`.
    private static func lowerMedian(_ sorted: [Int]) -> Int {
        guard !sorted.isEmpty else { return 0 }
        return sorted[(sorted.count - 1) / 2]
    }
}
