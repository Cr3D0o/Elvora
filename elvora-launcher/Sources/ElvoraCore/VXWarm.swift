import Foundation

/// The bounded, 8 GB-safe warm policy. The runtime defaults to two thirds of the
/// logical cores; this policy never does.
public enum VXWarmPolicy {
    /// The first warm is deliberately bounded. Raise it only after a measured warm.
    public static let firstPassKeyLimit = VXManifest.firstPassLimit
    public static let maximumWorkers = 2
    public static let workersAfterPressure = 1
    public static let minimumKeys = VXManifest.minimumWarmKeys
    /// A hard ceiling for the warm tree. The measured Rank 2 warm started around 0.6 GB; this
    /// leaves ample room for Wine and the host compiler while refusing runaway growth on an
    /// 8 GB Mac. It is a stop condition, never an eviction or a cache deletion.
    public static let maximumWarmResidentMB = 4_096

    public static func limit(for manifest: VXManifest) -> Int {
        guard let raw = try? RustBackend.jsonCommand("vx-warm-limit", payload: [
            "keyCount": manifest.keys.count,
        ]),
        let object = raw as? [String: Any],
        let limit = (object["limit"] as? NSNumber)?.intValue else { return 0 }
        return limit
    }

    public static func workers(memoryPressure: Bool) -> Int {
        guard let raw = try? RustBackend.jsonCommand("vx-warm-workers", payload: [
            "memoryPressure": memoryPressure,
        ]),
        let object = raw as? [String: Any],
        let workers = (object["workers"] as? NSNumber)?.intValue else { return workersAfterPressure }
        return workers
    }

    public static func workers(pressureLevel: Int) -> Int {
        guard let raw = try? RustBackend.jsonCommand("vx-warm-workers", payload: [
            "pressureLevel": pressureLevel,
        ]),
        let object = raw as? [String: Any],
        let workers = (object["workers"] as? NSNumber)?.intValue else { return workersAfterPressure }
        return workers
    }

    /// A requested cap is additionally bounded to half of physical memory, so an 8 GB Mac cannot
    /// be handed an 8 GB warm budget even by an explicit option. The floor stays 512 MB.
    public static func memoryLimitMB(requested: Int, physicalMemoryBytes: UInt64) -> Int {
        guard let raw = try? RustBackend.jsonCommand("vx-warm-memory-limit", payload: [
            "requested": requested,
            "physicalMemoryBytes": NSNumber(value: physicalMemoryBytes),
        ]),
        let object = raw as? [String: Any],
        let limit = (object["limit"] as? NSNumber)?.intValue else { return 512 }
        return limit
    }

    /// A warm is a heavy job: it needs a real selection and it must not silently warm the
    /// whole catalogue when a recording run produced too little.
    public static func validate(_ manifest: VXManifest) throws {
        let raw = try RustBackend.jsonCommand("vx-warm-validate-selection", payload: [
            "keyCount": manifest.keys.count,
        ])
        guard let object = raw as? [String: Any] else {
            throw RustBackend.Failure("the Rust VORTEX backend returned an invalid warm selection result")
        }
        if object["valid"] as? Bool == true { return }
        switch object["error"] as? String {
        case "empty": throw VXManifestError.empty
        case "tooFewKeys": throw VXManifestError.tooFewKeys(manifest.keys.count)
        default:
            throw RustBackend.Failure("the Rust VORTEX backend rejected the warm selection")
        }
    }

    /// Validate the exact manifest against the active cache and launch side before a warm
    /// process starts. This is the same schema/identity/build/mode/text contract the prebuild
    /// path enforces; a future manifest must never reach `--selection`. A truncated first-pass
    /// manifest is valid for warm: its keys are already bounded to `firstPassKeyLimit`.
    public static func validate(_ manifest: VXManifest,
                                cache: VXCacheState,
                                manifestURL: URL,
                                mode: String) throws {
        try RustBackend.warmValidate(manifest: manifest, cache: cache,
                                     manifestURL: manifestURL, mode: mode)
    }
}

