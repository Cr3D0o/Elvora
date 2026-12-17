import Darwin
import Foundation

/// The native Xbox path: ARCANE's read-only `xbox-stages` report and its bounded native
/// `xbox-start` attempt. The start maps and binds the title, runs its TLS callbacks and guest entry
/// for a fixed instruction budget, and reports the first exact stop. The engine has a genuine
/// Metal-backed D3D12.X device and resource backend, but presents no frame, writes no game file
/// and never starts VIctory.
public enum ArcanePlay {
    /// A report is text on a pipe: anything past this is not a report, and is cut rather than
    /// held in memory whole.
    public static let largestReport = 8 << 20

    /// Every stage that must be backed by successful evidence before a title can be called fully
    /// supported. A static report alone is not execution evidence.
    public static let requiredStages = ["D", "F", "G", "H", "I", "J", "K"]

    private static let blockedStates: Set<String> = ["BLOCKED", "REJECTED", "MISSING", "UNSUPPORTED"]
    private static let partialStates: Set<String> = ["PARTIAL", "STOPPED"]
    private static let knownStates: Set<String> = [
        "READY", "PARTIAL", "STOPPED", "BLOCKED", "REJECTED", "MISSING", "UNSUPPORTED",
        "NOT RUN", "NOT PRESENT",
    ]

    /// The first native-start milestone runs the real entry for this many guest instructions.
    public static let defaultStartInstructions = 10_000_000

    /// Diagnostic-only budget for reaching GTA VI's D3D12.X device call through the app. The
    /// normal Play path keeps `defaultStartInstructions`; only an explicit environment opt-in
    /// runs this longer budget.
    public static let diagnosticStartInstructions = 290_000_000
    public static let diagnosticStartTimeout: TimeInterval = 300

    public struct Stage: Equatable, Sendable {
        public let code: String
        public let name: String
        public let state: String
        public let detail: String

        public init(code: String, name: String, state: String, detail: String) {
            self.code = code
            self.name = name
            self.state = state
            self.detail = detail
        }

        /// The line as ARCANE printed it, with the detail after the em dash.
        public var line: String {
            detail.isEmpty ? "\(code) \(name): \(state)" : "\(code) \(name): \(state) — \(detail)"
        }

        public var isReady: Bool { state == "READY" }
    }

    public struct Report: Equatable, Sendable {
        public let output: String
        public let stages: [String: Stage]
        /// True only when a bounded native start actually ran and produced this report.
        public let executed: Bool

        public init(output: String, stages: [String: Stage], executed: Bool = false) {
            self.output = output
            self.stages = stages
            self.executed = executed
        }

        public func stage(_ code: String) -> Stage? { stages[code] }

        /// The four-state outcome. A static inspection, a missing stage or an unknown state is
        /// never promoted to a success claim.
        public var status: CompatibilityStatus {
            let blocked = ArcanePlay.blockedStates
            let partial = ArcanePlay.partialStates
            let known = ArcanePlay.knownStates
            let required = ArcanePlay.requiredStages

            guard executed else {
                // H and J are always BLOCKED in the static command because it does not run a
                // guest, create a frame or present one. Those are limitations, not a test
                // failure. Only a definitive static import/API/asset blocker can prove
                // unsupported without execution.
                let proofStages: Set<String> = ["D", "F", "G", "I"]
                if required.contains(where: {
                    proofStages.contains($0) && potentiallyBlocked($0, blocked)
                }) {
                    return .unsupported
                }
                return .notTested
            }
            if required.contains(where: { potentiallyBlocked($0, blocked) }) {
                return .unsupported
            }
            guard required.allSatisfy({ stages[$0] != nil }) else { return .notTested }
            guard required.allSatisfy({ known.contains(stages[$0]?.state ?? "") }) else {
                return .notTested
            }
            if required.allSatisfy({ stages[$0]?.isReady == true }) {
                return .fullySupported
            }
            if required.contains(where: { partial.contains(stages[$0]?.state ?? "") }) {
                return .partiallySupported
            }
            return .notTested
        }

        /// Only a fully supported result can produce a success message or unlock Play.
        public var isPlayable: Bool { status == .fullySupported }

        /// Every required stage that is not READY, in report order. A stage the report omitted is
        /// shown as not run rather than silently treated as ready.
        public var blockers: [Stage] {
            ArcanePlay.requiredStages.compactMap { code in
                if let stage = stages[code] { return stage.isReady ? nil : stage }
                return Stage(code: code,
                             name: ArcanePlay.stageName(code),
                             state: "NOT RUN",
                             detail: "the check did not report this stage")
            }
        }

