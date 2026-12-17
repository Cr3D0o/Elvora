import CryptoKit
import Foundation

/// Rank 4's host-library prebuild policy. The runtime's selection path is the only operation
/// that writes `host-pipelines.bin`; this policy bounds that operation before it starts.
public enum VXPrebuildPolicy {
    public static let maximumWorkers = 2
    public static let workersAfterPressure = 1
    /// The selected scope is exactly one shader archive. The runtime enforces the same value and
    /// refuses a directory or a larger file before reading it.
    public static let maximumPackBytes: Int64 = 1 << 30
    public static let maximumResidentMB = 4_096
    public static let defaultTimeout: TimeInterval = 30 * 60

    /// The original dump's shader archive, never the symlink-only stage. A dump may put the
    /// executable at its root with the archive in `Game/` (GTA VI), or both together; only a
    /// regular, non-symlink archive in one of those two locations is accepted here.
    public static func packRoot(for plan: VXPlay.Plan, fileManager: FileManager = .default) -> URL? {
        guard let source = plan.source else { return nil }
        return packRoot(source: source, fileManager: fileManager)
    }

    static func packRoot(source: URL, fileManager: FileManager = .default) -> URL? {
        let folder = source.deletingLastPathComponent()
        guard !isSymbolicLink(folder, fileManager: fileManager),
              !isSymbolicLink(source, fileManager: fileManager) else { return nil }
        let game = folder.appendingPathComponent("Game", isDirectory: true)
        guard !isSymbolicLink(game, fileManager: fileManager) else { return nil }
        let resolvedSource = folder.resolvingSymlinksInPath().standardizedFileURL
        let resolvedGame = game.resolvingSymlinksInPath().standardizedFileURL
        for archive in [folder.appendingPathComponent("shaders.rpf"),
                        game.appendingPathComponent("shaders.rpf")] {
            guard let values = try? archive.resourceValues(forKeys: [.isRegularFileKey,
                                                                      .isSymbolicLinkKey,
                                                                      .fileSizeKey]),
                  values.isRegularFile == true,
                  values.isSymbolicLink != true,
                  (values.fileSize ?? 0) > 0,
                  Int64(values.fileSize ?? 0) <= maximumPackBytes else { continue }
            // A symlinked ancestor must not make an archive look as if it were inside the dump.
            // Compare the canonical folders, not only the lexical path components.
            let resolvedArchive = archive.deletingLastPathComponent()
                .resolvingSymlinksInPath().standardizedFileURL
            guard resolvedArchive == resolvedSource || resolvedArchive == resolvedGame else { continue }
            return archive
        }
        return nil
    }

    /// Validate the pack and the exact manifest before a runtime process is launched.
    @discardableResult
    public static func validate(packRoot: URL,
                                source: URL,
                                manifest: VXManifest,
                                manifestURL: URL,
                                cache: VXCacheState,
                                mode: String,
                                fileManager: FileManager = .default) throws -> Int64 {
        guard manifest.version == VXManifest.schemaVersion else {
            throw VXPrebuildError.manifestVersionUnsupported(manifest.version)
        }
        guard !manifest.truncated else {
            throw VXPrebuildError.manifestTruncated
        }
        guard manifest.identity == cache.identity.digest else {
            throw VXPrebuildError.manifestIdentityMismatch
        }
        guard manifest.titleID == cache.identity.titleID else {
            throw VXPrebuildError.manifestIdentityMismatch
        }
        guard manifest.mode == mode else {
            throw VXPrebuildError.manifestModeMismatch(manifest.mode, mode)
        }
        if !manifest.build.isEmpty, manifest.build != cache.identity.build {
            throw VXPrebuildError.manifestBuildMismatch(manifest.build, cache.identity.build)
        }
        guard let manifestValues = try? manifestURL.resourceValues(forKeys: [.fileSizeKey]),
              let size = manifestValues.fileSize,
              size <= VXManifestStore.maximumTextBytes else {
            throw VXManifestError.textMismatch
        }
        guard let text = try? String(contentsOf: manifestURL, encoding: .utf8),
              text == manifest.text else {
            throw VXManifestError.textMismatch
        }
        guard !manifest.keys.isEmpty else { throw VXManifestError.empty }
        guard let values = try? packRoot.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey,
                                                                  .fileSizeKey]),
              values.isRegularFile == true else {
            throw VXPrebuildError.packNotRegular(packRoot.path)
        }
        guard values.isSymbolicLink != true else {
            throw VXPrebuildError.packIsSymbolicLink(packRoot.path)
        }
        let bytes = Int64(values.fileSize ?? 0)
        guard bytes > 0 else { throw VXPrebuildError.packEmpty(packRoot.path) }
        guard bytes <= maximumPackBytes else {
            throw VXPrebuildError.packTooLarge(bytes, maximumPackBytes)
        }
        let sourceFolder = source.deletingLastPathComponent().standardizedFileURL
        let archiveFolder = packRoot.deletingLastPathComponent().standardizedFileURL
        let gameFolder = sourceFolder.appendingPathComponent("Game", isDirectory: true)
        guard !isSymbolicLink(source, fileManager: fileManager),
              !isSymbolicLink(sourceFolder, fileManager: fileManager),
              !isSymbolicLink(archiveFolder, fileManager: fileManager),
              !isSymbolicLink(gameFolder, fileManager: fileManager) else {
            throw VXPrebuildError.packSymlinkDirectory(packRoot.path)
        }
        let resolvedSource = sourceFolder.resolvingSymlinksInPath().standardizedFileURL
        let resolvedArchive = archiveFolder.resolvingSymlinksInPath().standardizedFileURL
        let resolvedGame = gameFolder.resolvingSymlinksInPath().standardizedFileURL
        guard resolvedArchive == resolvedSource || resolvedArchive == resolvedGame else {
            throw VXPrebuildError.packOutsideSource(packRoot.path)
        }
        return bytes
    }

    private static func isSymbolicLink(_ url: URL, fileManager: FileManager) -> Bool {
        (try? url.resourceValues(forKeys: [.isSymbolicLinkKey]).isSymbolicLink) == true
    }

    public static func workers(pressureLevel: Int) -> Int {
        pressureLevel >= VXMemoryTelemetry.defaultPressureEventLevel
            ? workersAfterPressure : maximumWorkers
    }

    /// Prebuild is a bounded one-archive job, so a warning (level 2) only reduces it to one
    /// worker; only critical pressure stops it. A process at its 4 GB budget or above is always
    /// stopped, and the sampler still records swap and pressure evidence.
    public static func stopReason(_ sampler: VXMemorySampler, pressureLevel: Int) -> String? {
        if sampler.overBudget {
            return "The host prebuild exceeded its \(sampler.budgetMB) MB memory budget (\(sampler.summary))."
        }
        if pressureLevel >= 4, sampler.sampleCount > 0 {
            return "The host prebuild reached critical macOS memory-pressure level 4; it was stopped to protect the title."
        }
        return nil
    }

    public static func memoryLimitMB(requested: Int, physicalMemoryBytes: UInt64) -> Int {
        VXWarmPolicy.memoryLimitMB(requested: requested, physicalMemoryBytes: physicalMemoryBytes)
    }
}