/// The user-visible state of the preparation phase. `warming` is not persisted; a record with
/// `completed == false` is reported as `.partial` after the process ends or is cancelled.
public enum VXWarmState: String, Codable, CaseIterable, Sendable {
    case cold, recorded, warming, partial, warm, stale

    public var isPrepared: Bool { self == .warm }
}

/// One driver-cache warm and the result the runtime reported for one exact manifest.
///
/// The runtime fingerprint is the value `victory warm` printed. The launcher does not
/// recompute it: the runtime's translator/driver state is not available before a host device
/// exists. `hostPipelineBuilt` stays false unless the host library bytes actually changed.
public struct VXWarmResult: Codable, Equatable, Sendable, Identifiable {
    public static let schemaVersion = 1

    public var id: UUID
    public var version: Int
    public var manifestFingerprint: String
    public var runtimeFingerprint: String?
    public var requestedKeys: Int
    public var knownKeys: Int
    public var skippedKeys: Int
    public var made: Int
    public var bad: Int
    public var refused: Int
    public var crashed: Int
    public var durationSeconds: Double
    public var driverCacheBytesBefore: Int64?
    public var driverCacheBytesAfter: Int64?
    public var hostLibraryBytesBefore: Int64?
    public var hostLibraryBytesAfter: Int64?
    public var hostPipelineBuilt: Bool
    public var logPath: String?
    public var startedAt: Date
    public var finishedAt: Date?
    public var succeeded: Bool
    public var completed: Bool
    /// Filled by a later prepared launch, not by `warm` itself.
    public var timeToFirstFrameSeconds: Double?
    public var firstFrameTimesMS: [Double]
    public var preparedRunToken: String?
    public var failure: String?
    /// Rank 3 evidence. Optional so old warm records still decode.
    public var peakResidentMB: Double?
    public var peakFootprintMB: Double?
    /// System-wide swap used at the peak sample; never a per-warm allocation charge.
    public var peakSwapUsedMB: Int?
    public var pressureEvents: Int?
    public var memorySamples: Int?
    public var memoryBudgetMB: Int?
    public var workerLimit: Int?
    /// Rank 7 scoped ledger evidence. Optional so every Rank 2–6 record still decodes.
    public var driverIdentity: String?
    public var manifestVersion: Int?
    public var currentFingerprintBad: Int?
    public var foreignFingerprintEntries: Int?
    public var malformedLedgerLines: Int?
    public var ledgerVerified: Bool?

