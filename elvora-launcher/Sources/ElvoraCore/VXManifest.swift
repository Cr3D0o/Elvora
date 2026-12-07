import CryptoKit
import Foundation

/// One reproducible selection of pipeline keys recorded from a clean VORTEX run.
///
/// The key order is significant: it is the order the runtime printed in
/// `early-pipelines.txt`, most recently drawn first. `fingerprint` names the exact
/// metadata and order, so a warm result can be tied to this manifest rather than
/// merely to the cache identity.
public struct VXManifest: Codable, Equatable, Sendable {
    public static let schemaVersion = 1
    public static let firstPassLimit = 2_000
    public static let minimumWarmKeys = 200

    public let version: Int
    public let titleID: String
    public let build: String
    public let identity: String
    /// `checkout` or `optimised`, with `-lowdetail` when that experiment changed the draw set.
    public let mode: String
    public let sourceRunToken: String
    public let recordedAt: Date
    public let keys: [String]
    /// True when the source list was longer than the first-pass cap and the tail was omitted.
    public let truncated: Bool
    /// SHA-256 over the canonical metadata and ordered keys.
    public let fingerprint: String

    public init(version: Int = VXManifest.schemaVersion,
                titleID: String,
                build: String,
                identity: String,
                mode: String,
                sourceRunToken: String,
                recordedAt: Date = Date(),
                keys: [String],
                limit: Int = VXManifest.firstPassLimit) {
        let normalized = VXManifest.normalize(keys)
        let limited = Array(normalized.keys.prefix(max(0, limit)))
        self.version = version
        self.titleID = titleID
        self.build = build
        self.identity = identity
        self.mode = mode
        self.sourceRunToken = sourceRunToken
        // The sidecar stores seconds since 1970. Quantize here so a save/load round trip and
        // the fingerprint describe exactly the same instant.
        let normalizedDate = Date(timeIntervalSince1970: (recordedAt.timeIntervalSince1970 * 1_000).rounded() / 1_000)
        self.recordedAt = normalizedDate
        self.keys = limited
        self.truncated = normalized.keys.count > limit
        self.fingerprint = VXManifest.fingerprint(titleID: titleID, build: build, identity: identity,
                                                  mode: mode, sourceRunToken: sourceRunToken,
                                                  recordedAt: normalizedDate, keys: limited,
                                                  truncated: self.truncated)
    }

    /// A manifest from an `early-pipelines.txt` source. Only 32-hex lines are keys; order is
    /// preserved and duplicates are removed case-insensitively.
    public init?(earlyPipelines url: URL,
                 titleID: String,
                 build: String,
                 identity: String,
                 mode: String,
                 sourceRunToken: String,
                 recordedAt: Date = Date(),
                 limit: Int = VXManifest.firstPassLimit,
                 fileManager: FileManager = .default) {
        guard let data = try? Data(contentsOf: url),
              let text = String(data: data, encoding: .utf8) else { return nil }
        let raw = text.split(whereSeparator: \.isNewline).map(String.init)
        self.init(titleID: titleID, build: build, identity: identity, mode: mode,
                  sourceRunToken: sourceRunToken, recordedAt: recordedAt, keys: raw, limit: limit)
    }

    /// The selection file the runtime's `warm --selection` reads.
    public var text: String {
        keys.joined(separator: "\n") + (keys.isEmpty ? "" : "\n")
    }

    /// A display-safe short fingerprint; the full value remains in `fingerprint`.
    public var shortFingerprint: String { String(fingerprint.prefix(16)) }

    /// The source list may have duplicates and non-key lines; this keeps the first valid
    /// occurrence of each key and remembers that something was dropped.
    private static func normalize(_ raw: [String]) -> (keys: [String], hadDuplicatesOrInvalid: Bool) {
        var seen = Set<String>()
        var keys: [String] = []
        var dropped = false
        for line in raw {
            let value = line.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            guard value.count == 32, value.allSatisfy({ $0.isHexDigit }) else {
                if !value.isEmpty { dropped = true }
                continue
            }
            if seen.insert(value).inserted {
                keys.append(value)
            } else {
                dropped = true
            }
        }
        return (keys, dropped)
    }

