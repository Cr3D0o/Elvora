import Foundation

/// One host frame report line from a VORTEX runtime log, exactly as the runtime measured it.
///
/// The runtime prints an aggregate roughly every five seconds, not one line per presented frame.
/// `frameTimeMS` is therefore the average over that report window. The summary says so; a p99 of
/// these windows is not a per-frame p99 and is never presented as one.
public struct VXFrameSample: Codable, Equatable, Sendable {
    public let frameTimeMS: Double
    public let preparingMS: Double
    public let gpuMS: Double
    public let drawsPerFrame: Int
    /// Host copies into textures, from the same report line. Optional so an older runtime line
    /// that does not print the breakdown still parses.
    public let copiesMBPerFrame: Double?
    public let texturesMBPerFrame: Double?
    public let copiesBackMBPerFrame: Double?
    /// The runtime's own `dropped N without a host pipeline` value, which is dropped draw calls or
    /// dispatches per frame in this report window, **not presented frames**. Nil when the line did
    /// not carry it: a missing counter is not a measured zero.
    public let droppedPerFrame: Double?

    public init(frameTimeMS: Double, preparingMS: Double, gpuMS: Double, drawsPerFrame: Int,
                copiesMBPerFrame: Double? = nil, texturesMBPerFrame: Double? = nil,
                copiesBackMBPerFrame: Double? = nil, droppedPerFrame: Double? = nil) {
        self.frameTimeMS = frameTimeMS
        self.preparingMS = preparingMS
        self.gpuMS = gpuMS
        self.drawsPerFrame = drawsPerFrame
        self.copiesMBPerFrame = copiesMBPerFrame
        self.texturesMBPerFrame = texturesMBPerFrame
        self.copiesBackMBPerFrame = copiesBackMBPerFrame
        self.droppedPerFrame = droppedPerFrame
    }

    /// Parses `30.0 fps, 33.4 ms/frame (0.8 preparing: ...; 7.7 on the GPU; ...), 11 draws/frame`.
    /// A line that does not carry the core fields is skipped rather than filled in. The line
    /// grammar and optional counters live in `elvora-vortex::frame_log`.
    public static func parse(_ line: String) throws -> VXFrameSample? {
        try RustBackend.frameLogParse(text: line).samples.first
    }
}

/// The measured frame report of one run, after the warm-up report windows are dropped.
///
/// The percentiles are nearest-rank over the runtime's five-second aggregate report lines. They
/// describe report-window frame-time averages, not individual presented frames. Every field says
/// what it measured, and a missing optional counter remains nil rather than becoming zero.
public struct VXFrameSummary: Codable, Equatable, Sendable {
    /// The runtime prints one aggregate line every five seconds. This is the basis of every
    /// percentile below; it is recorded in reports so a reader cannot mistake it for per-frame
    /// capture.
    public static let reportWindowSeconds: Double = 5
    public static let measurementBasis = "runtime 5-second aggregate report windows"

    /// Number of measurable report windows after warm-up. The name is kept for compatibility with
    /// older evidence; `reportWindows` is the unambiguous spelling.
    public let frames: Int
    public let skippedWarmupFrames: Int
    /// Report lines after the warm-up that carried no positive frame time. They are not measured
    /// evidence, so they are excluded from every other field and counted here instead of vanishing.
    public let unmeasurableFrames: Int
    public let medianFrameTimeMS: Double
    public let p95FrameTimeMS: Double
    public let p99FrameTimeMS: Double
    public let maxFrameTimeMS: Double
    public let minFrameTimeMS: Double
    public let meanFrameTimeMS: Double
    /// Mean of the slowest 1% of report windows, used for the 1%-low FPS. This is a report-window
    /// low, not a per-frame capture.
    public let slowestOnePercentMeanFrameTimeMS: Double
    /// Population standard deviation of the report-window averages.
    public let frameTimeStdDevMS: Double
    public let medianPreparingMS: Double
    public let medianGPUMS: Double
    public let medianDrawsPerFrame: Int
    public let medianCopiesMBPerFrame: Double?
    public let medianTexturesMBPerFrame: Double?
    public let medianCopiesBackMBPerFrame: Double?
    /// The runtime's dropped-draws-per-frame counter, across report windows that printed it. The
    /// runtime does not report dropped presented frames, so this summary never derives one.
    public let droppedPerFrameMedian: Double?
    public let droppedPerFrameMax: Double?
    public let droppedFrameReports: Int
    /// Lines that looked like the runtime's frame report but did not carry the required core
    /// fields. They are counted and reported, never silently treated as absent evidence.
    public let unparsedFrameLines: Int
    /// Slow report-window diagnostics in the spirit of VODKA's long-frame checks. The input is
    /// the runtime's 5-second aggregate report window, so these count slow windows, never
    /// per-frame hitches. Optional so evidence written before these fields still decodes.
    public let slowWindowThresholdMS: Double?
    public let slowWindowCount: Int?
    public let slowWindowPercent: Double?
    /// Longest consecutive sequence of measured windows at or above `slowWindowThresholdMS`.
    public let longestSlowRunWindows: Int?
    public let severeSlowWindowThresholdMS: Double?
    public let severeSlowWindowCount: Int?
    /// Median preparing and GPU times across the slow windows only; nil when none were slow
    /// or when the older summary did not carry these diagnostics.
    public let medianPreparingOnSlowWindowsMS: Double?
    public let medianGPUOnSlowWindowsMS: Double?