    public init(id: UUID = UUID(),
                version: Int = VXWarmResult.schemaVersion,
                manifestFingerprint: String,
                runtimeFingerprint: String? = nil,
                requestedKeys: Int,
                knownKeys: Int = 0,
                skippedKeys: Int = 0,
                made: Int = 0,
                bad: Int = 0,
                refused: Int = 0,
                crashed: Int = 0,
                durationSeconds: Double = 0,
                driverCacheBytesBefore: Int64? = nil,
                driverCacheBytesAfter: Int64? = nil,
                hostLibraryBytesBefore: Int64? = nil,
                hostLibraryBytesAfter: Int64? = nil,
                hostPipelineBuilt: Bool = false,
                logPath: String? = nil,
                startedAt: Date = Date(),
                finishedAt: Date? = nil,
                succeeded: Bool = false,
                completed: Bool = false,
                timeToFirstFrameSeconds: Double? = nil,
                firstFrameTimesMS: [Double] = [],
                preparedRunToken: String? = nil,
                failure: String? = nil,
                peakResidentMB: Double? = nil,
                peakFootprintMB: Double? = nil,
                peakSwapUsedMB: Int? = nil,
                pressureEvents: Int? = nil,
                memorySamples: Int? = nil,
                memoryBudgetMB: Int? = nil,
                workerLimit: Int? = nil,
                driverIdentity: String? = nil,
                manifestVersion: Int? = nil,
                currentFingerprintBad: Int? = nil,
                foreignFingerprintEntries: Int? = nil,
                malformedLedgerLines: Int? = nil,
                ledgerVerified: Bool? = nil) {
        self.id = id
        self.version = version
        self.manifestFingerprint = manifestFingerprint
        self.runtimeFingerprint = runtimeFingerprint
        self.requestedKeys = requestedKeys
        self.knownKeys = knownKeys
        self.skippedKeys = skippedKeys
        self.made = made
        self.bad = bad
        self.refused = refused
        self.crashed = crashed
        self.durationSeconds = durationSeconds
        self.driverCacheBytesBefore = driverCacheBytesBefore
        self.driverCacheBytesAfter = driverCacheBytesAfter
        self.hostLibraryBytesBefore = hostLibraryBytesBefore
        self.hostLibraryBytesAfter = hostLibraryBytesAfter
        self.hostPipelineBuilt = hostPipelineBuilt
        self.logPath = logPath
        self.startedAt = startedAt
        self.finishedAt = finishedAt
        self.succeeded = succeeded
        self.completed = completed
        self.timeToFirstFrameSeconds = timeToFirstFrameSeconds
        self.firstFrameTimesMS = firstFrameTimesMS
        self.preparedRunToken = preparedRunToken
        self.failure = failure
        self.peakResidentMB = peakResidentMB
        self.peakFootprintMB = peakFootprintMB
        self.peakSwapUsedMB = peakSwapUsedMB
        self.pressureEvents = pressureEvents
        self.memorySamples = memorySamples
        self.memoryBudgetMB = memoryBudgetMB
        self.workerLimit = workerLimit
        self.driverIdentity = driverIdentity
        self.manifestVersion = manifestVersion
        self.currentFingerprintBad = currentFingerprintBad
        self.foreignFingerprintEntries = foreignFingerprintEntries
        self.malformedLedgerLines = malformedLedgerLines
        self.ledgerVerified = ledgerVerified
    }

    /// The unambiguous name for the system-wide swap evidence above.
    public var peakSystemSwapUsedMB: Int? { peakSwapUsedMB }

    public var driverCacheGrowthBytes: Int64? {
        guard let before = driverCacheBytesBefore, let after = driverCacheBytesAfter else { return nil }
        return after - before
    }

    /// The selected keys this cache knew. Older records, written before the parser ordering fix,
    /// stored zero; the runtime's own requested/skipped counts are the same evidence and make the
    /// display honest without rewriting the record.
    public var selectedKnownKeys: Int {
        knownKeys > 0 ? knownKeys : max(0, requestedKeys - skippedKeys)
    }

    public var hostLibraryChanged: Bool {
        guard let before = hostLibraryBytesBefore, let after = hostLibraryBytesAfter else { return false }
        return before != after
    }

    /// The state for this exact manifest. A result with another manifest fingerprint is stale,
    /// never a warm for the current selection.
    public func state(for manifest: VXManifest?) -> VXWarmState {
        guard let manifest else { return .cold }
        guard manifestFingerprint == manifest.fingerprint else { return .stale }
        guard completed else { return .partial }
        guard succeeded else { return .partial }
        guard bad == 0 else { return .partial }
        guard currentFingerprintBad ?? 0 == 0 else { return .partial }
        guard ledgerVerified != false else { return .partial }
        guard runtimeFingerprint?.isEmpty == false else { return .partial }
        return .warm
    }
}

/// The persisted result history, keyed by manifest fingerprint. A manifest is immutable for a
/// given fingerprint, so a result can be associated with exactly that selection.
public struct VXWarmRecords: Codable, Equatable, Sendable {
    public static let schemaVersion = 1
    public var version: Int
    public var results: [String: VXWarmResult]

    public init(version: Int = VXWarmRecords.schemaVersion,
                results: [String: VXWarmResult] = [:]) {
        self.version = version
        self.results = results
    }

    public func result(for manifest: VXManifest) -> VXWarmResult? {
        results[manifest.fingerprint]
    }
}