    /// Canonical, deterministic bytes for the manifest fingerprint. The timestamp is
    /// quantized to milliseconds so an encode/decode round trip does not change it.
    private static func canonical(titleID: String, build: String, identity: String, mode: String,
                                  sourceRunToken: String, recordedAt: Date, keys: [String],
                                  truncated: Bool) -> Data {
        var text = "vx-manifest\u{0}1\u{0}\(titleID)\u{0}\(build)\u{0}\(identity)\u{0}\(mode)"
        text += "\u{0}\(sourceRunToken)\u{0}\(Int64((recordedAt.timeIntervalSince1970 * 1_000).rounded()))"
        text += "\u{0}\(truncated ? 1 : 0)\u{0}\(keys.count)"
        for key in keys { text += "\u{0}\(key)" }
        return Data(text.utf8)
    }

    private static func fingerprint(titleID: String, build: String, identity: String, mode: String,
                                    sourceRunToken: String, recordedAt: Date, keys: [String],
                                    truncated: Bool) -> String {
        SHA256.hash(data: canonical(titleID: titleID, build: build, identity: identity, mode: mode,
                                    sourceRunToken: sourceRunToken, recordedAt: recordedAt,
                                    keys: keys, truncated: truncated))
            .map { String(format: "%02x", $0) }.joined()
    }

    private enum CodingKeys: String, CodingKey {
        case version, titleID, build, identity, mode, sourceRunToken, recordedAt, keys, truncated,
             fingerprint
    }

    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        let version = try values.decodeIfPresent(Int.self, forKey: .version) ?? 1
        let titleID = try values.decode(String.self, forKey: .titleID)
        let build = try values.decode(String.self, forKey: .build)
        let identity = try values.decode(String.self, forKey: .identity)
        let mode = try values.decode(String.self, forKey: .mode)
        let sourceRunToken = try values.decode(String.self, forKey: .sourceRunToken)
        let recordedAt = try values.decode(Date.self, forKey: .recordedAt)
        let keys = try values.decode([String].self, forKey: .keys)
        let truncated = try values.decodeIfPresent(Bool.self, forKey: .truncated) ?? false
        let storedFingerprint = try values.decode(String.self, forKey: .fingerprint)
        guard version == VXManifest.schemaVersion else {
            throw VXManifestError.unsupportedVersion(version)
        }
        let normalized = VXManifest.normalize(keys)
        // A sidecar with a duplicate/invalid key is not a manifest this build wrote.
        guard normalized.keys == keys, !normalized.hadDuplicatesOrInvalid else {
            throw VXManifestError.invalidKeys
        }
        let expected = VXManifest.fingerprint(titleID: titleID, build: build, identity: identity,
                                               mode: mode, sourceRunToken: sourceRunToken,
                                               recordedAt: recordedAt, keys: keys,
                                               truncated: truncated)
        guard expected == storedFingerprint else { throw VXManifestError.fingerprintMismatch }
        self.version = version
        self.titleID = titleID
        self.build = build
        self.identity = identity
        self.mode = mode
        self.sourceRunToken = sourceRunToken
        self.recordedAt = recordedAt
        self.keys = keys
        self.truncated = truncated
        self.fingerprint = storedFingerprint
    }
}

public enum VXManifestError: LocalizedError, Equatable, Sendable {
    case invalidKeys
    case fingerprintMismatch
    case textMismatch
    case tooFewKeys(Int)
    case empty
    case unsupportedVersion(Int)
    case cacheNotActive
    case cleanRunRequired

