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
    /// The driver boundary passed to the runtime as `VICTORY_DRIVER_ID`. It is separate from the
    /// cache directory digest so a report can name the driver even when the identity path is old.
    /// Under Wine, `Host::driver()` is zero; this is the actual D3DMetal/host identity.
    public let driverIdentity: String
    /// A SHA-256 of the canonical identity fields, as hexadecimal.
    public let digest: String

    /// The short display and quarantine suffix. The on-disk identity directory uses the full
    /// digest; this remains useful in a row or a quarantine folder name.
    public var short: String { String(digest.prefix(16)) }

    public static func make(titleID: String,
                            build: String? = nil,
                            game: URL,
                            runtime: URL,
                            runtimeHash verifiedRuntimeHash: String? = nil,
                            host: String,
                            d3dMetalVersion: String? = nil,
                            profile: URL,
                            executableName: String = "victory.exe") throws -> VXCacheIdentity {
        let game = game.resolvingSymlinksInPath().standardizedFileURL
        let runtime = runtime.resolvingSymlinksInPath().standardizedFileURL
        let profile = profile.resolvingSymlinksInPath().standardizedFileURL
        let read: RustBackend.CacheIdentityRead
        do {
            read = try RustBackend.cacheIdentity(titleID: titleID,
                                                 build: build,
                                                 game: game,
                                                 runtime: runtime,
                                                 verifiedRuntimeHash: verifiedRuntimeHash,
                                                 host: host,
                                                 d3dMetalVersion: d3dMetalVersion,
                                                 profile: profile,
                                                 executableName: executableName)
        } catch let failure as RustBackend.CacheIdentityFailure {
            switch failure {
            case .missingTitle:
                throw VXCacheIdentityError.missingTitle
            case .unreadable(let path):
                throw VXCacheIdentityError.unreadable(path)
            case .notAFile(let path):
                throw VXCacheIdentityError.notAFile(path)
            }
        }
        return VXCacheIdentity(titleID: read.titleID,
                               build: read.build,
                               gameBytes: read.gameBytes,
                               gameHash: read.gameHash,
                               runtimeHash: read.runtimeHash,
                               host: read.host,
                               d3dMetalVersion: read.d3dMetalVersion,
                               profileHash: read.profileHash,
                               executableName: read.executableName,
                               driverIdentity: read.driverIdentity,
                               digest: read.digest)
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
    /// or the shared driver cache, and return nil when there is nothing to move. The Rust cache
    /// module resolves every path in the chain, so a symlinked root cannot redirect the move
    /// outside Elvora's cache.
    public func quarantine(reason: String = "user",
                           now: Date = Date()) throws -> URL? {
        try RustBackend.cacheQuarantine(home: home,
                                        titleID: safeTitleID,
                                        identity: identity.digest,
                                        short: identity.short,
                                        reason: Self.safeComponent(reason),
                                        now: now)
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
                                                executableName: executableName)
        return VXCacheState(identity: identity,
                            layout: VXCacheLayout(home: home, titleID: title, identity: identity,
                                                  driverCacheURL: driverCacheURL))
    }
}