        /// The outcome label and exact evidence gaps. A staged or partial report can never show
        /// ARCANE's old success sentence.
        public var summary: String {
            if status == .fullySupported {
                return "\(status.label): ARCANE passed all required Xbox checks."
            }
            var lines = ["\(status.label): ARCANE did not establish full compatibility."]
            if !executed {
                lines.append("No bounded native start ran; static checks cannot prove compatibility.")
            }
            lines.append(contentsOf: blockers.map(\.line))
            if let verdict = output
                .split(separator: "\n", omittingEmptySubsequences: false)
                .map({ $0.trimmingCharacters(in: .whitespacesAndNewlines) })
                .first(where: { $0.hasPrefix("verdict:") }) {
                lines.append(verdict)
            }
            return lines.joined(separator: "\n")
        }

        private func potentiallyBlocked(_ code: String, _ blocked: Set<String>) -> Bool {
            guard let state = stages[code]?.state else { return false }
            return blocked.contains(state)
        }
    }

    public struct Failure: LocalizedError, Equatable, Sendable {
        public let title: String
        public let message: String

        public init(_ title: String, _ message: String) {
            self.title = title
            self.message = message
        }

        public var errorDescription: String? { "\(title). \(message)" }
    }

    /// One bounded ARCANE run the caller can stop. Cancelling terminates the engine, not only the
    /// waiting Swift task, so a restart or quit cannot leave a child behind.
    public final class Run: @unchecked Sendable {
        private let lock = NSLock()
        private var process: Process?
        private var cancelled = false
        private var timedOut = false
        private var overflow = false
        private var readFailed = false

        public init() {}

        public func cancel() {
            lock.lock()
            cancelled = true
            let process = self.process
            self.process = nil
            lock.unlock()
            if let process { ArcanePlay.stop(process) }
        }

        /// False when the run was cancelled while the process was starting.
        fileprivate func attach(_ process: Process) -> Bool {
            lock.lock()
            defer { lock.unlock() }
            guard !cancelled else { return false }
            self.process = process
            return true
        }

        fileprivate func detach() {
            lock.lock()
            process = nil
            lock.unlock()
        }

        fileprivate func timeOut() {
            lock.lock()
            let running = process?.isRunning == true
            if running { timedOut = true }
            let process = running ? self.process : nil
            self.process = nil
            lock.unlock()
            if let process { ArcanePlay.stop(process) }
        }

        fileprivate func reachedLimit() {
            lock.lock()
            let process = self.process
            overflow = true
            self.process = nil
            lock.unlock()
            if let process { ArcanePlay.stop(process) }
        }

        fileprivate func failedToRead() {
            lock.lock()
            let process = self.process
            readFailed = true
            self.process = nil
            lock.unlock()
            if let process { ArcanePlay.stop(process) }
        }

        fileprivate var wasCancelled: Bool {
            lock.lock()
            defer { lock.unlock() }
            return cancelled
        }

        fileprivate var didTimeOut: Bool {
            lock.lock()
            defer { lock.unlock() }
            return timedOut
        }

        fileprivate var didOverflow: Bool {
            lock.lock()
            defer { lock.unlock() }
            return overflow
        }

        fileprivate var didReadFail: Bool {
            lock.lock()
            defer { lock.unlock() }
            return readFailed
        }
    }