public enum VXPrebuildError: LocalizedError, Equatable, Sendable {
    case noCache
    case noPackRoot
    case packNotRegular(String)
    case packIsSymbolicLink(String)
    case packEmpty(String)
    case packTooLarge(Int64, Int64)
    case packOutsideSource(String)
    case packSymlinkDirectory(String)
    case manifestIdentityMismatch
    case manifestVersionUnsupported(Int)
    case manifestTruncated
    case manifestModeMismatch(String, String)
    case manifestBuildMismatch(String, String)
    case backupVerificationFailed(String)
    case backupFailed(String)
    case pendingLibraryInvalid(String)
    case noOutput(String)
    case noMatchedPipelines

    public var errorDescription: String? {
        switch self {
        case .noCache: return "The VORTEX identity cache is not active, so host prebuild was not started."
        case .noPackRoot: return "No regular Game/shaders.rpf was found in the original title dump."
        case .packNotRegular(let path): return "The pack root is not a regular shader archive: \(path)"
        case .packIsSymbolicLink(let path): return "The pack root is a symbolic link; pass the original archive: \(path)"
        case .packEmpty(let path): return "The pack root is empty: \(path)"
        case .packTooLarge(let bytes, let cap):
            return "The pack scope is \(bytes) bytes, above the \(cap) byte selected-prebuild cap for 8 GB."
        case .packOutsideSource(let path):
            return "The pack root is not in the original title dump: \(path)"
        case .packSymlinkDirectory(let path):
            return "The pack root or one of its dump folders is a symbolic link; use the original dump: \(path)"
        case .manifestIdentityMismatch:
            return "The pipeline manifest belongs to a different cache identity."
        case .manifestVersionUnsupported(let version):
            return "The pipeline manifest schema version \(version) is not supported; record it again."
        case .manifestTruncated:
            return "The pipeline manifest was truncated at its first-pass key cap; record a complete manifest before prebuilding."
        case .manifestModeMismatch(let recorded, let requested):
            return "The pipeline manifest is for mode \(recorded), not \(requested)."
        case .manifestBuildMismatch(let recorded, let current):
            return "The pipeline manifest is for build \(recorded), not \(current)."
        case .backupVerificationFailed(let path):
            return "The host-library backup could not be verified; prebuild did not start: \(path)"
        case .backupFailed(let reason):
            return "The host-library backup could not be made; prebuild did not start: \(reason)"
        case .pendingLibraryInvalid(let path):
            return "The runtime's pending host library failed verification; it was not promoted: \(path)"
        case .noOutput(let log):
            return "The runtime did not print a complete prebuild summary; see \(log)."
        case .noMatchedPipelines:
            return "The selection matched no pack-backed pipeline; nothing was reported as built."
        }
    }
}

/// The terminal state of one host-pipeline prebuild. `succeeded` is the only complete state;
/// `partial` means the runtime completed with incomplete coverage, and `failed` means the run
/// did not finish successfully. The status is persisted beside the counts so a reader does not
/// have to infer completeness from `successfulKeys` alone.
public enum VXPrebuildStatus: String, Codable, Sendable {
    case succeeded, partial, failed
}