/// A small versioned JSON store beside `vx-tuning.json`. It never writes into a game dump, a
/// save, a cache or a `.Elvora` store.
public enum VXWarmStoreError: LocalizedError, Equatable, Sendable {
    case unreadable(String)
    case corrupt(String)
    case unsupportedVersion(Int)

    public var errorDescription: String? {
        switch self {
        case .unreadable(let path):
            return "The VORTEX warm record at \(path) could not be read."
        case .corrupt(let path):
            return "The VORTEX warm record at \(path) is corrupt; it was not treated as empty."
        case .unsupportedVersion(let version):
            return "The VORTEX warm record schema \(version) is newer than this launcher supports."
        }
    }
}

public struct VXWarmStore: @unchecked Sendable {
    public let folder: URL
    public let fileManager: FileManager

    public init(folder: URL = PerformanceStore.defaultFolder, fileManager: FileManager = .default) {
        self.folder = folder
        self.fileManager = fileManager
    }

    public var file: URL { folder.appendingPathComponent("vx-warm.json") }

    private static let mutationLock = NSLock()
    private static let maximumBytes = 16 << 20

    /// A corrupt or future record is an error, not an empty history. Callers that only display
    /// evidence may use `try?`; preparation and launch gates must not.
    public func load() throws -> VXWarmRecords {
        guard fileManager.fileExists(atPath: file.path) else { return VXWarmRecords() }
        guard let values = try? file.resourceValues(forKeys: [.fileSizeKey]),
              let size = values.fileSize, size <= Self.maximumBytes else {
            throw VXWarmStoreError.corrupt(file.path)
        }
        guard let data = try? Data(contentsOf: file) else {
            throw VXWarmStoreError.unreadable(file.path)
        }
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .secondsSince1970
        let records: VXWarmRecords
        do {
            records = try decoder.decode(VXWarmRecords.self, from: data)
        } catch {
            throw VXWarmStoreError.corrupt(file.path)
        }
        guard records.version <= VXWarmRecords.schemaVersion else {
            throw VXWarmStoreError.unsupportedVersion(records.version)
        }
        return records
    }

    /// Serialize the read-modify-write so a UI poll and a finish callback cannot overwrite one
    /// another. This is the same discipline as `VXTuningStore`.
    @discardableResult
    public func update(_ body: (inout VXWarmRecords) -> Void) throws -> VXWarmRecords {
        Self.mutationLock.lock()
        defer { Self.mutationLock.unlock() }
        var records = try load()
        body(&records)
        try save(records)
        return records
    }

    public func save(_ records: VXWarmRecords) throws {
        try fileManager.createDirectory(at: folder, withIntermediateDirectories: true)
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .secondsSince1970
        encoder.outputFormatting = [.sortedKeys, .prettyPrinted]
        try encoder.encode(records).write(to: file, options: .atomic)
    }

    public func record(_ result: VXWarmResult) throws {
        try update { records in
            records.results[result.manifestFingerprint] = result
            // A long-lived install should not grow this evidence file without bound. Keep the
            // newest 32 exact manifests; the current manifest is always retained.
            if records.results.count > 32 {
                let ordered = records.results.values.sorted { $0.startedAt > $1.startedAt }
                records.results = Dictionary(uniqueKeysWithValues: ordered.prefix(32).map {
                    ($0.manifestFingerprint, $0)
                })
            }
        }
    }

    /// Attach a prepared launch's startup evidence to the exact warm result. The result keeps
    /// its manifest fingerprint; a mismatched fingerprint is ignored.
    public func attachStartup(manifest: VXManifest, timeToFirstFrameSeconds: Double,
                              firstFrameTimesMS: [Double], preparedRunToken: String) throws {
        try update { records in
            guard var result = records.results[manifest.fingerprint],
                  result.manifestFingerprint == manifest.fingerprint else { return }
            result.timeToFirstFrameSeconds = timeToFirstFrameSeconds
            result.firstFrameTimesMS = firstFrameTimesMS
            result.preparedRunToken = preparedRunToken
            records.results[manifest.fingerprint] = result
        }
    }

    public func reset() {
        try? fileManager.removeItem(at: file)
    }
}