    /// Runs `arcane xbox-stages <title>` with both streams captured. The title is only read by
    /// ARCANE's loader; this method does not stage it, run it or write beside it.
    public static func inspect(title: URL, engine: URL? = nil, timeout: TimeInterval = 120,
                               run: Run? = nil) throws -> Report {
        let manager = FileManager.default
        guard let tool = engine ?? ArcaneEngine.locate() else {
            throw Failure("ARCANE is missing",
                          "Build the engine with scripts/build-rust.sh or set ELVORA_ENGINE.")
        }
        guard manager.fileExists(atPath: tool.path) else {
            throw Failure("ARCANE is missing",
                          "No engine was found at \(tool.path).")
        }
        guard manager.isExecutableFile(atPath: tool.path) else {
            throw Failure("ARCANE is not executable",
                          "The engine at \(tool.path) is not executable.")
        }
        guard manager.fileExists(atPath: title.path) else {
            throw Failure("The Xbox title cannot be read",
                          "The image at \(title.path) is no longer there.")
        }
        guard manager.isReadableFile(atPath: title.path) else {
            throw Failure("The Xbox title cannot be read",
                          "The image at \(title.path) is not readable.")
        }

        let process = Process()
        process.executableURL = tool
        process.arguments = ["xbox-stages", title.path]
        let output = Pipe()
        process.standardOutput = output
        process.standardError = output

        do {
            try process.run()
        } catch {
            throw Failure("ARCANE could not start",
                          "\(tool.path): \(error.localizedDescription)")
        }

        let state = run ?? Run()
        guard state.attach(process) else {
            state.detach()
            stop(process)
            process.waitUntilExit()
            throw Failure("ARCANE check was stopped", "The Xbox check was cancelled before it could read the title.")
        }
        let watchdog = DispatchWorkItem { state.timeOut() }
        DispatchQueue.global(qos: .utility)
            .asyncAfter(deadline: .now() + max(0.1, timeout), execute: watchdog)
        defer {
            watchdog.cancel()
            state.detach()
        }

        var data = Data()
        let handle = output.fileHandleForReading
        while !state.didTimeOut, !state.didOverflow, !state.wasCancelled {
            let chunk: Data
            do {
                guard let read = try handle.read(upToCount: 64 * 1024), !read.isEmpty else { break }
                chunk = read
            } catch {
                state.failedToRead()
                break
            }
            data.append(chunk)
            if data.count > largestReport {
                data = Data(data.prefix(largestReport))
                state.reachedLimit()
                break
            }
        }
        process.waitUntilExit()

        let text = String(decoding: data, as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if state.didReadFail {
            throw Failure("ARCANE output could not be read", "The engine's report pipe failed before it finished.")
        }
        if state.wasCancelled {
            throw Failure("ARCANE check was stopped", "The Xbox check was cancelled.")
        }
        if state.didTimeOut {
            let seconds = max(1, Int(timeout.rounded()))
            throw Failure("ARCANE took too long",
                          "The Xbox check took longer than \(seconds) seconds and was stopped"
                          + (text.isEmpty ? "." : ":\n\n\(text)"))
        }
        if state.didOverflow {
            throw Failure("ARCANE printed too much",
                          "The Xbox check's report was larger than \(largestReport / (1 << 20)) MB and was stopped.")
        }
        guard process.terminationStatus == 0 else {
            throw Failure("ARCANE could not read this title",
                          text.isEmpty ? "ARCANE stopped with status \(process.terminationStatus)." : text)
        }
        guard !text.isEmpty else {
            throw Failure("ARCANE said nothing",
                          "The Xbox check exited without a report.")
        }
        return parse(text, executed: false)
    }

    /// Runs `arcane xbox-start <title> --execute <n>`: the first bounded native-start milestone.
    /// It executes real guest code and returns the exact budget, TLS failure or runtime stop. It
    /// never claims a frame; H and J stay blocked until the engine has a device and presenter.
    public static func start(title: URL, engine: URL? = nil,
                             instructions: Int = defaultStartInstructions,
                             timeout: TimeInterval = 180, run: Run? = nil) throws -> Report {
        guard instructions > 0 else {
            throw Failure("ARCANE start needs an instruction budget",
                          "The native start needs at least one guest instruction.")
        }
        let manager = FileManager.default
        guard let tool = engine ?? ArcaneEngine.locate() else {
            throw Failure("ARCANE is missing",
                          "Build the engine with scripts/build-rust.sh or set ELVORA_ENGINE.")
        }
        guard manager.fileExists(atPath: tool.path) else {
            throw Failure("ARCANE is missing",
                          "No engine was found at \(tool.path).")
        }
        guard manager.isExecutableFile(atPath: tool.path) else {
            throw Failure("ARCANE is not executable",
                          "The engine at \(tool.path) is not executable.")
        }
        guard manager.fileExists(atPath: title.path) else {
            throw Failure("The Xbox title cannot be read",
                          "The image at \(title.path) is no longer there.")
        }
        guard manager.isReadableFile(atPath: title.path) else {
            throw Failure("The Xbox title cannot be read",
                          "The image at \(title.path) is not readable.")
        }

        let process = Process()
        process.executableURL = tool
        process.arguments = ["xbox-start", title.path, "--execute", String(instructions)]
        let output = Pipe()
        process.standardOutput = output
        process.standardError = output

        do {
            try process.run()
        } catch {
            throw Failure("ARCANE could not start",
                          "\(tool.path): \(error.localizedDescription)")
        }

        let state = run ?? Run()
        guard state.attach(process) else {
            state.detach()
            stop(process)
            process.waitUntilExit()
            throw Failure("ARCANE start was stopped",
                          "The native start was cancelled before it could read the title.")
        }
        let watchdog = DispatchWorkItem { state.timeOut() }
        DispatchQueue.global(qos: .utility)
            .asyncAfter(deadline: .now() + max(0.1, timeout), execute: watchdog)
        defer {
            watchdog.cancel()
            state.detach()
        }

        var data = Data()
        let handle = output.fileHandleForReading
        while !state.didTimeOut, !state.didOverflow, !state.wasCancelled {
            let chunk: Data
            do {
                guard let read = try handle.read(upToCount: 64 * 1024), !read.isEmpty else { break }
                chunk = read
            } catch {
                state.failedToRead()
                break
            }
            data.append(chunk)
            if data.count > largestReport {
                data = Data(data.prefix(largestReport))
                state.reachedLimit()
                break
            }
        }
        process.waitUntilExit()

        let text = String(decoding: data, as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if state.didReadFail {
            throw Failure("ARCANE output could not be read", "The engine's report pipe failed before it finished.")
        }
        if state.wasCancelled {
            throw Failure("ARCANE start was stopped", "The native start was cancelled.")
        }
        if state.didTimeOut {
            let seconds = max(1, Int(timeout.rounded()))
            throw Failure("ARCANE took too long",
                          "The native start took longer than \(seconds) seconds and was stopped"
                          + (text.isEmpty ? "." : ":\n\n\(text)"))
        }
        if state.didOverflow {
            throw Failure("ARCANE printed too much",
                          "The native start's report was larger than \(largestReport / (1 << 20)) MB and was stopped.")
        }
        guard process.terminationStatus == 0 else {
            throw Failure("ARCANE could not run this title",
                          text.isEmpty ? "ARCANE stopped with status \(process.terminationStatus)." : text)
        }
        guard !text.isEmpty else {
            throw Failure("ARCANE said nothing",
                          "The native start exited without a report.")
        }
        return parse(text, executed: true)
    }

    /// Parses the stage lines and ignores `image:`, `verdict:` and other free-form lines.
    public static func parse(_ output: String, executed: Bool = false) -> Report {
        var stages: [String: Stage] = [:]
        for raw in output.split(separator: "\n", omittingEmptySubsequences: false) {
            let line = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard let colon = line.firstIndex(of: ":") else { continue }
            let head = String(line[..<colon]).trimmingCharacters(in: .whitespaces)
            let rest = String(line[line.index(after: colon)...]).trimmingCharacters(in: .whitespaces)
            let fields = head.split(whereSeparator: { $0 == " " || $0 == "\t" })
            guard fields.count >= 2 else { continue }
            let code = String(fields[0])
            guard code.first?.isUppercase == true,
                  code.allSatisfy({ $0.isUppercase || $0.isNumber || $0 == "-" }) else { continue }
            let name = fields.dropFirst().joined(separator: " ")
            guard !name.isEmpty else { continue }

            let split = splitStateAndDetail(rest)
            guard !split.state.isEmpty else { continue }
            stages[code] = Stage(code: code, name: name, state: split.state, detail: split.detail)
        }
        return Report(output: output.trimmingCharacters(in: .whitespacesAndNewlines),
                      stages: stages, executed: executed)
    }

    private static func splitStateAndDetail(_ text: String) -> (state: String, detail: String) {
        for separator in [" — ", " – ", " - "] {
            if let range = text.range(of: separator) {
                return (String(text[..<range.lowerBound]).trimmingCharacters(in: .whitespaces),
                        String(text[range.upperBound...]).trimmingCharacters(in: .whitespaces))
            }
        }
        return (text.trimmingCharacters(in: .whitespaces), "")
    }

    private static func stageName(_ code: String) -> String {
        switch code {
        case "D": return "IAT"
        case "F": return "ENTRY"
        case "G": return "GDK"
        case "H": return "GFX"
        case "I": return "ASSET"
        case "J": return "RENDER"
        case "K": return "START"
        default: return "STAGE"
        }
    }

    /// SIGTERM first, then SIGKILL for a child that ignores it, so the deadline is absolute.
    private static func stop(_ process: Process) {
        guard process.isRunning else { return }
        process.terminate()
        let pid = process.processIdentifier
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 2) {
            if process.isRunning { kill(pid, SIGKILL) }
        }
    }
}