/// One runtime prebuild result. Every count is parsed from the runtime's own stdout; stats the
/// runtime did not print stay nil rather than becoming invented zeros.
public struct VXPrebuildResult: Codable, Equatable, Sendable, Identifiable {
    public static let schemaVersion = 1

    public var id: UUID
    public var version: Int
    public var manifestFingerprint: String
    public var mode: String
    public var titleID: String
    public var cacheIdentity: String
    public var packRoot: String
    public var packBytes: Int64
    public var selectedKeys: Int
    public var requestedKeys: Int
    public var matchedKeys: Int
    public var unmatchedKeys: Int
    public var alreadyPrebuilt: Int
    public var loaded: Int
    public var newlyBuilt: Int
    public var refused: Int
    public var excluded: Int
    public var duplicates: Int
    public var unkeyable: Int
    public var libraryBytesBefore: Int64?
    public var libraryBytesAfter: Int64?
    public var prebuiltIndexBytes: Int64?
    /// The number of selected keys present in `prebuilt-pipelines.txt` (its first line is the
    /// library tag). This is scoped to the exact manifest, never the whole host library.
    public var successfulKeys: Int?
    /// The exact selected keys present in this run's host library, in runtime index order.
    public var successfulKeyList: [String]?
    public var prebuiltIndexPath: String?
    public var pendingLibraryPromoted: Bool
    public var backupPath: String?
    public var backupVerified: Bool
    public var durationSeconds: Double
    public var peakResidentMB: Double?
    public var peakFootprintMB: Double?
    public var peakSystemSwapUsedMB: Int?
    public var pressureEvents: Int?
    public var memorySamples: Int?
    public var memoryBudgetMB: Int
    public var workerLimit: Int
    public var logPath: String
    public var startedAt: Date
    public var finishedAt: Date?
    public var succeeded: Bool
    public var completed: Bool
    public var failure: String?
    /// The runner's terminal state. Optional so version-1 records written before this field still
    /// decode; `effectiveStatus` is the authoritative completeness view.
    public var status: VXPrebuildStatus?

    public init(id: UUID = UUID(), version: Int = VXPrebuildResult.schemaVersion,
                manifestFingerprint: String, mode: String, titleID: String, cacheIdentity: String,
                packRoot: String, packBytes: Int64, selectedKeys: Int,
                requestedKeys: Int = 0, matchedKeys: Int = 0, unmatchedKeys: Int = 0,
                alreadyPrebuilt: Int = 0, loaded: Int = 0, newlyBuilt: Int = 0,
                refused: Int = 0, excluded: Int = 0, duplicates: Int = 0, unkeyable: Int = 0,
                libraryBytesBefore: Int64? = nil, libraryBytesAfter: Int64? = nil,
                prebuiltIndexBytes: Int64? = nil, successfulKeys: Int? = nil,
                successfulKeyList: [String]? = nil,
                prebuiltIndexPath: String? = nil, pendingLibraryPromoted: Bool = false,
                backupPath: String? = nil,
                backupVerified: Bool = false, durationSeconds: Double = 0,
                peakResidentMB: Double? = nil, peakFootprintMB: Double? = nil,
                peakSystemSwapUsedMB: Int? = nil, pressureEvents: Int? = nil,
                memorySamples: Int? = nil, memoryBudgetMB: Int = VXPrebuildPolicy.maximumResidentMB,
                workerLimit: Int = VXPrebuildPolicy.maximumWorkers, logPath: String,
                startedAt: Date = Date(), finishedAt: Date? = nil, succeeded: Bool = false,
                completed: Bool = false, failure: String? = nil,
                status: VXPrebuildStatus? = nil) {
        self.id = id
        self.version = version
        self.manifestFingerprint = manifestFingerprint
        self.mode = mode
        self.titleID = titleID
        self.cacheIdentity = cacheIdentity
        self.packRoot = packRoot
        self.packBytes = packBytes
        self.selectedKeys = selectedKeys
        self.requestedKeys = requestedKeys
        self.matchedKeys = matchedKeys
        self.unmatchedKeys = unmatchedKeys
        self.alreadyPrebuilt = alreadyPrebuilt
        self.loaded = loaded
        self.newlyBuilt = newlyBuilt
        self.refused = refused
        self.excluded = excluded
        self.duplicates = duplicates
        self.unkeyable = unkeyable
        self.libraryBytesBefore = libraryBytesBefore
        self.libraryBytesAfter = libraryBytesAfter
        self.prebuiltIndexBytes = prebuiltIndexBytes
        self.successfulKeys = successfulKeys
        self.successfulKeyList = successfulKeyList
        self.prebuiltIndexPath = prebuiltIndexPath
        self.pendingLibraryPromoted = pendingLibraryPromoted
        self.backupPath = backupPath
        self.backupVerified = backupVerified
        self.durationSeconds = durationSeconds
        self.peakResidentMB = peakResidentMB
        self.peakFootprintMB = peakFootprintMB
        self.peakSystemSwapUsedMB = peakSystemSwapUsedMB
        self.pressureEvents = pressureEvents
        self.memorySamples = memorySamples
        self.memoryBudgetMB = memoryBudgetMB
        self.workerLimit = workerLimit
        self.logPath = logPath
        self.startedAt = startedAt
        self.finishedAt = finishedAt
        self.succeeded = succeeded
        self.completed = completed
        self.failure = failure
        self.status = status
    }

