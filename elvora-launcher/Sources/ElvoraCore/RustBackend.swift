import Darwin
import Foundation

/// Runs the Rust conversion backend (`rust/core`) as a child process. The backend owns the
/// byte-level work: unwrapping SELF containers, reading and unpacking .ffpfsc PFS/PFSC images and
/// zip dumps, and writing a relinked executable's patches and output resolution. Swift keeps the
/// interface and the app bundle.
public enum RustBackend {
    public static let executableName = "elvora-backend"

    public struct Failure: LocalizedError {
        public let message: String
        public init(_ message: String) { self.message = message }
        public var errorDescription: String? { message }
    }

    /// The backend stopped because the interface asked it to; nothing it wrote is left.
    public struct Cancelled: Error {
        public init() {}
    }

    /// A structured domain error returned as JSON on exit status 4.
    public struct JSONCommandFailure: Error {
        public let object: [String: Any]
        public init(_ object: [String: Any]) { self.object = object }
    }

    /// Runs a JSON stdin/stdout command. Exit 0 returns the decoded JSON value; exit 4 returns
    /// the backend's structured error object for the caller to map to its typed Swift error.
    public static func jsonCommand(_ command: String, payload: [String: Any]) throws -> Any {
        let input = try JSONSerialization.data(withJSONObject: payload, options: [])
        let said = try run([command], input: input)
        if said.status == 4 {
            guard let object = (try? JSONSerialization.jsonObject(with: said.output)) as? [String: Any] else {
                throw Failure("the Rust conversion backend returned an invalid error for \(command)")
            }
            throw JSONCommandFailure(object)
        }
        guard said.status == 0 else { throw failed(said) }
        guard let object = try? JSONSerialization.jsonObject(with: said.output, options: [.fragmentsAllowed]) else {
            throw Failure("the Rust conversion backend returned invalid JSON for \(command)")
        }
        return object
    }

