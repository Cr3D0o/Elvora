import CryptoKit
import Darwin
import Foundation

/// A readable failure while deriving the cache identity. The launcher only hashes the title
/// executable, the runtime executable and the selected profile file; it never reads game packages.
public enum VXCacheIdentityError: LocalizedError, Equatable, Sendable {
    case missingTitle
    case unreadable(String)
    case notAFile(String)

    public var errorDescription: String? {
        switch self {
        case .missingTitle:
            return "The title has no identifier for a VORTEX cache."
        case .unreadable(let path):
            return "The VORTEX cache identity cannot read \(path)."
        case .notAFile(let path):
            return "The VORTEX cache identity expects a regular file at \(path)."
        }
    }
}

/// What a VORTEX cache is keyed by. The digest is the path component; the individual fields are kept
/// so the panel can explain why a cache is cold after a runtime, profile or host change.
public struct VXCacheIdentity: Equatable, Sendable {
    public let titleID: String
    public let build: String
    public let gameBytes: Int64
    public let gameHash: String
    public let runtimeHash: String
    public let host: String
    public let d3dMetalVersion: String
    public let profileHash: String
    public let executableName: String
    /// A SHA-256 of the canonical identity fields, as hexadecimal.
    public let digest: String

    /// The short display and quarantine suffix. The on-disk identity directory uses the full
    /// digest; this remains useful in a row or a quarantine folder name.
    public var short: String { String(digest.prefix(16)) }

    /// The driver boundary passed to the runtime as `VICTORY_DRIVER_ID`. It is separate from the
    /// cache directory digest so a report can name the driver even when the identity path is old.
    /// Under Wine, `Host::driver()` is zero; this is the actual D3DMetal/host identity.
    public var driverIdentity: String {
        let canonical = [host, d3dMetalVersion, executableName].joined(separator: "\u{0}")
        return SHA256.hash(data: Data(canonical.utf8))
            .map { String(format: "%02x", $0) }
            .joined()
    }

    public static func make(titleID: String,
                            build: String? = nil,
                            game: URL,
                            runtime: URL,
                            runtimeHash verifiedRuntimeHash: String? = nil,
                            host: String,
                            d3dMetalVersion: String? = nil,
                            profile: URL,
                            executableName: String = "victory.exe",
                            fileManager: FileManager = .default) throws -> VXCacheIdentity {
        let title = titleID.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !title.isEmpty else { throw VXCacheIdentityError.missingTitle }

        let game = game.resolvingSymlinksInPath().standardizedFileURL
        let runtime = runtime.resolvingSymlinksInPath().standardizedFileURL
        let profile = profile.resolvingSymlinksInPath().standardizedFileURL
        let gameValues = try values(of: game, fileManager: fileManager)
        // A launch that already verified the runtime build record can use the manifest's
        // SHA-256 here. Re-hashing the same 100 MB executable on every readiness refresh is
        // redundant. The runtime path still has to name a readable regular file, and the
        // fallback still covers callers that only have a path.
        let runtimeHash: String
        if let verified = VXSHA256.normalized(verifiedRuntimeHash) {
            try validateRegularFile(runtime, fileManager: fileManager)
            runtimeHash = verified
        } else {
            runtimeHash = try hash(of: runtime, fileManager: fileManager)
        }
        let profileHash = try hash(of: profile, fileManager: fileManager)
        let build = build?.trimmingCharacters(in: .whitespacesAndNewlines).nilIfEmpty ?? "unknown"
        let d3dMetalVersion = d3dMetalVersion?.trimmingCharacters(in: .whitespacesAndNewlines).nilIfEmpty ?? "unknown"
        let host = host.trimmingCharacters(in: .whitespacesAndNewlines).nilIfEmpty ?? "unknown"
        let executableName = executableName.trimmingCharacters(in: .whitespacesAndNewlines).nilIfEmpty ?? "victory.exe"

        let canonical = [
            title,
            build,
            String(gameValues.bytes),
            gameValues.hash,
            runtimeHash,
            host,
            d3dMetalVersion,
            profileHash,
            executableName,
        ].joined(separator: "\u{0}")
        let digest = SHA256.hash(data: Data(canonical.utf8))
            .map { String(format: "%02x", $0) }
            .joined()

        return VXCacheIdentity(titleID: title,
                               build: build,
                               gameBytes: gameValues.bytes,
                               gameHash: gameValues.hash,
                               runtimeHash: runtimeHash,
                               host: host,
                               d3dMetalVersion: d3dMetalVersion,
                               profileHash: profileHash,
                               executableName: executableName,
                               digest: digest)
    }