    public var libraryGrowthBytes: Int64? {
        guard let before = libraryBytesBefore, let after = libraryBytesAfter else { return nil }
        return after - before
    }

    public var matchedFraction: Double? {
        guard requestedKeys > 0 else { return nil }
        return Double(matchedKeys) / Double(requestedKeys)
    }

    /// True when at least one selected pipeline was refused or is absent from the runtime's
    /// successful-key index. The index is the exact list of keys the library holds. This is
    /// coverage evidence only; use `effectiveStatus` or `isComplete` for readiness.
    public var partial: Bool {
        guard let successfulKeys else { return refused > 0 }
        return refused > 0 || successfulKeys < matchedKeys
    }

    /// The authoritative terminal state. A failure always wins, even if a contradictory flag or
    /// a legacy full-count index would otherwise make the record look complete. A stored success
    /// is accepted only when the raw flags agree; records without a status are classified
    /// conservatively.
    public var effectiveStatus: VXPrebuildStatus {
        // A failure always wins. A success is accepted only when every raw completeness flag
        // agrees; this keeps a contradictory stored status from making the record look complete.
        if failure != nil { return .failed }
        if let status {
            switch status {
            case .failed:
                return .failed
            case .partial:
                return completed ? .partial : .failed
            case .succeeded:
                return succeeded && completed && !partial ? .succeeded : .failed
            }
        }
        if succeeded && completed && !partial { return .succeeded }
        if completed && partial { return .partial }
        return .failed
    }

    /// True only for a record whose terminal state is a genuine success.
    public var isComplete: Bool { effectiveStatus == .succeeded }
}

/// The runtime's two prebuild summary forms:
/// `selection    N requested keys, M matched keys, U unmatched keys`
/// `pipelines    R records, D s: ...; A already prebuilt, L loaded, N newly built, F refused`
public struct VXPrebuildOutput: Equatable, Sendable {
    public var ledgerVersion: Int?
    public var requested: Int?
    public var matched: Int?
    public var unmatched: Int?
    public var records: Int?
    public var alreadyPrebuilt: Int?
    public var loaded: Int?
    public var newlyBuilt: Int?
    public var refused: Int?
    public var excluded: Int?
    public var duplicates: Int?
    public var unkeyable: Int?
    public var durationSeconds: Double?
    public var completed: Bool { requested != nil && matched != nil && newlyBuilt != nil }
}