    public var reportWindows: Int { frames }
    public var medianFPS: Double { medianFrameTimeMS > 0 ? 1_000 / medianFrameTimeMS : 0 }
    public var meanFPS: Double { meanFrameTimeMS > 0 ? 1_000 / meanFrameTimeMS : 0 }
    public var p95FPS: Double { p95FrameTimeMS > 0 ? 1_000 / p95FrameTimeMS : 0 }
    public var p99FPS: Double { p99FrameTimeMS > 0 ? 1_000 / p99FrameTimeMS : 0 }
    /// 1%-low FPS from the mean of the slowest 1% of report windows.
    public var onePercentLowFPS: Double {
        slowestOnePercentMeanFrameTimeMS > 0 ? 1_000 / slowestOnePercentMeanFrameTimeMS : 0
    }
    /// Coefficient of variation of the report-window averages, in percent. Smaller is steadier,
    /// but this is not a per-frame pacing measurement.
    public var frameTimeCVPercent: Double {
        meanFrameTimeMS > 0 ? frameTimeStdDevMS / meanFrameTimeMS * 100 : 0
    }

    /// Compact slow-window text for the panel and report. Nil for older evidence that predates
    /// the diagnostics, so an old summary never claims zero slow windows.
    public var slowWindowSummary: String? {
        guard let threshold = slowWindowThresholdMS, let count = slowWindowCount,
              let percent = slowWindowPercent, let severeThreshold = severeSlowWindowThresholdMS,
              let severe = severeSlowWindowCount else { return nil }
        var text = String(format: "slow report windows ≥%.0f ms: %d (%.1f%%) · ≥%.0f ms: %d",
                          threshold, count, percent, severeThreshold, severe)
        if let run = longestSlowRunWindows, run > 1 {
            text += " · longest slow run \(run) windows"
        }
        if let preparing = medianPreparingOnSlowWindowsMS,
           let gpu = medianGPUOnSlowWindowsMS {
            text += String(format: " · slow-window prep %.1f ms / GPU %.1f ms", preparing, gpu)
        }
        return text
    }

    /// The same evidence as JSON fields, without the path or a recorded flag.
    public var fields: [String: Any] {
        var values: [String: Any] = [
            "frame_time_basis": Self.measurementBasis,
            "report_window_seconds": Self.reportWindowSeconds,
            "frames": frames,
            "report_windows": reportWindows,
            "skipped_warmup_frames": skippedWarmupFrames,
            "unmeasurable_frames": unmeasurableFrames,
            "median_frame_time_ms": medianFrameTimeMS,
            "median_fps": medianFPS,
            "p95_frame_time_ms": p95FrameTimeMS,
            "p95_fps": p95FPS,
            "p99_frame_time_ms": p99FrameTimeMS,
            "p99_fps": p99FPS,
            "max_frame_time_ms": maxFrameTimeMS,
            "min_frame_time_ms": minFrameTimeMS,
            "mean_frame_time_ms": meanFrameTimeMS,
            "mean_fps": meanFPS,
            "slowest_one_percent_mean_frame_time_ms": slowestOnePercentMeanFrameTimeMS,
            "one_percent_low_fps": onePercentLowFPS,
            "frame_time_stddev_ms": frameTimeStdDevMS,
            "frame_time_cv_percent": frameTimeCVPercent,
            "median_preparing_ms": medianPreparingMS,
            "median_gpu_ms": medianGPUMS,
            "median_draws_per_frame": medianDrawsPerFrame,
        ]
        values["median_copies_mb_per_frame"] = medianCopiesMBPerFrame ?? NSNull()
        values["median_textures_mb_per_frame"] = medianTexturesMBPerFrame ?? NSNull()
        values["median_copy_back_mb_per_frame"] = medianCopiesBackMBPerFrame ?? NSNull()
        values["dropped_draws_per_frame_median"] = droppedPerFrameMedian ?? NSNull()
        values["dropped_draws_per_frame_max"] = droppedPerFrameMax ?? NSNull()
        values["dropped_draws_frame_reports"] = droppedFrameReports
        values["unparsed_frame_lines"] = unparsedFrameLines
        values["dropped_frames"] = NSNull()
        values["dropped_frames_basis"] = "the runtime reports dropped draws, not presented frames"
        values["slow_window_threshold_ms"] = slowWindowThresholdMS ?? NSNull()
        values["slow_window_count"] = slowWindowCount ?? NSNull()
        values["slow_window_percent"] = slowWindowPercent ?? NSNull()
        values["longest_slow_run_windows"] = longestSlowRunWindows ?? NSNull()
        values["severe_slow_window_threshold_ms"] = severeSlowWindowThresholdMS ?? NSNull()
        values["severe_slow_window_count"] = severeSlowWindowCount ?? NSNull()
        values["median_preparing_on_slow_windows_ms"] = medianPreparingOnSlowWindowsMS ?? NSNull()
        values["median_gpu_on_slow_windows_ms"] = medianGPUOnSlowWindowsMS ?? NSNull()
        return values
    }