    private static func values(of url: URL, fileManager: FileManager) throws -> (bytes: Int64, hash: String) {
        let values = try validateRegularFile(url, fileManager: fileManager)
        return (Int64(values.fileSize ?? 0), try hash(of: url, fileManager: fileManager))
    }

    private static func validateRegularFile(_ url: URL, fileManager: FileManager) throws -> URLResourceValues {
        guard fileManager.isReadableFile(atPath: url.path) else {
            throw VXCacheIdentityError.unreadable(url.path)
        }
        guard let values = try? url.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey]),
              values.isRegularFile == true else {
            throw VXCacheIdentityError.notAFile(url.path)
        }
        return values
    }

    /// Streams the file so a multi-gigabyte executable never becomes one allocation. Only the
    /// title executable, runtime executable and profile file reach this path.
    static func hash(of url: URL, fileManager: FileManager, chunkSize: Int = 1 << 20) throws -> String {
        guard fileManager.isReadableFile(atPath: url.path) else {
            throw VXCacheIdentityError.unreadable(url.path)
        }
        guard let handle = try? FileHandle(forReadingFrom: url) else {
            throw VXCacheIdentityError.unreadable(url.path)
        }
        defer { try? handle.close() }
        var hasher = SHA256()
        while true {
            let data = try handle.read(upToCount: chunkSize) ?? Data()
            if data.isEmpty { break }
            hasher.update(data: data)
        }
        return hasher.finalize().map { String(format: "%02x", $0) }.joined()
    }
}

/// The one SHA-256 normalization shared by the runtime record and cache identity. Only a
/// complete hexadecimal digest is accepted; malformed values must fall back to reading data.
enum VXSHA256 {
    static func normalized(_ value: String?) -> String? {
        guard let value = value?.trimmingCharacters(in: .whitespacesAndNewlines),
              value.count == 64 else { return nil }
        let hex = CharacterSet(charactersIn: "0123456789abcdefABCDEF")
        guard value.unicodeScalars.allSatisfy({ hex.contains($0) }) else { return nil }
        return value.lowercased()
    }
}

/// The app-owned location for one identity. Nothing here creates a directory by itself: the
/// runtime creates its cache when it runs, and quarantine is the only move.
public struct VXCacheLayout: Equatable, Sendable {
    public let home: URL
    public let titleID: String
    public let identity: VXCacheIdentity
    /// The shared D3DMetal cache location. Production leaves it nil so the report uses
    /// `DARWIN_USER_CACHE_DIR`; tests and a caller with an explicit location can override it.
    public let driverCacheURL: URL

    public init(home: URL, titleID: String, identity: VXCacheIdentity,
                driverCacheURL: URL? = nil) {
        self.home = home
        self.titleID = titleID
        self.identity = identity
        self.driverCacheURL = driverCacheURL ?? Self.defaultDriverCacheURL(identity: identity)
    }

    public var safeTitleID: String { Self.safeComponent(titleID) }
    public var titleRoot: URL {
        home.appendingPathComponent("Library/Caches/Elvora/Victory", isDirectory: true)
            .appendingPathComponent(safeTitleID, isDirectory: true)
    }
    public var identityRoot: URL { titleRoot.appendingPathComponent(identity.digest, isDirectory: true) }
    public var cacheURL: URL { identityRoot.appendingPathComponent("cache", isDirectory: true) }
    public var quarantineRoot: URL { titleRoot.appendingPathComponent("quarantine", isDirectory: true) }
    public var windowsCachePath: String {
        "Z:" + cacheURL.standardizedFileURL.path.replacingOccurrences(of: "/", with: "\\")
    }