public enum VXPrebuildParser {
    // These patterns are fixed. Compile them once instead of once per log line: a long runtime log
    // used to pay for three NSRegularExpression compilations on every unrelated line.
    private static let ledgerRegex = try? NSRegularExpression(pattern: #"^prebuild-ledger v(\d+)$"#)
    private static let selectionRegex = try? NSRegularExpression(pattern: #"^selection\s+(\d+) requested keys, (\d+) matched keys, (\d+) unmatched keys$"#)
    private static let pipelinesRegex = try? NSRegularExpression(pattern: #"^pipelines\s+(\d+) records, ([0-9.]+) s: (\d+) excluded, (\d+) duplicates, (\d+) without a key; (\d+) already prebuilt, (\d+) loaded, (\d+) newly built, (\d+) refused$"#)

    public static func parse(_ text: String) -> VXPrebuildOutput? {
        var output = VXPrebuildOutput()
        for line in text.split(whereSeparator: \.isNewline) {
            consume(line, into: &output)
        }
        return output.completed ? output : nil
    }

    /// Streams a runtime log instead of materialising the whole file as a String and a temporary
    /// array of line Strings. The summary is near the end, so this keeps peak memory bounded by
    /// the read buffer plus the longest line.
    public static func parse(file: URL) -> VXPrebuildOutput? {
        var output = VXPrebuildOutput()
        var invalidUTF8 = false
        let result = VXPrebuildLineReader.forEachLine(at: file) { line in
            guard isSummaryLine(line) else {
                // Most runtime lines cannot contribute to the summary. Keep validating the file,
                // but avoid allocating a String for ordinary ASCII lines.
                if !line.allSatisfy({ $0 < 0x80 }),
                   String(bytes: line, encoding: .utf8) == nil {
                    invalidUTF8 = true
                    return true
                }
                return false
            }
            guard let text = String(bytes: line, encoding: .utf8) else {
                invalidUTF8 = true
                return true
            }
            consume(text[...], into: &output)
            return false
        }
        guard !invalidUTF8, result != .failed else { return nil }
        return output.completed ? output : nil
    }

    private static func isSummaryLine(_ line: Data.SubSequence) -> Bool {
        line.starts(with: "prebuild-ledger ".utf8)
            || line.starts(with: "selection ".utf8)
            || line.starts(with: "pipelines ".utf8)
    }

    private static func consume(_ line: Substring, into output: inout VXPrebuildOutput) {
        if line.hasPrefix("prebuild-ledger ") {
            if let values = captures(ledgerRegex, in: line) {
                output.ledgerVersion = Int(values[0])
            }
        } else if line.hasPrefix("selection ") {
            if let values = captures(selectionRegex, in: line) {
                output.requested = Int(values[0])
                output.matched = Int(values[1])
                output.unmatched = Int(values[2])
            }
        } else if line.hasPrefix("pipelines ") {
            if let values = captures(pipelinesRegex, in: line) {
                output.records = Int(values[0])
                output.durationSeconds = Double(values[1])
                output.excluded = Int(values[2])
                output.duplicates = Int(values[3])
                output.unkeyable = Int(values[4])
                output.alreadyPrebuilt = Int(values[5])
                output.loaded = Int(values[6])
                output.newlyBuilt = Int(values[7])
                output.refused = Int(values[8])
            }
        }
    }

    private static func captures(_ regex: NSRegularExpression?, in line: Substring) -> [String]? {
        guard let regex else { return nil }
        let string = String(line)
        let range = NSRange(string.startIndex..<string.endIndex, in: string)
        guard let match = regex.firstMatch(in: string, range: range), match.numberOfRanges > 1 else {
            return nil
        }
        return (1..<match.numberOfRanges).compactMap { index in
            guard let range = Range(match.range(at: index), in: string) else { return nil }
            return String(string[range])
        }
    }
}

/// Streams UTF-8 text files one line at a time. A CR before LF is stripped so CRLF logs behave
/// the same as LF logs; the body receives the line without its terminator.
private enum VXPrebuildLineReader {
    enum Result: Equatable {
        case completed, stopped, failed
    }

    static func forEachLine(at url: URL, strictUTF8: Bool = false,
                            _ body: (Data.SubSequence) -> Bool) -> Result {
        guard let handle = try? FileHandle(forReadingFrom: url) else { return .failed }
        defer { try? handle.close() }
        var buffer = Data()
        while true {
            let chunk: Data
            do {
                guard let read = try handle.read(upToCount: 1 << 20), !read.isEmpty else { break }
                chunk = read
            } catch {
                return .failed
            }
            buffer.append(chunk)
            var start = buffer.startIndex
            while let newline = buffer[start...].firstIndex(of: 0x0A) {
                var line = buffer[start..<newline]
                start = buffer.index(after: newline)
                if line.last == 0x0D { line.removeLast() }
                if strictUTF8, String(bytes: line, encoding: .utf8) == nil { return .failed }
                if body(line) { return .stopped }
            }
            if start > buffer.startIndex {
                buffer.removeSubrange(buffer.startIndex..<start)
            }
        }
        if !buffer.isEmpty {
            var tail = buffer[...]
            if tail.last == 0x0D { tail.removeLast() }
            if strictUTF8, String(bytes: tail, encoding: .utf8) == nil { return .failed }
            if body(tail) { return .stopped }
        }
        return .completed
    }
}

/// The runtime saves a mapped library beside the live one as `host-pipelines.next`, and only
/// the next start renames it into place. Rank 4 promotes that pending file itself after the
/// runtime exits, but only after checking its seal and checksum; a failed or cancelled run leaves
/// it aside for the backup, never as the next run's library.
public enum VXPrebuildLibrary {
    public static let maximumBytes: Int64 = 4 << 30

    public static func verify(_ url: URL) -> Bool {
        guard let handle = try? FileHandle(forReadingFrom: url),
              let values = try? url.resourceValues(forKeys: [.fileSizeKey]),
              let fileSize = values.fileSize, fileSize > 0,
              Int64(fileSize) <= maximumBytes else { return false }
        defer { try? handle.close() }
        guard let header = try? handle.read(upToCount: 16), header.count >= 12 else { return false }
        let magic = header.prefix(4)
        let dataStart: Int
        let stored: UInt64
        if magic == Data("VPL2".utf8), header.count >= 16 {
            dataStart = 16
            stored = littleEndian(header[8..<16])
        } else if magic == Data("VPL1".utf8) {
            dataStart = 12
            stored = littleEndian(header[4..<12])
        } else {
            return false
        }
        if dataStart < header.count {
            // The header read may have consumed part of the payload.
            try? handle.seek(toOffset: UInt64(dataStart))
        }
        var hash: UInt64 = 0xcbf2_9ce4_8422_2325
        var remaining = Int64(fileSize - dataStart)
        while remaining > 0 {
            let count = Int(min(remaining, 1 << 20))
            guard let chunk = try? handle.read(upToCount: count), !chunk.isEmpty else { return false }
            for byte in chunk {
                hash = (hash ^ UInt64(byte)) &* 0x100_0000_01b3
            }
            remaining -= Int64(chunk.count)
        }
        return hash == stored
    }

    private static func littleEndian<C: Collection>(_ bytes: C) -> UInt64 where C.Element == UInt8 {
        bytes.enumerated().reduce(0) { value, pair in
            value | (UInt64(pair.element) << UInt64(pair.offset * 8))
        }
    }
}

/// Reads the runtime's `prebuilt-pipelines.txt`: the first line is the library tag, every
/// following non-empty line is one successfully stored key. It does not infer a key from a
/// count; a missing or malformed file is unverified rather than guessed.
public enum VXPrebuildIndex {
    /// The index is a tag plus one key per prebuilt pipeline; a larger app-owned file is refused
    /// before it is read into memory.
    public static let maximumBytes = 16 << 20

    public static func keys(at url: URL) -> [String] {
        guard isIndex(at: url) else { return [] }
        var keys: [String] = []
        var first = true
        guard VXPrebuildLineReader.forEachLine(at: url, strictUTF8: true, { line in
            if line.isEmpty { return false }
            if first { first = false; return false }
            if let key = key(from: line) { keys.append(key) }
            return false
        }) != .failed else { return [] }
        return keys
    }

    /// Reads only the keys selected by one manifest. The runtime index can describe the whole
    /// host library; building its complete key array only to filter it wastes memory.
    public static func keys(at url: URL, matching selected: Set<String>) -> [String] {
        guard isIndex(at: url) else { return [] }
        var keys: [String] = []
        var first = true
        guard VXPrebuildLineReader.forEachLine(at: url, strictUTF8: true, { line in
            if line.isEmpty { return false }
            if first { first = false; return false }
            if let key = key(from: line), selected.contains(key) { keys.append(key) }
            return false
        }) != .failed else { return [] }
        return keys
    }

    /// The gate and cache report need to know that the whole index is valid and at least one key
    /// follows the tag. Validate every line, but do not allocate a key array.
    public static func hasVerifiedKey(at url: URL) -> Bool {
        guard isIndex(at: url) else { return false }
        var first = true
        var found = false
        let result = VXPrebuildLineReader.forEachLine(at: url, strictUTF8: true) { line in
            if line.isEmpty { return false }
            if first { first = false; return false }
            if key(from: line) != nil { found = true }
            return false
        }
        return result == .completed && found
    }

    private static func isIndex(at url: URL) -> Bool {
        guard let values = try? url.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey]),
              values.isRegularFile == true,
              let size = values.fileSize, size <= maximumBytes else { return false }
        return true
    }

    private static func key(from line: Data.SubSequence) -> String? {
        let key = String(decoding: line, as: UTF8.self).trimmingCharacters(in: .whitespaces)
        guard key.count == 32, key.allSatisfy(\.isHexDigit) else { return nil }
        return key.lowercased()
    }
}

/// The launcher-owned marker that says the runtime's `prebuilt-pipelines.txt` came from a partial
/// or failed prebuild. The index can still list keys the library already held, so its presence
/// alone is not evidence that the selected manifest is fully prepared. A separate marker lets the
/// cache report and the pipeline-ahead gate refuse that partial state without deleting the useful
/// keys or touching the game dump.
public enum VXPrebuildPartialMarker {
    public static let fileName = "prebuild-partial.txt"
    public static let maximumBytes = 4 << 10