    public var errorDescription: String? {
        switch self {
        case .invalidKeys: return "The pipeline manifest contains an invalid or duplicate key."
        case .fingerprintMismatch: return "The pipeline manifest's fingerprint does not match its contents."
        case .textMismatch: return "The pipeline manifest's selection file does not match its JSON sidecar."
        case .tooFewKeys(let count):
            return "The pipeline manifest has only \(count) keys; at least \(VXManifest.minimumWarmKeys) are needed to warm."
        case .empty: return "The pipeline manifest is empty; record a clean run before warming."
        case .unsupportedVersion(let version):
            return "The pipeline manifest schema \(version) is newer than this launcher supports."
        case .cacheNotActive: return "The VORTEX identity cache is not active yet; seed its wide-store lists first."
        case .cleanRunRequired: return "Only a clean recording run can create a pipeline manifest."
        }
    }
}

/// The on-disk owner for reproducible manifests. It writes only under Application Support;
/// it never writes into the game dump, the Wine prefix, or an existing cache.
public struct VXManifestStore: @unchecked Sendable {
    public static let firstPassLimit = VXManifest.firstPassLimit
    public static let maximumSidecarBytes = 8 << 20
    public static let maximumTextBytes = 8 << 20
    public let root: URL
    public let fileManager: FileManager

    public init(root: URL = VXManifestStore.defaultRoot, fileManager: FileManager = .default) {
        self.root = root
        self.fileManager = fileManager
    }

    public static var defaultRoot: URL {
        FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("Elvora/Victory", isDirectory: true)
    }

    public func identityFolder(titleID: String, identity: String) -> URL {
        root.appendingPathComponent(VXCacheLayout.safeComponent(titleID), isDirectory: true)
            .appendingPathComponent(VXCacheLayout.safeComponent(identity), isDirectory: true)
    }

    public func jsonURL(titleID: String, identity: String, mode: String) -> URL {
        identityFolder(titleID: titleID, identity: identity)
            .appendingPathComponent("manifest-\(VXCacheLayout.safeComponent(identity))-\(VXCacheLayout.safeComponent(mode)).json")
    }

    public func textURL(titleID: String, identity: String, mode: String) -> URL {
        identityFolder(titleID: titleID, identity: identity)
            .appendingPathComponent("manifest-\(VXCacheLayout.safeComponent(identity))-\(VXCacheLayout.safeComponent(mode)).txt")
    }

    /// Build and save a manifest from a clean run's `early-pipelines.txt`.
    ///
    /// The caller owns the clean-run decision; a forced stop or OOM must pass `clean: false`.
    /// The function is deliberately read-only on the runtime cache.
    public func archive(earlyPipelines: URL,
                        titleID: String,
                        build: String,
                        identity: String,
                        mode: String,
                        sourceRunToken: String,
                        clean: Bool,
                        recordedAt: Date = Date(),
                        limit: Int = VXManifest.firstPassLimit) throws -> VXManifest? {
        guard clean else { return nil }
        guard let manifest = VXManifest(earlyPipelines: earlyPipelines, titleID: titleID, build: build,
                                        identity: identity, mode: mode,
                                        sourceRunToken: sourceRunToken, recordedAt: recordedAt,
                                        limit: limit, fileManager: fileManager) else {
            throw VXManifestError.cleanRunRequired
        }
        try save(manifest)
        return manifest
    }

    public func save(_ manifest: VXManifest) throws {
        guard manifest.version == VXManifest.schemaVersion else {
            throw VXManifestError.unsupportedVersion(manifest.version)
        }
        let folder = identityFolder(titleID: manifest.titleID, identity: manifest.identity)
        try fileManager.createDirectory(at: folder, withIntermediateDirectories: true)
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .secondsSince1970
        encoder.outputFormatting = [.sortedKeys, .prettyPrinted]
        let data = try encoder.encode(manifest)
        guard data.count <= Self.maximumSidecarBytes,
              manifest.text.utf8.count <= Self.maximumTextBytes else {
            throw VXManifestError.invalidKeys
        }
        // Write the selection first, then the fingerprinted JSON as the commit record. A crash
        // between the two leaves the old JSON in place and a newer text; load repairs the text
        // from the valid old JSON rather than accepting a mismatched selection.
        try Data(manifest.text.utf8).write(to: textURL(titleID: manifest.titleID,
                                                       identity: manifest.identity,
                                                       mode: manifest.mode), options: .atomic)
        try data.write(to: jsonURL(titleID: manifest.titleID, identity: manifest.identity,
                                   mode: manifest.mode), options: .atomic)
    }