    /// The shared D3DMetal cache is keyed by executable name, not by this identity. It is read
    /// only for reporting; quarantine never moves it.
    private static func defaultDriverCacheURL(identity: VXCacheIdentity) -> URL {
        darwinUserCacheDirectory()
            .appendingPathComponent("d3dm", isDirectory: true)
            .appendingPathComponent(identity.executableName, isDirectory: true)
    }

    /// Move this identity's app-owned directory aside. Never delete, never touch the Wine prefix
    /// or the shared driver cache, and return nil when there is nothing to move. Every path in the
    /// chain is canonicalized, so a symlinked title root or quarantine parent cannot redirect the
    /// move outside Elvora's cache.
    public func quarantine(reason: String = "user",
                           now: Date = Date(),
                           fileManager: FileManager = .default) throws -> URL? {
        let cacheRoot = home.appendingPathComponent("Library/Caches/Elvora/Victory", isDirectory: true)
            .standardizedFileURL
        let titleRoot = self.titleRoot.standardizedFileURL
        let source = identityRoot.standardizedFileURL
        guard !Self.isSymbolicLink(cacheRoot, fileManager: fileManager),
              !Self.isSymbolicLink(titleRoot, fileManager: fileManager) else {
            throw VXCacheQuarantineError.symbolicLink
        }
        guard fileManager.fileExists(atPath: source.path) else { return nil }
        guard !Self.isSymbolicLink(source, fileManager: fileManager) else {
            throw VXCacheQuarantineError.symbolicLink
        }
        let cacheRootResolved = Self.canonical(cacheRoot, fileManager: fileManager)
        let titleRootResolved = Self.canonical(titleRoot, fileManager: fileManager)
        let sourceResolved = Self.canonical(source, fileManager: fileManager)
        guard Self.isContained(titleRootResolved, in: cacheRootResolved),
              Self.isContained(sourceResolved, in: titleRootResolved) else {
            throw VXCacheQuarantineError.outsideCacheRoot
        }

        let quarantine = quarantineRoot.standardizedFileURL
        if fileManager.fileExists(atPath: quarantine.path),
           Self.isSymbolicLink(quarantine, fileManager: fileManager) {
            throw VXCacheQuarantineError.symbolicLink
        }
        let quarantineResolved = Self.canonical(quarantine, fileManager: fileManager)
        guard Self.isContained(quarantineResolved, in: titleRootResolved) else {
            throw VXCacheQuarantineError.outsideCacheRoot
        }

        let stamp = Self.timestamp(now)
        let reason = Self.safeComponent(reason)
        let name = "\(stamp)-\(reason)-\(identity.short)"
        try fileManager.createDirectory(at: quarantine, withIntermediateDirectories: true)

        var destination = quarantine.appendingPathComponent(name, isDirectory: true)
        var suffix = 2
        while fileManager.fileExists(atPath: destination.path) {
            destination = quarantine.appendingPathComponent("\(name)-\(suffix)", isDirectory: true)
            suffix += 1
        }
        guard Self.isContained(Self.canonical(destination, fileManager: fileManager), in: cacheRootResolved) else {
            throw VXCacheQuarantineError.outsideCacheRoot
        }
        try fileManager.moveItem(at: source, to: destination)
        return destination
    }

    /// Resolve every existing symlink in the path, then append the parts that do not exist yet.
    /// Foundation leaves a missing trailing component unresolved, which would mix a lexical
    /// quarantine path with a resolved title root.
    private static func canonical(_ url: URL, fileManager: FileManager) -> URL {
        var missing: [String] = []
        var existing = url.standardizedFileURL
        while !fileManager.fileExists(atPath: existing.path) {
            let parent = existing.deletingLastPathComponent()
            if parent.path == existing.path { break }
            missing.append(existing.lastPathComponent)
            existing = parent
        }
        var resolved = existing.resolvingSymlinksInPath().standardizedFileURL
        for component in missing.reversed() {
            resolved.appendPathComponent(component, isDirectory: false)
        }
        return resolved.standardizedFileURL
    }

    private static func isContained(_ url: URL, in root: URL) -> Bool {
        let rootPath = root.standardizedFileURL.path
        let path = url.standardizedFileURL.path
        return path == rootPath || path.hasPrefix(rootPath + "/")
    }