    public static func url(cache: URL) -> URL {
        cache.appendingPathComponent("pipelines", isDirectory: true)
            .appendingPathComponent(fileName, isDirectory: false)
    }

    public static func isPresent(cache: URL, fileManager: FileManager = .default) -> Bool {
        fileManager.fileExists(atPath: url(cache: cache).path)
    }

    /// Writes the exact manifest fingerprint that failed. The fingerprint is diagnostic; the
    /// marker's presence is the safety gate, so a malformed marker still blocks a complete claim.
    public static func write(cache: URL, fingerprint: String,
                             fileManager: FileManager = .default) throws {
        let marker = url(cache: cache)
        try fileManager.createDirectory(at: marker.deletingLastPathComponent(),
                                        withIntermediateDirectories: true)
        try Data((fingerprint + "\n").utf8).write(to: marker, options: .atomic)
    }

    public static func clear(cache: URL, fileManager: FileManager = .default) throws {
        let marker = url(cache: cache)
        if fileManager.fileExists(atPath: marker.path) {
            try fileManager.removeItem(at: marker)
        }
    }

    public static func fingerprint(cache: URL, fileManager: FileManager = .default) -> String? {
        let marker = url(cache: cache)
        guard let values = try? marker.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey]),
              values.isRegularFile == true,
              let size = values.fileSize, size <= maximumBytes,
              let text = try? String(contentsOf: marker, encoding: .utf8) else { return nil }
        let fingerprint = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return fingerprint.isEmpty ? nil : fingerprint
    }
}

/// A verified copy of the selected host-cache files and their digests. It is made before the
/// runtime is allowed to save a new library; no existing cache is deleted or moved by this type.
/// The content-addressed shader caches are not copied: their entries are derived, written
/// write-then-rename, and a valid entry is reused rather than rewritten.
public struct VXPrebuildBackup: Codable, Equatable, Sendable {
    public var folder: String
    public var hostLibrary: String?
    public var prebuiltIndex: String?
    public var pendingNext: String?
    public var earlyPipelines: String?
    public var hostLibraryBytes: Int64?
    public var prebuiltIndexBytes: Int64?
    public var pendingNextBytes: Int64?
    public var earlyPipelinesBytes: Int64?
    public var hostLibrarySHA256: String?
    public var prebuiltIndexSHA256: String?
    public var pendingNextSHA256: String?
    public var earlyPipelinesSHA256: String?
    public var createdAt: Date
}