    /// The validated manifest and whether its text sidecar had to be regenerated from the
    /// authoritative JSON after an interrupted save. `load` returns only the manifest.
    public struct Loaded: Equatable, Sendable {
        public let manifest: VXManifest
        public let repairedText: Bool
    }

    public func load(titleID: String, identity: String, mode: String) throws -> VXManifest? {
        try loadDetailed(titleID: titleID, identity: identity, mode: mode)?.manifest
    }

    public func loadDetailed(titleID: String, identity: String, mode: String) throws -> Loaded? {
        let url = jsonURL(titleID: titleID, identity: identity, mode: mode)
        guard fileManager.fileExists(atPath: url.path) else { return nil }
        guard let values = try? url.resourceValues(forKeys: [.fileSizeKey]),
              let size = values.fileSize, size <= Self.maximumSidecarBytes else {
            throw VXManifestError.invalidKeys
        }
        guard let data = try? Data(contentsOf: url) else {
            throw VXManifestError.invalidKeys
        }
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .secondsSince1970
        let manifest = try decoder.decode(VXManifest.self, from: data)
        guard manifest.version == VXManifest.schemaVersion else {
            throw VXManifestError.unsupportedVersion(manifest.version)
        }
        // The JSON is authoritative: its fingerprint covers the metadata and ordered keys. A
        // missing or mismatched text sidecar is repaired atomically, never used as a different
        // selection. The caller can see that recovery happened through `repairedText`.
        let text = textURL(titleID: titleID, identity: identity, mode: mode)
        let textBytes = (try? text.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? nil
        var repaired = false
        if let textBytes, textBytes <= Self.maximumTextBytes,
           let sidecar = try? Data(contentsOf: text),
           String(decoding: sidecar, as: UTF8.self) == manifest.text {
            return Loaded(manifest: manifest, repairedText: false)
        }
        do {
            try Data(manifest.text.utf8).write(to: text, options: .atomic)
            repaired = true
        } catch {
            throw VXManifestError.textMismatch
        }
        return Loaded(manifest: manifest, repairedText: repaired)
    }

    /// The newest valid manifest for an identity across modes. The panel uses this only for
    /// display; the warm action always reloads the exact mode from its own plan.
    public func loadLatest(titleID: String, identity: String) -> VXManifest? {
        all(titleID: titleID, identity: identity).first
    }

    public func remove(titleID: String, identity: String, mode: String) {
        try? fileManager.removeItem(at: jsonURL(titleID: titleID, identity: identity, mode: mode))
        try? fileManager.removeItem(at: textURL(titleID: titleID, identity: identity, mode: mode))
    }

    /// All valid manifests for an identity, newest first. A corrupt sidecar is skipped; it is
    /// never silently replaced by a different selection.
    public func all(titleID: String, identity: String) -> [VXManifest] {
        let folder = identityFolder(titleID: titleID, identity: identity)
        guard let entries = try? fileManager.contentsOfDirectory(at: folder,
                                                                 includingPropertiesForKeys: nil,
                                                                 options: [.skipsHiddenFiles]) else {
            return []
        }
        // Use the validated reader, so a stale text sidecar cannot appear in the panel as a
        // manifest that the warm would refuse.
        return entries.filter { $0.pathExtension == "json" }
            .compactMap { url -> VXManifest? in
                guard let mode = url.deletingPathExtension().lastPathComponent
                    .split(separator: "-", maxSplits: 2).last.map(String.init) else { return nil }
                return try? load(titleID: titleID, identity: identity, mode: mode)
            }
            .sorted { $0.recordedAt > $1.recordedAt }
    }
}