    private static func isSymbolicLink(_ url: URL, fileManager: FileManager) -> Bool {
        guard fileManager.fileExists(atPath: url.path),
              let values = try? url.resourceValues(forKeys: [.isSymbolicLinkKey]) else { return false }
        return values.isSymbolicLink == true
    }

    public static func safeComponent(_ raw: String) -> String {
        let allowed = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "._-"))
        let mapped = raw.unicodeScalars.map { allowed.contains($0) ? Character(String($0)) : "-" }
        let trimmed = String(mapped).trimmingCharacters(in: CharacterSet(charactersIn: ".-"))
        return trimmed.isEmpty ? "unknown" : String(trimmed.prefix(64))
    }

    public static func darwinUserCacheDirectory(fileManager: FileManager = .default) -> URL {
        let size = confstr(_CS_DARWIN_USER_CACHE_DIR, nil, 0)
        if size > 0 {
            var buffer = [CChar](repeating: 0, count: size)
            if confstr(_CS_DARWIN_USER_CACHE_DIR, &buffer, size) > 0 {
                let path = String(cString: buffer)
                if !path.isEmpty { return URL(fileURLWithPath: path, isDirectory: true) }
            }
        }
        return fileManager.urls(for: .cachesDirectory, in: .userDomainMask).first
            ?? fileManager.homeDirectoryForCurrentUser.appendingPathComponent("Library/Caches", isDirectory: true)
    }

    private static func timestamp(_ date: Date) -> String {
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.timeZone = TimeZone(secondsFromGMT: 0)
        formatter.dateFormat = "yyyyMMdd-HHmmss"
        return formatter.string(from: date)
    }
}

public enum VXCacheQuarantineError: LocalizedError, Equatable, Sendable {
    case outsideCacheRoot
    case symbolicLink

    public var errorDescription: String? {
        switch self {
        case .outsideCacheRoot:
            return "The VORTEX cache path is outside Elvora's cache root."
        case .symbolicLink:
            return "The VORTEX cache path is a symbolic link; it was not moved."
        }
    }
}

/// The one owner of a VORTEX cache identity and its placement, carried by `VXPlay.Plan` and the
/// panel. It is computed from the original game executable, so a nested symlink stage shares the
/// source's identity. `prepareFingerprint` is the digest this prepare uses; a caller can compare
/// it with a later state's digest to detect a changed runtime, profile, host or title.
public struct VXCacheState: Equatable, Sendable {
    public let identity: VXCacheIdentity
    public let layout: VXCacheLayout

    public init(identity: VXCacheIdentity, layout: VXCacheLayout) {
        self.identity = identity
        self.layout = layout
    }

    public var cacheURL: URL { layout.cacheURL }
    public var windowsCachePath: String { layout.windowsCachePath }
    public var prepareFingerprint: String { identity.digest }

    public static func make(titleID: String?,
                            build: String?,
                            source: URL,
                            runtime: URL,
                            runtimeHash: String? = nil,
                            host: String,
                            d3dMetalVersion: String?,
                            profile: URL,
                            executableName: String = "victory.exe",
                            home: URL,
                            fileManager: FileManager = .default,
                            driverCacheURL: URL? = nil) throws -> VXCacheState {
        let resolvedSource = source.resolvingSymlinksInPath().standardizedFileURL
        let requested = titleID?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let fallback = resolvedSource.deletingLastPathComponent().lastPathComponent
        let title = requested.isEmpty ? (fallback.isEmpty ? "unknown" : fallback) : requested
        let identity = try VXCacheIdentity.make(titleID: title,
                                                build: build,
                                                game: resolvedSource,
                                                runtime: runtime,
                                                runtimeHash: runtimeHash,
                                                host: host,
                                                d3dMetalVersion: d3dMetalVersion,
                                                profile: profile,
                                                executableName: executableName,
                                                fileManager: fileManager)
        return VXCacheState(identity: identity,
                            layout: VXCacheLayout(home: home, titleID: title, identity: identity,
                                                  driverCacheURL: driverCacheURL))
    }
}


private extension String {
    var nilIfEmpty: String? { isEmpty ? nil : self }
}