    /// The one-line human report. It is built here so the CLI and the tests cannot drift apart.
    public var report: String {
        var text = "\(frames) report window(s) (first \(skippedWarmupFrames) skipped)"
        if unmeasurableFrames > 0 {
            text += ", \(unmeasurableFrames) unmeasurable left out"
        }
        if unparsedFrameLines > 0 {
            text += ", \(unparsedFrameLines) frame line(s) could not be parsed"
        }
        text += String(format: " · p50 %.2f ms (%.1f fps) · p95 %.2f ms · p99 %.2f ms · max %.2f ms · 1%% low %.1f fps · report CV %.1f%% · prep %.1f ms · GPU %.1f ms · %d draws/frame",
                       medianFrameTimeMS, medianFPS, p95FrameTimeMS, p99FrameTimeMS,
                       maxFrameTimeMS, onePercentLowFPS, frameTimeCVPercent,
                       medianPreparingMS, medianGPUMS, medianDrawsPerFrame)
        if let droppedPerFrameMedian {
            text += String(format: " · dropped draws %.2f/frame", droppedPerFrameMedian)
        } else {
            text += " · dropped draws not reported"
        }
        if let slow = slowWindowSummary {
            text += " · \(slow)"
        }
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
    case malformedOnly(path: String, unparsed: Int)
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
        case .malformedOnly(let path, let unparsed):
            return "\(path) has \(unparsed) frame line(s), but every one lost a required field. They are counted, not silently dropped; no frame time is measurable."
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

    /// Parses every frame report line and counts the lines that looked like one but lost a core
    /// field. The line scan and count live in `elvora-vortex::frame_log`.
    public static func parse(in text: String) throws -> (samples: [VXFrameSample], unparsed: Int) {
        try RustBackend.frameLogParse(text: text)
    }

    public static func samples(in text: String) throws -> [VXFrameSample] {
        try parse(in: text).samples
    }

    /// The runtime's own build line (`build          Series …`), for a frame-only report. This is
    /// read as written; it is never inferred from an Elvora build or a file timestamp.
    public static func runtimeBuild(in text: String) throws -> String? {
        try RustBackend.frameLogRuntimeBuild(text: text)
    }

    /// Reads `path`, then summarises it in Rust. A missing file, a log without frame lines, a log
    /// whose frame times are all zero and a log that the warm-up empties are four different answers.
    public static func read(path: String, warmupFrames: Int = defaultWarmupFrames) throws -> VXFrameSummary {
        try RustBackend.frameLogRead(path: path, warmupFrames: warmupFrames)
    }

    /// Summarises `text` in Rust, reporting a refusal with the exact counts it saw.
    public static func summary(in text: String, path: String, warmupFrames: Int) throws -> VXFrameSummary {
        try RustBackend.frameLogSummary(text: text, path: path, warmupFrames: warmupFrames)
    }

    /// The caller owns the warm-up policy; the library does not default it. The nearest-rank
    /// percentiles and report-window arithmetic live in `elvora-vortex::frame_log`.
    public static func summarize(_ samples: [VXFrameSample], warmupFrames: Int,
                                 unparsedFrameLines: Int = 0) throws -> VXFrameSummary? {
        try RustBackend.frameLogSummarize(samples: samples, warmupFrames: warmupFrames,
                                          unparsedFrameLines: unparsedFrameLines)
    }
}