/// Settles the runtime's write-then-rename pending library before a prebuild measures or starts.
/// A verified file is promoted; an invalid one is moved into the verified backup folder and
/// never becomes active.
public enum VXPrebuildPendingLibrary {
    @discardableResult
    public static func settle(cache: URL, backupFolder: URL,
                              fileManager: FileManager = .default) throws -> Bool {
        let pipelines = cache.appendingPathComponent("pipelines", isDirectory: true)
        let pending = pipelines.appendingPathComponent("host-pipelines.next")
        guard fileManager.fileExists(atPath: pending.path) else { return false }
        guard VXPrebuildLibrary.verify(pending) else {
            let rejected = backupFolder.appendingPathComponent("host-pipelines.next.rejected")
            try? fileManager.moveItem(at: pending, to: rejected)
            throw VXPrebuildError.pendingLibraryInvalid(pending.path)
        }
        let host = pipelines.appendingPathComponent("host-pipelines.bin")
        if fileManager.fileExists(atPath: host.path) {
            _ = try fileManager.replaceItemAt(host, withItemAt: pending,
                                              backupItemName: nil, options: [])
        } else {
            try fileManager.moveItem(at: pending, to: host)
        }
        return true
    }
}

public enum VXPrebuildBackupStore {
    public static func make(cache: URL, manifest: VXManifest,
                            now: Date = Date(),
                            fileManager: FileManager = .default) throws -> VXPrebuildBackup {
        let stamp = ISO8601DateFormatter().string(from: now)
            .replacingOccurrences(of: ":", with: "-")
        let folder = cache.appendingPathComponent("pipelines/backups/rank4-\(stamp)-\(manifest.shortFingerprint)",
                                                  isDirectory: true)
        do {
            try fileManager.createDirectory(at: folder, withIntermediateDirectories: true)
            var backup = VXPrebuildBackup(folder: folder.path, hostLibrary: nil,
                                          prebuiltIndex: nil, pendingNext: nil, earlyPipelines: nil,
                                          hostLibraryBytes: nil, prebuiltIndexBytes: nil,
                                          pendingNextBytes: nil, earlyPipelinesBytes: nil,
                                          hostLibrarySHA256: nil, prebuiltIndexSHA256: nil,
                                          pendingNextSHA256: nil, earlyPipelinesSHA256: nil,
                                          createdAt: now)
            let names = ["host-pipelines.bin", "prebuilt-pipelines.txt", "host-pipelines.next",
                         "early-pipelines.txt"]
            for name in names {
                let source = cache.appendingPathComponent("pipelines").appendingPathComponent(name)
                guard fileManager.fileExists(atPath: source.path) else { continue }
                // Refuse an oversized or non-regular app-owned file before copying it. The live
                // host library is capped at 4 GiB by its seal reader; the small indexes get the
                // same 16 MiB evidence bound as the launcher's JSON stores.
                let cap: Int64 = name == "host-pipelines.bin" ? VXPrebuildLibrary.maximumBytes : 16 << 20
                guard let sourceValues = try? source.resourceValues(forKeys: [.isRegularFileKey,
                                                                            .fileSizeKey]),
                      sourceValues.isRegularFile == true,
                      let sourceSize = sourceValues.fileSize,
                      Int64(sourceSize) <= cap,
                      name != "host-pipelines.bin" || sourceSize > 0 else {
                    throw VXPrebuildError.backupFailed("\(name) is not a regular file within \(cap) bytes")
                }
                let destination = folder.appendingPathComponent(name)
                try fileManager.copyItem(at: source, to: destination)
                let bytes = try fileSize(destination, fileManager: fileManager)
                let digest = try sha256(destination)
                guard try fileSize(destination, fileManager: fileManager) == bytes,
                      try sha256(destination) == digest else {
                    throw VXPrebuildError.backupVerificationFailed(destination.path)
                }
                switch name {
                case "host-pipelines.bin":
                    backup.hostLibrary = destination.path
                    backup.hostLibraryBytes = bytes
                    backup.hostLibrarySHA256 = digest
                case "prebuilt-pipelines.txt":
                    backup.prebuiltIndex = destination.path
                    backup.prebuiltIndexBytes = bytes
                    backup.prebuiltIndexSHA256 = digest
                case "early-pipelines.txt":
                    backup.earlyPipelines = destination.path
                    backup.earlyPipelinesBytes = bytes
                    backup.earlyPipelinesSHA256 = digest
                default:
                    backup.pendingNext = destination.path
                    backup.pendingNextBytes = bytes
                    backup.pendingNextSHA256 = digest
                }
            }
            let encoder = JSONEncoder()
            encoder.dateEncodingStrategy = .secondsSince1970
            encoder.outputFormatting = [.sortedKeys, .prettyPrinted]
            try encoder.encode(backup).write(to: folder.appendingPathComponent("backup.json"), options: .atomic)
            return backup
        } catch let error as VXPrebuildError {
            throw error
        } catch {
            throw VXPrebuildError.backupFailed(error.localizedDescription)
        }
    }