    /// Encodes a value as a JSON object with dates in seconds since 1970, matching the backend
    /// protocol. The result is suitable for JSONSerialization and for embedding in a request.
    public static func jsonObject<T: Encodable>(_ value: T) throws -> Any {
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .secondsSince1970
        encoder.outputFormatting = [.sortedKeys]
        let data = try encoder.encode(value)
        return try JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed])
    }

    /// Decodes a JSON value returned by a backend command using seconds-since-1970 dates.
    public static func decodeJSON<T: Decodable>(_ type: T.Type, from object: Any) throws -> T {
        let data = try JSONSerialization.data(withJSONObject: object, options: [.fragmentsAllowed])
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .secondsSince1970
        return try decoder.decode(type, from: data)
    }

    /// A decoded theme song: interleaved float samples, metadata and the loop range in frames.
    public struct ThemeSongRead: Sendable {
        public let sampleRate: Int
        public let channels: Int
        public let samples: [Float]
        public let loop: Range<Int>?
    }

    /// The cache identity fields computed by the Rust VORTEX crate.
    public struct CacheIdentityRead: Sendable {
        public let titleID: String
        public let build: String
        public let gameBytes: Int64
        public let gameHash: String
        public let runtimeHash: String
        public let host: String
        public let d3dMetalVersion: String
        public let profileHash: String
        public let executableName: String
        public let driverIdentity: String
        public let digest: String
    }

    /// Domain failures of the cache identity command. The backend returns them as structured JSON
    /// so Swift can raise the same typed errors callers already handle.
    public enum CacheIdentityFailure: Error, Equatable, Sendable {
        case missingTitle
        case unreadable(String)
        case notAFile(String)
    }

    /// Normalized manifest keys, the truncation flag and the canonical fingerprint.
    public struct ManifestBuildRead: Sendable {
        public let keys: [String]
        public let truncated: Bool
        public let fingerprint: String
    }

    /// Whether stored manifest keys are normalized and the stored fingerprint matches them.
    public struct ManifestVerifyRead: Sendable {
        public let keysValid: Bool
        public let fingerprintValid: Bool
    }

    /// One verified host-pipeline backup copy.
    public struct PrebuildBackupFileRead: Sendable {
        public let path: String
        public let bytes: Int64
        public let sha256: String
    }

    /// The verified copies made before a host prebuild starts.
    public struct PrebuildBackupRead: Sendable {
        public let hostLibrary: PrebuildBackupFileRead?
        public let prebuiltIndex: PrebuildBackupFileRead?
        public let pendingNext: PrebuildBackupFileRead?
        public let earlyPipelines: PrebuildBackupFileRead?
    }

    /// The verified keys of the runtime's prebuilt pipeline index.
    public struct PrebuildIndexRead: Sendable {
        public let verified: Bool
        public let keys: [String]
    }

    /// The runtime's warm done/bad ledger counts for one exact fingerprint.
    public struct WarmLedgerRead: Sendable {
        public let currentDone: Int
        public let currentBad: Int
        public let foreign: Int
        public let malformed: Int
        public let unreadable: Bool
        public let badKeys: [String]
    }

    /// One bounded cache report computed by the Rust report module.
    public struct CacheReportRead: Sendable {
        public let bytes: Int64
        public let files: Int
        public let reachedLimit: Bool
        public let shadersBytes: Int64
        public let pipelinesBytes: Int64
        public let libraryBytes: Int64
        public let earlyCount: Int
        public let warmDoneCount: Int
        public let warmBadCount: Int
        public let warmFingerprint: String?
        public let warmCurrentDoneCount: Int
        public let warmCurrentBadCount: Int
        public let warmForeignCount: Int
        public let warmMalformedCount: Int
        public let warmLedgerUnreadable: Bool
        public let prebuilt: Bool
        public let prebuildPartial: Bool
        public let driverBytes: Int64?
        public let driverModified: Date?
        public let libraryMapped: Bool?
    }

    /// Keeps one Rust evidence helper alive for the app process. Serial requests travel as one
    /// JSON line each, so a manifest, prebuild or frame summary request does not start the
    /// backend again.
    private final class EvidenceService: @unchecked Sendable {
        private struct TransportError: Error {
            let message: String
            let retryable: Bool

            init(message: String, retryable: Bool = true) {
                self.message = message
                self.retryable = retryable
            }
        }

        private let requestTimeout: TimeInterval = 5
        private let lock = NSLock()
        private var process: Process?
        private var executable: URL?
        private var input: FileHandle?
        private var output: FileHandle?
        private var buffer = Data()

        func prewarm() {
            lock.lock()
            defer { lock.unlock() }
            try? startIfNeeded()
        }

        func shutdown() {
            lock.lock()
            defer { lock.unlock() }
            stop()
        }

        #if DEBUG
        func killForTesting() {
            lock.lock()
            defer { lock.unlock() }
            if let process, process.isRunning {
                process.terminate()
                process.waitUntilExit()
            }
        }
        #endif

        func request(command: String, payload: [String: Any]) throws -> [String: Any] {
            lock.lock()
            defer { lock.unlock() }
            let firstDeadline = Date().addingTimeInterval(requestTimeout)
            do {
                return try exchange(command: command, payload: payload, deadline: firstDeadline)
            } catch let error as TransportError {
                stop()
                guard error.retryable else {
                    throw Failure("the Rust evidence helper failed: \(error.message)")
                }
                let retryDeadline = Date().addingTimeInterval(requestTimeout)
                do {
                    return try exchange(command: command, payload: payload, deadline: retryDeadline)
                } catch let retry as TransportError {
                    stop()
                    throw Failure("the Rust evidence helper failed: \(retry.message)")
                } catch {
                    stop()
                    throw error
                }
            }
        }

        private func exchange(command: String, payload: [String: Any],
                              deadline: Date) throws -> [String: Any] {
            try startIfNeeded()
            guard let input, let output else {
                throw TransportError(message: "the Rust evidence helper is not running")
            }
            let encoded: Data
            do {
                encoded = try JSONSerialization.data(withJSONObject: ["command": command,
                                                                      "payload": payload])
            } catch {
                throw Failure("cannot encode the manifest request: \(error.localizedDescription)")
            }
            var line = encoded
            line.append(0x0A)
            try write(line, to: input, deadline: deadline)
            let response = try readLine(from: output, deadline: deadline)
            guard let object = (try? JSONSerialization.jsonObject(with: response)) as? [String: Any],
                  let ok = object["ok"] as? Bool else {
                throw TransportError(message: "the Rust evidence helper returned an unreadable response")
            }
            if !ok {
                throw Failure(object["error"] as? String ?? "the Rust evidence helper refused the request")
            }
            guard let result = object["result"] as? [String: Any] else {
                throw TransportError(message: "the Rust evidence helper returned no result")
            }
            return result
        }

        private func startIfNeeded() throws {
            guard let executable = locate() else {
                throw Failure("the Rust conversion backend is missing: run scripts/build-rust.sh or set CONCORDIA_BACKEND")
            }
            if let process, process.isRunning, self.executable?.path == executable.path { return }
            stop()
            let process = Process()
            let standardInput = Pipe()
            let standardOutput = Pipe()
            process.executableURL = executable
            process.arguments = ["vx-evidence-serve"]
            process.standardInput = standardInput
            process.standardOutput = standardOutput
            process.standardError = FileHandle.nullDevice
            do {
                try process.run()
            } catch {
                throw Failure("cannot start the Rust evidence helper at \(executable.path): \(error.localizedDescription)")
            }
            let writeDescriptor = standardInput.fileHandleForWriting.fileDescriptor
            let flags = fcntl(writeDescriptor, F_GETFL, 0)
            let configured = flags >= 0
                && fcntl(writeDescriptor, F_SETFL, flags | O_NONBLOCK) >= 0
                && fcntl(writeDescriptor, F_SETNOSIGPIPE, 1) >= 0
            guard configured else {
                let reason = String(cString: strerror(errno))
                process.terminate()
                process.waitUntilExit()
                throw Failure("cannot configure the Rust evidence helper pipe: \(reason)")
            }
            self.process = process
            self.executable = executable
            input = standardInput.fileHandleForWriting
            output = standardOutput.fileHandleForReading
            buffer.removeAll(keepingCapacity: true)
        }

        private func write(_ data: Data, to handle: FileHandle, deadline: Date) throws {
            let descriptor = handle.fileDescriptor
            try data.withUnsafeBytes { raw in
                guard let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return }
                var offset = 0
                while offset < data.count {
                    try wait(for: Int32(POLLOUT), descriptor: descriptor, deadline: deadline)
                    let written = Darwin.write(descriptor,
                                               UnsafeRawPointer(base.advanced(by: offset)),
                                               data.count - offset)
                    if written > 0 {
                        offset += written
                    } else if written < 0 && errno == EINTR {
                        continue
                    } else if written < 0 && (errno == EAGAIN || errno == EWOULDBLOCK) {
                        continue
                    } else {
                        let reason = written < 0 ? String(cString: strerror(errno)) : "short write"
                        throw TransportError(message: "cannot write the manifest request: \(reason)")
                    }
                }
            }
        }

        private func readLine(from handle: FileHandle, deadline: Date) throws -> Data {
            while true {
                if let newline = buffer.firstIndex(of: 0x0A) {
                    let line = Data(buffer[buffer.startIndex..<newline])
                    buffer.removeSubrange(buffer.startIndex...newline)
                    return line
                }
                try wait(for: Int32(POLLIN), descriptor: handle.fileDescriptor, deadline: deadline)
                let chunk = handle.availableData
                if chunk.isEmpty {
                    throw TransportError(message: "the Rust evidence helper stopped")
                }
                buffer.append(chunk)
            }
        }

        private func wait(for events: Int32, descriptor: Int32, deadline: Date) throws {
            while true {
                let remaining = deadline.timeIntervalSinceNow
                if remaining <= 0 {
                    throw TransportError(message: "the Rust evidence helper timed out",
                                         retryable: false)
                }
                let milliseconds = Int32(max(1, min(remaining * 1_000, 250)))
                var entry = pollfd(fd: descriptor, events: Int16(events), revents: 0)
                let ready = Darwin.poll(&entry, 1, milliseconds)
                if ready > 0 {
                    if (entry.revents & Int16(POLLNVAL)) != 0 {
                        throw TransportError(message: "the Rust evidence helper pipe is closed")
                    }
                    if (entry.revents & Int16(POLLERR)) != 0 {
                        throw TransportError(message: "the Rust evidence helper pipe failed")
                    }
                    if (entry.revents & Int16(POLLHUP)) != 0 { return }
                    return
                }
                if ready < 0 {
                    if errno == EINTR { continue }
                    throw TransportError(message: "cannot wait for the Rust evidence helper: \(String(cString: strerror(errno)))")
                }
            }
        }

        private func stop() {
            try? input?.close()
            if let process, process.isRunning {
                process.terminate()
                process.waitUntilExit()
            }
            process = nil
            executable = nil
            input = nil
            output = nil
            buffer.removeAll(keepingCapacity: false)
        }
    }

    /// What the backend read from an archive, before anything is written.
    public struct PlanRead {
        public let files: Int
        public let size: Int64
        public let strip: String
        public let looksLikeGame: Bool
        public let refused: [String]
        public let titleID: String?
        public let version: String?
        public let problem: ArchiveProblem?
        public let titleName: String?
        public let icon: Data?
    }

    /// CONCORDIA_BACKEND, the app bundle's Resources, the executable's folder, then the source
    /// checkout's cargo output (so `swift run` and `swift test` work after `scripts/build-rust.sh`).
    public static func locate() -> URL? {
        var candidates: [URL] = []
        if let path = ProcessInfo.processInfo.environment["CONCORDIA_BACKEND"], !path.isEmpty {
            candidates.append(URL(fileURLWithPath: path))
        }
        if let app = ProcessInfo.processInfo.environment["ELVORA_APP"], !app.isEmpty {
            candidates.append(URL(fileURLWithPath: app).appendingPathComponent("Contents/Resources/\(executableName)"))
        }
        if let resources = Bundle.main.resourceURL {
            candidates.append(resources.appendingPathComponent(executableName))
        }
        if let executable = Bundle.main.executableURL {
            candidates.append(executable.deletingLastPathComponent().appendingPathComponent(executableName))
        }
        let root = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
        candidates.append(root.appendingPathComponent("rust/target/debug/\(executableName)"))
        candidates.append(root.appendingPathComponent("rust/target/release/\(executableName)"))
        return candidates.first { FileManager.default.isExecutableFile(atPath: $0.path) }
    }

    private struct Said {
        let status: Int32
        /// Raw stdout: a JSON listing or an entry's extracted bytes.
        let output: Data
        let error: String
    }

    /// Runs the backend, its `progress <done> <total>` lines on the error stream passed to
    /// `progress`, and a stop asked for through `cancelled` written to its input.
    private static func run(_ arguments: [String], progress: ((Int64, Int64) -> Void)? = nil,
                            cancelled: (() -> Bool)? = nil, input: Data? = nil) throws -> Said {
        if input != nil, cancelled != nil {
            throw Failure("the Rust conversion backend request cannot use input and cancellation together")
        }
        guard let executable = locate() else {
            throw Failure("the Rust conversion backend is missing: run scripts/build-rust.sh or set CONCORDIA_BACKEND")
        }
        let process = Process()
        let stdin = Pipe()
        let output = Pipe()
        let errors = Pipe()
        process.executableURL = executable
        process.arguments = arguments
        process.standardInput = stdin
        process.standardOutput = output
        process.standardError = errors
        do {
            try process.run()
        } catch {
            throw Failure("cannot start the Rust conversion backend at \(executable.path): \(error.localizedDescription)")
        }
        let writeHandle = stdin.fileHandleForWriting
        _ = fcntl(writeHandle.fileDescriptor, F_SETNOSIGPIPE, 1)
        let lock = NSLock()
        var lines: [String] = []
        let finished = DispatchSemaphore(value: 0)
        DispatchQueue.global().async {
            let handle = errors.fileHandleForReading
            var buffer = Data()
            func take(_ line: String) {
                if line.hasPrefix("progress ") {
                    let parts = line.split(separator: " ")
                    if parts.count == 3, let done = Int64(parts[1]), let whole = Int64(parts[2]) {
                        progress?(done, whole)
                    }
                    return
                }
                if line == "cancelled" { return }
                lock.lock()
                lines.append(line)
                lock.unlock()
            }
            while true {
                let chunk = handle.availableData
                if chunk.isEmpty { break }
                buffer.append(chunk)
                while let newline = buffer.firstIndex(of: 0x0A) {
                    take(String(decoding: buffer[buffer.startIndex..<newline], as: UTF8.self))
                    buffer.removeSubrange(buffer.startIndex...newline)
                }
            }
            if !buffer.isEmpty { take(String(decoding: buffer, as: UTF8.self)) }
            finished.signal()
        }
        var inputClosed = false
        var inputFailure: String?
        if let input {
            do {
                try writeHandle.write(contentsOf: input)
            } catch {
                inputFailure = error.localizedDescription
            }
            try? writeHandle.close()
            inputClosed = true
        }
        if let cancelled {
            DispatchQueue.global().async {
                while process.isRunning {
                    if cancelled() {
                        try? stdin.fileHandleForWriting.write(contentsOf: Data("cancel\n".utf8))
                        break
                    }
                    Thread.sleep(forTimeInterval: 0.025)
                }
            }
        }
        let data = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        finished.wait()
        if !inputClosed { try? stdin.fileHandleForWriting.close() }
        lock.lock()
        let said = lines
        lock.unlock()
        let status = process.terminationStatus
        if status == 3 { throw Cancelled() }
        if status == 0, let inputFailure {
            throw Failure("the Rust conversion backend input could not be written: \(inputFailure)")
        }
        return Said(status: status,
                    output: data,
                    error: said.joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines))
    }

    private static func failed(_ said: Said) -> Failure {
        Failure(said.error.isEmpty ? "the Rust conversion backend failed (\(said.status))" : said.error)
    }

    /// Unwraps `input` into `output`; returns the ELF's size. Refuses when the Rust backend is
    /// not built, rather than silently falling back to a second implementation.
    @discardableResult
    public static func unwrapSelf(_ input: URL, to output: URL) throws -> Int {
        try FileManager.default.createDirectory(at: output.deletingLastPathComponent(),
                                                withIntermediateDirectories: true)
        let said = try run(["unwrap-self", input.path, output.path])
        guard said.status == 0 else { throw failed(said) }
        let attributes = try FileManager.default.attributesOfItem(atPath: output.path)
        return (attributes[.size] as? NSNumber)?.intValue ?? 0
    }

    /// What the zip or .ffpfsc at `url` holds; its icon, when the archive has one, comes back too.
    public static func plan(_ url: URL) throws -> PlanRead {
        let icon = FileManager.default.temporaryDirectory
            .appendingPathComponent("elvora-plan-\(UUID().uuidString).png")
        let said = try run(["plan", url.path, icon.path])
        let picture = FileManager.default.fileExists(atPath: icon.path) ? (try? Data(contentsOf: icon)) : nil
        try? FileManager.default.removeItem(at: icon)
        guard said.status == 0 else { throw failed(said) }
        guard let object = (try? JSONSerialization.jsonObject(with: said.output)) as? [String: Any] else {
            throw Failure("the Rust conversion backend said nothing it could read")
        }
        let size: Int64 = (object["size"] as? NSNumber)?.int64Value ?? 0
        return PlanRead(files: (object["files"] as? NSNumber)?.intValue ?? 0,
                        size: size,
                        strip: object["strip"] as? String ?? "",
                        looksLikeGame: object["looksLikeGame"] as? Bool ?? false,
                        refused: object["refused"] as? [String] ?? [],
                        titleID: object["titleId"] as? String,
                        version: object["version"] as? String,
                        problem: (object["problem"] as? String).flatMap(ArchiveProblem.init(rawValue:)),
                        titleName: object["titleName"] as? String,
                        icon: picture)
    }

    /// Unpacks `url` into `into`, reporting the bytes written, stopping when `cancelled` says so.
    public static func unpack(_ url: URL, into: URL, progress: ((Int64, Int64) -> Void)? = nil, cancelled: (() -> Bool)? = nil) throws {
        let said = try run(["unpack", url.path, into.path], progress: progress, cancelled: cancelled)
        guard said.status == 0 else { throw failed(said) }
    }

    /// Applies the patches in `patches` to `eboot`; returns (name, state) pairs.
    public static func applyPatches(_ patches: URL, to eboot: URL) throws -> [(String, String)] {
        let said = try run(["apply-patches", patches.path, eboot.path])
        guard said.status == 0 else { throw failed(said) }
        guard let list = (try? JSONSerialization.jsonObject(with: said.output)) as? [[String]] else {
            throw Failure("the Rust conversion backend said nothing it could read")
        }
        return list.compactMap { pair in pair.count == 2 ? (pair[0], pair[1]) : nil }
    }

    /// The file offsets of the executable's width and height values, or nil when it does not match.
    public static func resolutionOffsets(_ patches: URL, in eboot: URL) throws -> (width: Int, height: Int)? {
        let said = try run(["resolution-offsets", patches.path, eboot.path])
        guard said.status == 0 else { throw failed(said) }
        guard let object = (try? JSONSerialization.jsonObject(with: said.output)) as? [String: Any],
              let width = (object["width"] as? NSNumber)?.intValue,
              let height = (object["height"] as? NSNumber)?.intValue else {
            return nil
        }
        return (width, height)
    }

    /// Writes an output resolution into the executable's width and height values.
    public static func writeResolution(_ resolution: String, patches: URL, to eboot: URL) throws {
        let said = try run(["write-resolution", patches.path, eboot.path, resolution])
        guard said.status == 0 else { throw failed(said) }
    }

    /// The pak's version, mount point and entry paths, as JSON from `pak-list`.
    public static func pakList(_ url: URL) throws -> Data {
        let said = try run(["pak-list", url.path])
        guard said.status == 0 else { throw failed(said) }
        return said.output
    }

    /// One entry's extracted bytes from `pak-read`. The Rust codec bounds the read by the file's
    /// declared entry size, so a malformed pak cannot make this allocate without limit.
    public static func pakRead(_ url: URL, path: String) throws -> Data {
        let said = try run(["pak-read", url.path, "--path", path])
        guard said.status == 0 else { throw failed(said) }
        return said.output
    }

    /// Decodes an ATRAC9 theme song with the Rust codec. The backend parses the RIFF header,
    /// decodes the superframes, drops the encoder delay and writes interleaved f32le PCM beside
    /// one JSON line of metadata; Swift receives samples ready for AVAudioPCMBuffer.
    public static func decodeThemeSong(_ url: URL) throws -> ThemeSongRead {
        let pcm = FileManager.default.temporaryDirectory
            .appendingPathComponent("elvora-theme-song-\(UUID().uuidString).f32")
        defer { try? FileManager.default.removeItem(at: pcm) }
        let said = try run(["theme-song", url.path, pcm.path])
        guard said.status == 0 else { throw failed(said) }
        guard let object = (try? JSONSerialization.jsonObject(with: said.output)) as? [String: Any],
              let sampleRate = (object["sampleRate"] as? NSNumber)?.intValue,
              let channels = (object["channels"] as? NSNumber)?.intValue,
              let frames = (object["frames"] as? NSNumber)?.intValue else {
            throw Failure("the Rust conversion backend said nothing it could read")
        }
        let data = try Data(contentsOf: pcm)
        guard data.count % MemoryLayout<Float>.size == 0 else {
            throw Failure("the Rust conversion backend wrote an incomplete sample")
        }
        let count = data.count / MemoryLayout<Float>.size
        guard channels > 0, frames >= 0, count == frames * channels else {
            throw Failure("the Rust conversion backend wrote an unexpected sample count")
        }
        var samples = [Float](repeating: 0, count: count)
        data.withUnsafeBytes { raw in
            samples.withUnsafeMutableBufferPointer { out in
                for index in 0..<count {
                    let bits = UInt32(littleEndian: raw.loadUnaligned(fromByteOffset: index * 4, as: UInt32.self))
                    out[index] = Float(bitPattern: bits)
                }
            }
        }
        var loop: Range<Int>?
        if let range = object["loop"] as? [String: Any],
           let start = (range["start"] as? NSNumber)?.intValue,
           let end = (range["end"] as? NSNumber)?.intValue,
           start >= 0, end <= frames, start < end {
            loop = start..<end
        }
        return ThemeSongRead(sampleRate: sampleRate, channels: channels, samples: samples, loop: loop)
    }

    /// Hashes the title, runtime and profile files in Rust and returns the cache identity fields.
    public static func cacheIdentity(titleID: String,
                                     build: String?,
                                     game: URL,
                                     runtime: URL,
                                     verifiedRuntimeHash: String?,
                                     host: String,
                                     d3dMetalVersion: String?,
                                     profile: URL,
                                     executableName: String?) throws -> CacheIdentityRead {
        let said = try run([
            "vx-cache-identity",
            titleID,
            build ?? "",
            game.path,
            runtime.path,
            verifiedRuntimeHash ?? "",
            host,
            d3dMetalVersion ?? "",
            profile.path,
            executableName ?? "",
        ])
        if said.status == 4 {
            guard let object = (try? JSONSerialization.jsonObject(with: said.output)) as? [String: Any] else {
                throw Failure("the Rust conversion backend returned an invalid cache identity error")
            }
            switch object["error"] as? String {
            case "missingTitle":
                throw CacheIdentityFailure.missingTitle
            case "unreadable":
                throw CacheIdentityFailure.unreadable(object["path"] as? String ?? "")
            case "notAFile":
                throw CacheIdentityFailure.notAFile(object["path"] as? String ?? "")
            default:
                throw Failure("the Rust conversion backend could not build the cache identity")
            }
        }
        guard said.status == 0 else { throw failed(said) }
        guard let object = (try? JSONSerialization.jsonObject(with: said.output)) as? [String: Any],
              let titleID = object["titleID"] as? String,
              let build = object["build"] as? String,
              let gameBytes = (object["gameBytes"] as? NSNumber)?.int64Value,
              let gameHash = object["gameHash"] as? String,
              let runtimeHash = object["runtimeHash"] as? String,
              let host = object["host"] as? String,
              let d3dMetalVersion = object["d3dMetalVersion"] as? String,
              let profileHash = object["profileHash"] as? String,
              let executableName = object["executableName"] as? String,
              let driverIdentity = object["driverIdentity"] as? String,
              let digest = object["digest"] as? String else {
            throw Failure("the Rust conversion backend said nothing it could read")
        }
        return CacheIdentityRead(titleID: titleID,
                                 build: build,
                                 gameBytes: gameBytes,
                                 gameHash: gameHash,
                                 runtimeHash: runtimeHash,
                                 host: host,
                                 d3dMetalVersion: d3dMetalVersion,
                                 profileHash: profileHash,
                                 executableName: executableName,
                                 driverIdentity: driverIdentity,
                                 digest: digest)
    }

    private struct FrameLogParseResult: Decodable {
        let samples: [VXFrameSample]
        let unparsed: Int
    }

    private static func mappedFrameLogError(_ object: [String: Any]) -> VXFrameLogError? {
        func text(_ key: String) -> String { object[key] as? String ?? "" }
        func number(_ key: String) -> Int { (object[key] as? NSNumber)?.intValue ?? 0 }
        switch object["error"] as? String {
        case "notFound": return .notFound(path: text("path"))
        case "unreadable": return .unreadable(path: text("path"))
        case "noFrames": return .noFrames(path: text("path"))
        case "malformedOnly":
            return .malformedOnly(path: text("path"), unparsed: number("unparsed"))
        case "noPositiveFrameTime":
            return .noPositiveFrameTime(path: text("path"), lines: number("lines"))
        case "nothingMeasurableAfterWarmup":
            return .nothingMeasurableAfterWarmup(path: text("path"), lines: number("lines"),
                                                 warmup: number("warmup"))
        default: return nil
        }
    }

    private static func decodeFrameLogSummary(_ said: Said) throws -> VXFrameSummary {
        if said.status == 4 {
            guard let object = (try? JSONSerialization.jsonObject(with: said.output)) as? [String: Any],
                  let error = mappedFrameLogError(object) else {
                throw Failure("the Rust conversion backend returned an invalid frame log error")
            }
            throw error
        }
        guard said.status == 0 else { throw failed(said) }
        do {
            return try JSONDecoder().decode(VXFrameSummary.self, from: said.output)
        } catch {
            throw Failure("the Rust conversion backend returned an invalid frame summary: \(error.localizedDescription)")
        }
    }

    public static func frameLogParse(text: String) throws -> (samples: [VXFrameSample], unparsed: Int) {
        let said = try run(["vx-frame-log", "parse"], input: Data(text.utf8))
        guard said.status == 0 else { throw failed(said) }
        do {
            let parsed = try JSONDecoder().decode(FrameLogParseResult.self, from: said.output)
            return (parsed.samples, parsed.unparsed)
        } catch {
            throw Failure("the Rust conversion backend returned an invalid frame report: \(error.localizedDescription)")
        }
    }

    public static func frameLogRuntimeBuild(text: String) throws -> String? {
        let said = try run(["vx-frame-log", "build"], input: Data(text.utf8))
        guard said.status == 0 else { throw failed(said) }
        let trimmed = String(decoding: said.output, as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed == "null" { return nil }
        do {
            return try JSONDecoder().decode(String.self, from: said.output)
        } catch {
            throw Failure("the Rust conversion backend returned an invalid runtime build")
        }
    }

    public static func frameLogSummary(text: String, path: String,
                                       warmupFrames: Int) throws -> VXFrameSummary {
        let said = try run(["vx-frame-log", "summary", path, String(warmupFrames)],
                           input: Data(text.utf8))
        return try decodeFrameLogSummary(said)
    }

    public static func frameLogRead(path: String, warmupFrames: Int) throws -> VXFrameSummary {
        try decodeFrameLogSummary(try run(["vx-frame-log", "read", path, String(warmupFrames)]))
    }

    /// Runtime log evidence parsed in one Rust pass: pipeline counters, the ahead summary and
    /// startup timestamps. Each part stays nil when its line or timestamp is absent.
    public struct RunSignalsRead: Sendable {
        public let outOfMemory: Bool
        public let stoppedQueue: Bool
        public let crashed: Bool
    }

    public struct LogEvidenceRead: Sendable {
        public let pipeline: VXPipelineEvidence?
        public let pipelineAhead: VXPipelineAheadEvidence?
        public let startup: VXStartupEvidence?
        public let signals: RunSignalsRead
    }

    private struct RunSignalsResult: Decodable {
        let outOfMemory: Bool
        let stoppedQueue: Bool
        let crashed: Bool
    }

    private struct PlayStatusResult: Decodable {
        let build: String?
        let console: String?
        let host: String?
        let titleDLLs: [String]
        let missingDLLs: [String]
        let titleExit: String?
        let gpuFailure: String?
        let tail: [String]
    }

    private struct LogEvidenceResult: Decodable {
        struct StartupFields: Decodable {
            let timeToFirstFrameSeconds: Double
            let firstFrameTimesMS: [Double]
            let firstFrameAtEpochSeconds: Double
        }

        let pipeline: VXPipelineEvidence?
        let pipelineAhead: VXPipelineAheadEvidence?
        let startup: StartupFields?
        let signals: RunSignalsResult
    }

    /// Reads only the runtime failure and crash flags, without parsing pipeline or frame evidence.
    public static func runSignals(text: String) throws -> RunSignalsRead {
        let said = try run(["vx-run-signals"], input: Data(text.utf8))
        guard said.status == 0 else { throw failed(said) }
        do {
            let decoded = try JSONDecoder().decode(RunSignalsResult.self, from: said.output)
            return RunSignalsRead(outOfMemory: decoded.outOfMemory,
                                  stoppedQueue: decoded.stoppedQueue,
                                  crashed: decoded.crashed)
        } catch {
            throw Failure("the Rust conversion backend returned invalid run signals: \(error.localizedDescription)")
        }
    }

    /// Parses the runtime status markers from a log file through the persistent evidence helper.
    public static func playStatus(log: URL, tailLines: Int = 40) throws -> VXPlay.Status {
        try playStatus(payload: ["path": log.path, "tailLines": tailLines])
    }

    /// Parses the memoized head and incremental tail the live poll already holds.
    public static func playStatus(head: String, tail: [String], tailLines: Int = 40) throws -> VXPlay.Status {
        try playStatus(payload: ["head": head, "tail": tail, "tailLines": tailLines])
    }

    private static func playStatus(payload: [String: Any]) throws -> VXPlay.Status {
        let object = try runManifestRequest("vx-play-status", payload: payload) { $0 }
        let data: Data
        do {
            data = try JSONSerialization.data(withJSONObject: object)
        } catch {
            throw Failure("the Rust evidence helper returned invalid play status JSON")
        }
        let decoded: PlayStatusResult
        do {
            decoded = try JSONDecoder().decode(PlayStatusResult.self, from: data)
        } catch {
            throw Failure("the Rust evidence helper returned an invalid play status: \(error.localizedDescription)")
        }
        let gpuFailure: VXGPUFailure?
        switch decoded.gpuFailure {
        case "outOfMemory": gpuFailure = .outOfMemory
        case "stoppedQueue": gpuFailure = .stoppedQueue
        default: gpuFailure = nil
        }
        return VXPlay.Status(build: decoded.build, console: decoded.console, host: decoded.host,
                             titleDLLs: decoded.titleDLLs, missingDLLs: decoded.missingDLLs,
                             titleExit: decoded.titleExit, gpuFailure: gpuFailure, tail: decoded.tail)
    }

    public static func logEvidence(text: String, createdAtEpochSeconds: Double? = nil) throws -> LogEvidenceRead {
        var arguments = ["vx-log-evidence"]
        if let createdAtEpochSeconds {
            arguments.append(String(createdAtEpochSeconds))
        }
        let said = try run(arguments, input: Data(text.utf8))
        guard said.status == 0 else { throw failed(said) }
        do {
            let decoded = try JSONDecoder().decode(LogEvidenceResult.self, from: said.output)
            let startup = decoded.startup.map { startup in
                VXStartupEvidence(timeToFirstFrameSeconds: startup.timeToFirstFrameSeconds,
                                  firstFrameTimesMS: startup.firstFrameTimesMS,
                                  firstFrameAt: Date(timeIntervalSince1970: startup.firstFrameAtEpochSeconds),
                                  pipelineAhead: decoded.pipelineAhead)
            }
            return LogEvidenceRead(pipeline: decoded.pipeline,
                                   pipelineAhead: decoded.pipelineAhead,
                                   startup: startup,
                                   signals: RunSignalsRead(outOfMemory: decoded.signals.outOfMemory,
                                                           stoppedQueue: decoded.signals.stoppedQueue,
                                                           crashed: decoded.signals.crashed))
        } catch {
            throw Failure("the Rust conversion backend returned invalid runtime log evidence: \(error.localizedDescription)")
        }
    }

    public static func frameLogSummarize(samples: [VXFrameSample], warmupFrames: Int,
                                         unparsedFrameLines: Int) throws -> VXFrameSummary? {
        let encoded: Data
        do {
            encoded = try JSONEncoder().encode(samples)
        } catch {
            throw Failure("the frame samples could not be encoded: \(error.localizedDescription)")
        }
        guard let jsonSamples = try? JSONSerialization.jsonObject(with: encoded) else {
            throw Failure("the frame samples could not be encoded as JSON")
        }
        // Summaries are frequent and small; the persistent helper avoids a process launch each time.
        let result = try evidenceService.request(command: "vx-frame-summarize",
                                                 payload: ["samples": jsonSamples,
                                                           "warmupFrames": warmupFrames,
                                                           "unparsedFrameLines": unparsedFrameLines])
        guard let found = result["found"] as? Bool else {
            throw Failure("the Rust evidence helper returned an invalid frame summary result")
        }
        if !found { return nil }
        guard let summaryObject = result["summary"], !(summaryObject is NSNull) else {
            throw Failure("the Rust evidence helper returned no frame summary")
        }
        do {
            let data = try JSONSerialization.data(withJSONObject: summaryObject)
            return try JSONDecoder().decode(VXFrameSummary.self, from: data)
        } catch {
            throw Failure("the Rust evidence helper returned an invalid frame summary: \(error.localizedDescription)")
        }
    }

    private static func decodePrebuildOutput(_ said: Said) throws -> VXPrebuildOutput? {
        guard said.status == 0 else { throw failed(said) }
        let text = String(decoding: said.output, as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if text == "null" { return nil }
        do {
            return try JSONDecoder().decode(VXPrebuildOutput.self, from: said.output)
        } catch {
            throw Failure("the Rust conversion backend returned an invalid prebuild output: \(error.localizedDescription)")
        }
    }

    public static func prebuildMarkerRead(cache: URL) throws -> String? {
        let said = try run(["vx-prebuild-marker", "read", cache.path])
        guard said.status == 0 else { throw failed(said) }
        let text = String(decoding: said.output, as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if text == "null" { return nil }
        guard let object = try? JSONSerialization.jsonObject(with: said.output,
                                                             options: .fragmentsAllowed),
              let value = object as? String else {
            throw Failure("the Rust conversion backend returned an invalid prebuild marker")
        }
        return value
    }

    public static func prebuildMarkerWrite(cache: URL, fingerprint: String) throws {
        let said = try run(["vx-prebuild-marker", "write", cache.path, fingerprint])
        guard said.status == 0 else { throw failed(said) }
    }

    public static func prebuildMarkerClear(cache: URL) throws {
        let said = try run(["vx-prebuild-marker", "clear", cache.path])
        guard said.status == 0 else { throw failed(said) }
    }

    private static func prebuildStoreError(_ failure: JSONCommandFailure, folder: URL) -> Error {
        let object = failure.object
        let fallbackPath = folder.appendingPathComponent("vx-prebuild.json").path
        switch object["error"] as? String {
        case "unreadable":
            return VXPrebuildStoreError.unreadable(object["path"] as? String ?? fallbackPath)
        case "corrupt":
            return VXPrebuildStoreError.corrupt(object["path"] as? String ?? fallbackPath)
        case "unsupportedVersion":
            guard let version = (object["version"] as? NSNumber)?.intValue else {
                return Failure("the Rust conversion backend returned an invalid prebuild store version")
            }
            return VXPrebuildStoreError.unsupportedVersion(version)
        default:
            return Failure("the Rust conversion backend returned an invalid prebuild store error")
        }
    }

    /// The derived prebuild terminal state returned by Rust, the single owner of the status
    /// policy for both store writes and Swift display callers.
    public struct PrebuildStatusRead: Sendable {
        public let effectiveStatus: VXPrebuildStatus
        public let partial: Bool
    }

    /// Classifies one prebuild result in Rust. Callers keep a conservative fallback when the
    /// backend cannot run; the classification rules themselves live only in Rust.
    public static func prebuildStatus(_ result: VXPrebuildResult) throws -> PrebuildStatusRead {
        guard let encoded = try jsonObject(result) as? [String: Any] else {
            throw Failure("the Rust conversion backend received an invalid prebuild result")
        }
        let said = try run(["vx-prebuild-status"],
                           input: try JSONSerialization.data(withJSONObject: encoded))
        guard said.status == 0 else { throw failed(said) }
        guard let object = (try? JSONSerialization.jsonObject(with: said.output)) as? [String: Any],
              let rawStatus = object["effectiveStatus"] as? String,
              let status = VXPrebuildStatus(rawValue: rawStatus),
              let partial = object["partial"] as? Bool else {
            throw Failure("the Rust conversion backend returned an invalid prebuild status")
        }
        return PrebuildStatusRead(effectiveStatus: status, partial: partial)
    }

    /// Loads the persisted prebuild result store in Rust. A missing file is empty; a corrupt
    /// or future store maps to the typed prebuild store error instead of becoming empty.
    public static func prebuildStoreLoad(folder: URL) throws -> VXPrebuildRecords {
        do {
            let result = try jsonCommand("vx-prebuild-store-load",
                                         payload: ["folder": folder.path])
            return try decodeJSON(VXPrebuildRecords.self, from: result)
        } catch let failure as JSONCommandFailure {
            throw prebuildStoreError(failure, folder: folder)
        }
    }

    /// Normalizes, prunes and atomically writes one prebuild result in Rust.
    public static func prebuildStoreRecord(folder: URL,
                                           result: VXPrebuildResult) throws -> VXPrebuildRecords {
        let encoded = try jsonObject(result)
        do {
            let output = try jsonCommand("vx-prebuild-store-record",
                                         payload: ["folder": folder.path, "result": encoded])
            return try decodeJSON(VXPrebuildRecords.self, from: output)
        } catch let failure as JSONCommandFailure {
            throw prebuildStoreError(failure, folder: folder)
        }
    }

    /// Parses a runtime prebuild log file in Rust and streams it line by line.
    public static func prebuildParse(file: URL) throws -> VXPrebuildOutput? {
        try decodePrebuildOutput(try run(["vx-prebuild-parse", file.path]))
    }

    /// Parses runtime prebuild log text in Rust.
    public static func prebuildParse(text: String) throws -> VXPrebuildOutput? {
        try decodePrebuildOutput(try run(["vx-prebuild-parse", ""], input: Data(text.utf8)))
    }

    /// Finds the original dump's shader archive in Rust, rejecting symlinked roots and stages.
    public static func prebuildPackRoot(source: URL) throws -> URL? {
        let said = try run(["vx-prebuild-pack-root", source.path])
        guard said.status == 0 else { throw failed(said) }
        let text = String(decoding: said.output, as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if text == "null" { return nil }
        guard let object = try? JSONSerialization.jsonObject(with: said.output, options: .fragmentsAllowed),
              let path = object as? String else {
            throw Failure("the Rust conversion backend returned an invalid pack root")
        }
        return URL(fileURLWithPath: path)
    }

    private static func validationPayload(packRoot: URL?, source: URL?, manifest: VXManifest,
                                          manifestURL: URL, cache: VXCacheState,
                                          mode: String) -> [String: Any] {
        [
            "version": manifest.version,
            "truncated": manifest.truncated,
            "titleID": manifest.titleID,
            "build": manifest.build,
            "identity": manifest.identity,
            "mode": manifest.mode,
            "keys": manifest.keys,
            "text": manifest.text,
            "manifestURL": manifestURL.path,
            "packRoot": packRoot?.path ?? "",
            "source": source?.path ?? "",
            "cacheIdentity": cache.identity.digest,
            "cacheTitleID": cache.identity.titleID,
            "cacheBuild": cache.identity.build,
            "requestedMode": mode,
        ]
    }

    private static func mappedValidationError(_ object: [String: Any]) -> Error? {
        func text(_ key: String) -> String { object[key] as? String ?? "" }
        func number(_ key: String) -> Int { (object[key] as? NSNumber)?.intValue ?? 0 }
        switch object["error"] as? String {
        case "manifestVersionUnsupported":
            return VXPrebuildError.manifestVersionUnsupported(number("version"))
        case "unsupportedVersion":
            return VXManifestError.unsupportedVersion(number("version"))
        case "tooFewKeys":
            return VXManifestError.tooFewKeys(number("count"))
        case "manifestTruncated":
            return VXPrebuildError.manifestTruncated
        case "manifestIdentityMismatch":
            return VXPrebuildError.manifestIdentityMismatch
        case "manifestModeMismatch":
            return VXPrebuildError.manifestModeMismatch(text("recorded"), text("requested"))
        case "manifestBuildMismatch":
            return VXPrebuildError.manifestBuildMismatch(text("recorded"), text("current"))
        case "textMismatch":
            return VXManifestError.textMismatch
        case "empty":
            return VXManifestError.empty
        case "packNotRegular":
            return VXPrebuildError.packNotRegular(text("path"))
        case "packEmpty":
            return VXPrebuildError.packEmpty(text("path"))
        case "packTooLarge":
            return VXPrebuildError.packTooLarge((object["bytes"] as? NSNumber)?.int64Value ?? 0,
                                                (object["cap"] as? NSNumber)?.int64Value ?? 0)
        case "packSymlinkDirectory":
            return VXPrebuildError.packSymlinkDirectory(text("path"))
        case "packOutsideSource":
            return VXPrebuildError.packOutsideSource(text("path"))
        default:
            return nil
        }
    }

    /// Validates the exact manifest, its selection file and the selected pack archive in Rust.
    public static func prebuildValidate(packRoot: URL, source: URL, manifest: VXManifest,
                                        manifestURL: URL, cache: VXCacheState,
                                        mode: String) throws -> Int64 {
        let payload = validationPayload(packRoot: packRoot, source: source, manifest: manifest,
                                        manifestURL: manifestURL, cache: cache, mode: mode)
        let said = try run(["vx-prebuild-validate"], input: try JSONSerialization.data(withJSONObject: payload))
        if said.status == 4 {
            guard let object = (try? JSONSerialization.jsonObject(with: said.output)) as? [String: Any],
                  let error = mappedValidationError(object) else {
                throw Failure("the Rust conversion backend returned an invalid prebuild validation error")
            }
            throw error
        }
        guard said.status == 0 else { throw failed(said) }
        guard let object = (try? JSONSerialization.jsonObject(with: said.output)) as? [String: Any],
              let bytes = (object["bytes"] as? NSNumber)?.int64Value else {
            throw Failure("the Rust conversion backend returned an invalid prebuild validation result")
        }
        return bytes
    }

    /// Validates a warm manifest with the same Rust manifest contract as the prebuild path.
    public static func warmValidate(manifest: VXManifest, cache: VXCacheState,
                                    manifestURL: URL, mode: String) throws {
        let payload = validationPayload(packRoot: nil, source: nil, manifest: manifest,
                                        manifestURL: manifestURL, cache: cache, mode: mode)
        let said = try run(["vx-warm-validate"], input: try JSONSerialization.data(withJSONObject: payload))
        if said.status == 4 {
            guard let object = (try? JSONSerialization.jsonObject(with: said.output)) as? [String: Any],
                  let error = mappedValidationError(object) else {
                throw Failure("the Rust conversion backend returned an invalid warm validation error")
            }
            throw error
        }
        guard said.status == 0 else { throw failed(said) }
    }

    /// Copies the app-owned pipeline files into a backup folder and verifies each copy in Rust.
    public static func prebuildBackup(cache: URL, folder: URL) throws -> PrebuildBackupRead {
        let said = try run(["vx-prebuild-backup", cache.path, folder.path])
        if said.status == 4 {
            guard let object = (try? JSONSerialization.jsonObject(with: said.output)) as? [String: Any] else {
                throw Failure("the Rust conversion backend returned an invalid prebuild backup error")
            }
            switch object["error"] as? String {
            case "backupFailed":
                throw VXPrebuildError.backupFailed(object["message"] as? String ?? "unknown backup failure")
            case "backupVerificationFailed":
                throw VXPrebuildError.backupVerificationFailed(object["path"] as? String ?? "")
            default:
                throw Failure("the Rust conversion backend could not make the prebuild backup")
            }
        }
        guard said.status == 0 else { throw failed(said) }
        guard let object = (try? JSONSerialization.jsonObject(with: said.output)) as? [String: Any] else {
            throw Failure("the Rust conversion backend returned an invalid prebuild backup")
        }
        func file(_ key: String) -> PrebuildBackupFileRead? {
            guard let value = object[key] as? [String: Any],
                  let path = value["path"] as? String,
                  let bytes = (value["bytes"] as? NSNumber)?.int64Value,
                  let sha256 = value["sha256"] as? String else { return nil }
            return PrebuildBackupFileRead(path: path, bytes: bytes, sha256: sha256)
        }
        return PrebuildBackupRead(hostLibrary: file("hostLibrary"),
                                  prebuiltIndex: file("prebuiltIndex"),
                                  pendingNext: file("pendingNext"),
                                  earlyPipelines: file("earlyPipelines"))
    }

    /// Checks the runtime's host-pipeline library seal and checksum in Rust. A backend failure
    /// throws so callers do not mistake an unavailable checker for an invalid library.
    public static func prebuildLibraryVerify(_ url: URL) throws -> Bool {
        let said = try run(["vx-prebuild-library-verify", url.path])
        guard said.status == 0 else { throw failed(said) }
        let text = String(decoding: said.output, as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        guard text == "true" || text == "false" else {
            throw Failure("the Rust conversion backend returned an invalid library verification")
        }
        return text == "true"
    }

    /// Reads the runtime's prebuilt pipeline index in Rust. When `matching` is supplied, only
    /// selected keys are returned; `verified` still reflects the whole index.
    public static func prebuildIndex(_ url: URL, matching: Set<String>? = nil) throws -> PrebuildIndexRead {
        var payload: [String: Any] = [:]
        if let matching { payload["matching"] = Array(matching) }
        let input = try JSONSerialization.data(withJSONObject: payload)
        let said = try run(["vx-prebuild-index", url.path], input: input)
        guard said.status == 0 else { throw failed(said) }
        guard let object = (try? JSONSerialization.jsonObject(with: said.output)) as? [String: Any],
              let verified = object["verified"] as? Bool,
              let keys = object["keys"] as? [String] else {
            throw Failure("the Rust conversion backend returned an invalid prebuild index")
        }
        return PrebuildIndexRead(verified: verified, keys: keys)
    }

    /// Parses the runtime's warm done/bad ledgers for one exact fingerprint in Rust.
    public static func warmLedger(done: URL, bad: URL, fingerprint: String) throws -> WarmLedgerRead {
        let said = try run(["vx-warm-ledger", done.path, bad.path, fingerprint])
        guard said.status == 0 else { throw failed(said) }
        guard let object = (try? JSONSerialization.jsonObject(with: said.output)) as? [String: Any],
              let currentDone = (object["currentDone"] as? NSNumber)?.intValue,
              let currentBad = (object["currentBad"] as? NSNumber)?.intValue,
              let foreign = (object["foreign"] as? NSNumber)?.intValue,
              let malformed = (object["malformed"] as? NSNumber)?.intValue,
              let unreadable = object["unreadable"] as? Bool,
              let badKeys = object["badKeys"] as? [String] else {
            throw Failure("the Rust conversion backend returned an invalid warm ledger")
        }
        return WarmLedgerRead(currentDone: currentDone, currentBad: currentBad, foreign: foreign,
                              malformed: malformed, unreadable: unreadable, badKeys: badKeys)
    }

    private static func parseCacheReport(_ said: Said) throws -> CacheReportRead {
        guard said.status == 0 else { throw failed(said) }
        guard let object = (try? JSONSerialization.jsonObject(with: said.output)) as? [String: Any] else {
            throw Failure("the Rust conversion backend returned an invalid cache report")
        }
        func int(_ key: String) -> Int? { (object[key] as? NSNumber)?.intValue }
        func int64(_ key: String) -> Int64? { (object[key] as? NSNumber)?.int64Value }
        guard let bytes = int64("bytes"),
              let files = int("files"),
              let reachedLimit = object["reachedLimit"] as? Bool,
              let shadersBytes = int64("shadersBytes"),
              let pipelinesBytes = int64("pipelinesBytes"),
              let libraryBytes = int64("libraryBytes"),
              let earlyCount = int("earlyCount"),
              let warmDoneCount = int("warmDoneCount"),
              let warmBadCount = int("warmBadCount"),
              let warmCurrentDoneCount = int("warmCurrentDoneCount"),
              let warmCurrentBadCount = int("warmCurrentBadCount"),
              let warmForeignCount = int("warmForeignCount"),
              let warmMalformedCount = int("warmMalformedCount"),
              let warmLedgerUnreadable = object["warmLedgerUnreadable"] as? Bool,
              let prebuilt = object["prebuilt"] as? Bool,
              let prebuildPartial = object["prebuildPartial"] as? Bool else {
            throw Failure("the Rust conversion backend returned an incomplete cache report")
        }
        let driverModified = int64("driverModifiedMillis")
            .map { Date(timeIntervalSince1970: Double($0) / 1_000) }
        return CacheReportRead(bytes: bytes, files: files, reachedLimit: reachedLimit,
                               shadersBytes: shadersBytes, pipelinesBytes: pipelinesBytes,
                               libraryBytes: libraryBytes, earlyCount: earlyCount,
                               warmDoneCount: warmDoneCount, warmBadCount: warmBadCount,
                               warmFingerprint: object["warmFingerprint"] as? String,
                               warmCurrentDoneCount: warmCurrentDoneCount,
                               warmCurrentBadCount: warmCurrentBadCount,
                               warmForeignCount: warmForeignCount,
                               warmMalformedCount: warmMalformedCount,
                               warmLedgerUnreadable: warmLedgerUnreadable,
                               prebuilt: prebuilt, prebuildPartial: prebuildPartial,
                               driverBytes: int64("driverBytes"),
                               driverModified: driverModified,
                               libraryMapped: object["libraryMapped"] as? Bool)
    }

    /// Reads one identity cache and its optional driver cache in one Rust process.
    public static func cacheReport(cache: URL, driver: URL?, limit: Int,
                                   libraryMapped: Bool?, runtimeFingerprint: String?,
                                   log: URL? = nil, initiallyCancelled: Bool = false,
                                   cancelled: (() -> Bool)? = nil) throws -> CacheReportRead {
        let said = try run([
            "vx-cache-report",
            cache.path,
            driver?.path ?? "",
            String(limit),
            libraryMapped.map { $0 ? "true" : "false" } ?? "",
            runtimeFingerprint ?? "",
            initiallyCancelled ? "true" : "false",
            log?.path ?? "",
        ], cancelled: cancelled)
        return try parseCacheReport(said)
    }

    /// Reads the largest legacy prefix cache in one Rust process.
    public static func cacheReportPrefix(prefix: URL, limit: Int) throws -> CacheReportRead {
        let said = try run(["vx-cache-report-prefix", prefix.path, String(limit)])
        return try parseCacheReport(said)
    }

    /// Reads the runtime log's last host-library mapping line in Rust.
    public static func libraryMapped(log: URL) throws -> Bool? {
        let said = try run(["vx-library-mapped", log.path])
        guard said.status == 0 else { throw failed(said) }
        let text = String(decoding: said.output, as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        switch text {
        case "true": return true
        case "false": return false
        case "null": return nil
        default:
            throw Failure("the Rust conversion backend returned an invalid library mapping")
        }
    }

    /// Moves one identity directory into quarantine with the Rust cache module. Returns nil when
    /// there is nothing to move; path-safety failures are raised as typed quarantine errors.
    public static func cacheQuarantine(home: URL,
                                       titleID: String,
                                       identity: String,
                                       short: String,
                                       reason: String,
                                       now: Date) throws -> URL? {
        let epoch = Int64(now.timeIntervalSince1970)
        let said = try run([
            "vx-cache-quarantine",
            home.path,
            titleID,
            identity,
            short,
            reason,
            String(epoch),
        ])
        if said.status == 4 {
            guard let object = (try? JSONSerialization.jsonObject(with: said.output)) as? [String: Any] else {
                throw Failure("the Rust conversion backend returned an invalid quarantine error")
            }
            switch object["error"] as? String {
            case "outsideCacheRoot":
                throw VXCacheQuarantineError.outsideCacheRoot
            case "symbolicLink":
                throw VXCacheQuarantineError.symbolicLink
            default:
                throw Failure("the Rust conversion backend could not quarantine the cache")
            }
        }
        guard said.status == 0 else { throw failed(said) }
        let text = String(decoding: said.output, as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if text.isEmpty || text == "null" { return nil }
        guard let object = try? JSONSerialization.jsonObject(with: said.output, options: .fragmentsAllowed),
              let path = object as? String else {
            throw Failure("the Rust conversion backend returned an invalid quarantine path")
        }
        return URL(fileURLWithPath: path)
    }

    private static func manifestPayload(titleID: String, build: String, identity: String, mode: String,
                                        sourceRunToken: String, recordedAtMillis: Int64,
                                        keys: [String]) -> [String: Any] {
        [
            "titleID": titleID,
            "build": build,
            "identity": identity,
            "mode": mode,
            "sourceRunToken": sourceRunToken,
            "recordedAtMillis": NSNumber(value: recordedAtMillis),
            "keys": keys,
        ]
    }

    private static let evidenceService = EvidenceService()

    /// Starts the persistent evidence helper before the first manifest request.
    public static func prewarmEvidenceService() {
        evidenceService.prewarm()
    }

    /// Stops and reaps the persistent evidence helper during app termination.
    public static func shutdownEvidenceService() {
        evidenceService.shutdown()
    }

    #if DEBUG
    static func killEvidenceHelperForTesting() {
        evidenceService.killForTesting()
    }
    #endif

    private static func runManifestRequest<Result>(_ command: String, payload: [String: Any],
                                                   read: ([String: Any]) throws -> Result) throws -> Result {
        let object = try evidenceService.request(command: command, payload: payload)
        return try read(object)
    }

    /// Normalizes manifest keys, applies the first-pass cap and computes the Rust fingerprint.
    public static func manifestBuild(titleID: String,
                                     build: String,
                                     identity: String,
                                     mode: String,
                                     sourceRunToken: String,
                                     recordedAtMillis: Int64,
                                     keys: [String],
                                     limit: Int) throws -> ManifestBuildRead {
        var payload = manifestPayload(titleID: titleID, build: build, identity: identity, mode: mode,
                                      sourceRunToken: sourceRunToken,
                                      recordedAtMillis: recordedAtMillis, keys: keys)
        payload["limit"] = limit
        return try runManifestRequest("vx-manifest-build", payload: payload) { object in
            guard let keys = object["keys"] as? [String],
                  let truncated = object["truncated"] as? Bool,
                  let fingerprint = object["fingerprint"] as? String else {
                throw Failure("the Rust conversion backend returned an invalid manifest build result")
            }
            return ManifestBuildRead(keys: keys, truncated: truncated, fingerprint: fingerprint)
        }
    }

    /// Checks stored manifest keys and fingerprint with the Rust VORTEX module.
    public static func manifestVerify(titleID: String,
                                      build: String,
                                      identity: String,
                                      mode: String,
                                      sourceRunToken: String,
                                      recordedAtMillis: Int64,
                                      keys: [String],
                                      truncated: Bool,
                                      fingerprint: String) throws -> ManifestVerifyRead {
        var payload = manifestPayload(titleID: titleID, build: build, identity: identity, mode: mode,
                                      sourceRunToken: sourceRunToken,
                                      recordedAtMillis: recordedAtMillis, keys: keys)
        payload["truncated"] = truncated
        payload["fingerprint"] = fingerprint
        return try runManifestRequest("vx-manifest-verify", payload: payload) { object in
            guard let keysValid = object["keysValid"] as? Bool,
                  let fingerprintValid = object["fingerprintValid"] as? Bool else {
                throw Failure("the Rust conversion backend returned an invalid manifest verification result")
            }
            return ManifestVerifyRead(keysValid: keysValid, fingerprintValid: fingerprintValid)
        }
    }
}

/// The external GPU memory spill store on the Samsung T7 (ARCANE's `arcane-platform::spill` layer).
extension RustBackend {
    /// Runs one `gpu-spill` backend action: `status` (live measurements and store state),
    /// `self-test` (real Metal buffers spilled to the T7 and restored, checked byte for byte) or
    /// `benchmark` (one Metal workload kept in memory and the same workload spilled through the T7).
    public static func gpuSpill(_ action: String) throws -> [String: Any] {
        guard let object = try jsonCommand("gpu-spill", payload: ["action": action]) as? [String: Any] else {
            throw Failure("the Rust backend returned an invalid gpu-spill result for \(action)")
        }
        return object
    }
}