    private static func fileSize(_ url: URL, fileManager: FileManager) throws -> Int64 {
        guard let values = try? url.resourceValues(forKeys: [.fileSizeKey]),
              let size = values.fileSize else {
            throw VXPrebuildError.backupFailed("cannot read size of \(url.path)")
        }
        return Int64(size)
    }

    private static func sha256(_ url: URL) throws -> String {
        guard let handle = try? FileHandle(forReadingFrom: url) else {
            throw VXPrebuildError.backupFailed("cannot read \(url.path)")
        }
        defer { try? handle.close() }
        var hasher = SHA256()
        while true {
            let data = try handle.read(upToCount: 1 << 20) ?? Data()
            if data.isEmpty { break }
            hasher.update(data: data)
        }
        return hasher.finalize().map { String(format: "%02x", $0) }.joined()
    }
}

/// Persisted prebuild evidence beside the warm result. One exact manifest fingerprint owns one
/// result; a later manifest never reuses an older prebuild by accident.
public struct VXPrebuildRecords: Codable, Equatable, Sendable {
    public static let schemaVersion = 1
    public var version: Int
    public var results: [String: VXPrebuildResult]

    public init(version: Int = VXPrebuildRecords.schemaVersion,
                results: [String: VXPrebuildResult] = [:]) {
        self.version = version
        self.results = results
    }
}

public enum VXPrebuildStoreError: LocalizedError, Equatable, Sendable {
    case unreadable(String)
    case corrupt(String)
    case unsupportedVersion(Int)

    public var errorDescription: String? {
        switch self {
        case .unreadable(let path):
            return "The VORTEX prebuild record at \(path) could not be read."
        case .corrupt(let path):
            return "The VORTEX prebuild record at \(path) is corrupt; it was not treated as empty."
        case .unsupportedVersion(let version):
            return "The VORTEX prebuild record schema \(version) is newer than this launcher supports."
        }
    }
}

public struct VXPrebuildStore: @unchecked Sendable {
    public let folder: URL
    public let fileManager: FileManager

    private static let maximumBytes = 16 << 20

    public init(folder: URL = PerformanceStore.defaultFolder, fileManager: FileManager = .default) {
        self.folder = folder
        self.fileManager = fileManager
    }

    public var file: URL { folder.appendingPathComponent("vx-prebuild.json") }

    private static let mutationLock = NSLock()

    /// A corrupt or future record is an error, not an empty history. Display callers may use the
    /// non-throwing `result`; a new prebuild never overwrites an invalid store silently.
    public func loadThrowing() throws -> VXPrebuildRecords {
        guard fileManager.fileExists(atPath: file.path) else { return VXPrebuildRecords() }
        guard let values = try? file.resourceValues(forKeys: [.fileSizeKey]),
              let size = values.fileSize, size <= Self.maximumBytes else {
            throw VXPrebuildStoreError.corrupt(file.path)
        }
        guard let data = try? Data(contentsOf: file) else {
            throw VXPrebuildStoreError.unreadable(file.path)
        }
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .secondsSince1970
        let records: VXPrebuildRecords
        do {
            records = try decoder.decode(VXPrebuildRecords.self, from: data)
        } catch {
            throw VXPrebuildStoreError.corrupt(file.path)
        }
        guard records.version <= VXPrebuildRecords.schemaVersion else {
            throw VXPrebuildStoreError.unsupportedVersion(records.version)
        }
        return records
    }

    /// A non-throwing view for the evidence panel. It never turns invalid JSON into a new write.
    public func load() -> VXPrebuildRecords {
        (try? loadThrowing()) ?? VXPrebuildRecords()
    }

    public func result(for manifest: VXManifest) -> VXPrebuildResult? {
        load().results[manifest.fingerprint]
    }

    @discardableResult
    public func record(_ result: VXPrebuildResult) throws -> VXPrebuildRecords {
        Self.mutationLock.lock()
        defer { Self.mutationLock.unlock() }
        // Every newly written evidence record carries an explicit terminal state. A caller that
        // still constructs a legacy result without one gets the conservative derived value; the
        // raw vx-prebuild.json never depends on a reader recomputing completeness from counts.
        var result = result
        // Persist exactly the state a reader would derive. This covers legacy callers that pass
        // no status and contradictory callers that pass one; the evidence file must never carry
        // a success label its own failure, completion or coverage fields contradict.
        if result.status != result.effectiveStatus {
            result.status = result.effectiveStatus
        }
        var records = try loadThrowing()
        records.results[result.manifestFingerprint] = result
        if records.results.count > 32 {
            let ordered = records.results.values.sorted { $0.startedAt > $1.startedAt }
            records.results = Dictionary(uniqueKeysWithValues: ordered.prefix(32).map {
                ($0.manifestFingerprint, $0)
            })
        }
        try fileManager.createDirectory(at: folder, withIntermediateDirectories: true)
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .secondsSince1970
        encoder.outputFormatting = [.sortedKeys, .prettyPrinted]
        try encoder.encode(records).write(to: file, options: .atomic)
        return records
    }
}
