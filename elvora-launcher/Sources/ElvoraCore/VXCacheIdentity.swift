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
    /// The driver boundary passed to the runtime as `VICTORY_DRIVER_ID`.
    public let driverIdentity: String
    /// A SHA-256 of the canonical identity fields, as hexadecimal.
    public let digest: String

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

    func encodedObject() -> [String: Any] {
        [
            "titleID": titleID,
            "build": build,
            "gameBytes": NSNumber(value: gameBytes),
            "gameHash": gameHash,
            "runtimeHash": runtimeHash,
            "host": host,
            "d3dMetalVersion": d3dMetalVersion,
            "profileHash": profileHash,
            "executableName": executableName,
            "driverIdentity": driverIdentity,
            "digest": digest,
        ]
    }

    static func decode(_ object: Any?) -> VXCacheIdentity? {
        guard let dictionary = object as? [String: Any],
              let titleID = dictionary["titleID"] as? String,
              let build = dictionary["build"] as? String,
              let gameBytes = (dictionary["gameBytes"] as? NSNumber)?.int64Value,
              let gameHash = dictionary["gameHash"] as? String,
              let runtimeHash = dictionary["runtimeHash"] as? String,
              let host = dictionary["host"] as? String,
              let d3dMetalVersion = dictionary["d3dMetalVersion"] as? String,
              let profileHash = dictionary["profileHash"] as? String,
              let executableName = dictionary["executableName"] as? String,
              let driverIdentity = dictionary["driverIdentity"] as? String,
              let digest = dictionary["digest"] as? String else { return nil }
        return VXCacheIdentity(titleID: titleID, build: build, gameBytes: gameBytes,
                               gameHash: gameHash, runtimeHash: runtimeHash, host: host,
                               d3dMetalVersion: d3dMetalVersion, profileHash: profileHash,
                               executableName: executableName, driverIdentity: driverIdentity,
                               digest: digest)
    }
}

/// The one SHA-256 normalization shared by the runtime record and cache identity.
enum VXSHA256 {
    static func normalized(_ value: String?) -> String? {
        guard let value = value?.trimmingCharacters(in: .whitespacesAndNewlines),
              value.count == 64 else { return nil }
        let hex = CharacterSet(charactersIn: "0123456789abcdefABCDEF")
        guard value.unicodeScalars.allSatisfy({ hex.contains($0) }) else { return nil }
        return value.lowercased()
    }
}

/// The app-owned location for one identity. Rust computes every path; Swift keeps the returned
/// layout for the UI and for existing callers. If the Rust command fails, Swift uses a safe,
/// conservative copy of the same layout instead of stopping the app.
public struct VXCacheLayout: Equatable, Sendable {
    public let home: URL
    public let titleID: String
    public let identity: VXCacheIdentity
    /// The shared D3DMetal cache location.
    public let driverCacheURL: URL
    public let safeTitleID: String
    public let titleRoot: URL
    public let identityRoot: URL
    public let cacheURL: URL
    public let quarantineRoot: URL
    public let windowsCachePath: String

    public init(home: URL, titleID: String, identity: VXCacheIdentity,
                driverCacheURL: URL? = nil) {
        let payload: [String: Any] = [
            "home": home.path,
            "titleID": titleID,
            "identity": identity.encodedObject(),
            "driverCacheURL": driverCacheURL?.path ?? NSNull(),
        ]
        self = Self.resolvedLayout(home: home, titleID: titleID, identity: identity,
                                   driverCacheURL: driverCacheURL) {
            try? RustBackend.jsonCommand("vx-cache-layout", payload: payload)
        }
    }

    static func resolvedLayout(home: URL, titleID: String, identity: VXCacheIdentity,
                               driverCacheURL: URL?,
                               command: () -> Any?) -> VXCacheLayout {
        if let raw = command(),
           let object = raw as? [String: Any],
           let layout = Self(layoutObject: object, identity: identity) {
            return layout
        }
        return Self.fallbackLayout(home: home, titleID: titleID, identity: identity,
                                   driverCacheURL: driverCacheURL)
    }

    /// Builds the app-owned layout without the Rust backend. Every component is derived from the
    /// caller's home and safe path components, so a backend failure cannot redirect cache paths
    /// outside Elvora's cache root. The shared driver cache stays outside this identity's root.
    static func fallbackLayout(home: URL, titleID: String, identity: VXCacheIdentity,
                               driverCacheURL: URL? = nil) -> VXCacheLayout {
        let homeURL = URL(fileURLWithPath: home.path, isDirectory: true).standardizedFileURL
        let safeTitleID = Self.safeComponent(titleID)
        let titleRoot = homeURL
            .appendingPathComponent("Library/Caches/Elvora/Victory", isDirectory: true)
            .appendingPathComponent(safeTitleID, isDirectory: true)
        let identityRoot = titleRoot
            .appendingPathComponent(Self.pathSafeComponent(identity.digest), isDirectory: true)
        let cacheURL = identityRoot.appendingPathComponent("cache", isDirectory: true)
        let quarantineRoot = titleRoot.appendingPathComponent("quarantine", isDirectory: true)
        let windowsCachePath = "Z:" + cacheURL.path.replacingOccurrences(of: "/", with: "\\")
        let driverCache: URL
        if let driverCacheURL, !driverCacheURL.path.isEmpty {
            driverCache = URL(fileURLWithPath: driverCacheURL.path, isDirectory: true)
                .standardizedFileURL
        } else {
            let cacheDirectory = Self.darwinUserCacheDirectory(fallbackHome: homeURL)
            driverCache = cacheDirectory
                .appendingPathComponent("d3dm", isDirectory: true)
                .appendingPathComponent(Self.pathSafeComponent(identity.executableName), isDirectory: true)
        }
        return VXCacheLayout(home: homeURL, titleID: titleID, identity: identity,
                             driverCacheURL: driverCache,
                             safeTitleID: safeTitleID,
                             titleRoot: titleRoot,
                             identityRoot: identityRoot,
                             cacheURL: cacheURL,
                             quarantineRoot: quarantineRoot,
                             windowsCachePath: windowsCachePath)
    }

    private static func darwinUserCacheDirectory(fallbackHome: URL,
                                                 fileManager: FileManager = .default) -> URL {
        let size = confstr(_CS_DARWIN_USER_CACHE_DIR, nil, 0)
        if size > 0 {
            var buffer = [CChar](repeating: 0, count: size)
            if confstr(_CS_DARWIN_USER_CACHE_DIR, &buffer, size) > 0 {
                let path = String(cString: buffer)
                if !path.isEmpty { return URL(fileURLWithPath: path, isDirectory: true) }
            }
        }
        return fileManager.urls(for: .cachesDirectory, in: .userDomainMask).first
            ?? fallbackHome.appendingPathComponent("Library/Caches", isDirectory: true)
    }

    private init(home: URL, titleID: String, identity: VXCacheIdentity, driverCacheURL: URL,
                 safeTitleID: String, titleRoot: URL, identityRoot: URL, cacheURL: URL,
                 quarantineRoot: URL, windowsCachePath: String) {
        self.home = home
        self.titleID = titleID
        self.identity = identity
        self.driverCacheURL = driverCacheURL
        self.safeTitleID = safeTitleID
        self.titleRoot = titleRoot
        self.identityRoot = identityRoot
        self.cacheURL = cacheURL
        self.quarantineRoot = quarantineRoot
        self.windowsCachePath = windowsCachePath
    }

    init?(layoutObject object: [String: Any], identity: VXCacheIdentity) {
        guard let home = object["home"] as? String,
              let titleID = object["titleID"] as? String,
              let safeTitleID = object["safeTitleID"] as? String,
              let titleRoot = object["titleRoot"] as? String,
              let identityRoot = object["identityRoot"] as? String,
              let cacheURL = object["cacheURL"] as? String,
              let quarantineRoot = object["quarantineRoot"] as? String,
              let driverCacheURL = object["driverCacheURL"] as? String,
              let windowsCachePath = object["windowsCachePath"] as? String else { return nil }
        self.init(home: URL(fileURLWithPath: home, isDirectory: true),
                  titleID: titleID, identity: identity,
                  driverCacheURL: URL(fileURLWithPath: driverCacheURL, isDirectory: true),
                  safeTitleID: safeTitleID,
                  titleRoot: URL(fileURLWithPath: titleRoot, isDirectory: true),
                  identityRoot: URL(fileURLWithPath: identityRoot, isDirectory: true),
                  cacheURL: URL(fileURLWithPath: cacheURL, isDirectory: true),
                  quarantineRoot: URL(fileURLWithPath: quarantineRoot, isDirectory: true),
                  windowsCachePath: windowsCachePath)
    }

    func encodedObject() -> [String: Any] {
        [
            "home": home.path,
            "titleID": titleID,
            "safeTitleID": safeTitleID,
            "titleRoot": titleRoot.path,
            "identityRoot": identityRoot.path,
            "cacheURL": cacheURL.path,
            "quarantineRoot": quarantineRoot.path,
            "driverCacheURL": driverCacheURL.path,
            "windowsCachePath": windowsCachePath,
        ]
    }

    /// Move this identity's app-owned directory aside. Rust owns the move and path-safety checks.
    public func quarantine(reason: String = "user",
                           now: Date = Date()) throws -> URL? {
        try RustBackend.cacheQuarantine(home: home,
                                        titleID: safeTitleID,
                                        identity: Self.pathSafeComponent(identity.digest),
                                        short: Self.safeComponent(identity.short),
                                        reason: reason,
                                        now: now)
    }

    /// A valid single path segment, matching Rust's `safe_path_segment`. Keeps executable names
    /// with spaces or non-ASCII characters unchanged while rejecting traversal components.
    private static func isSafePathSegment(_ value: String) -> Bool {
        !value.isEmpty && value != "." && value != ".."
            && !value.contains("/") && !value.contains("\\") && !value.contains("\0")
    }

    static func pathSafeComponent(_ raw: String) -> String {
        isSafePathSegment(raw) ? raw : safeComponent(raw)
    }

    /// Path-component helper used to name manifest-store sidecars. VORTEX layout paths come
    /// from the Rust backend.
    public static func safeComponent(_ raw: String) -> String {
        let allowed = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "._-"))
        let mapped = raw.unicodeScalars.map { allowed.contains($0) ? Character(String($0)) : "-" }
        let trimmed = String(mapped).trimmingCharacters(in: CharacterSet(charactersIn: ".-"))
        return trimmed.isEmpty ? "unknown" : String(trimmed.prefix(64))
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

/// The one owner of a VORTEX cache identity and its placement, carried by `VXPlay.Plan`.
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
        let payload: [String: Any] = [
            "titleID": titleID ?? NSNull(),
            "build": build ?? NSNull(),
            "source": source.path,
            "runtime": runtime.path,
            "runtimeHash": runtimeHash ?? NSNull(),
            "host": host,
            "d3dMetalVersion": d3dMetalVersion ?? NSNull(),
            "profile": profile.path,
            "executableName": executableName,
            "home": home.path,
            "driverCacheURL": driverCacheURL?.path ?? NSNull(),
        ]
        let object: Any
        do {
            object = try RustBackend.jsonCommand("vx-cache-state", payload: payload)
        } catch let failure as RustBackend.JSONCommandFailure {
            let path = failure.object["path"] as? String ?? ""
            switch failure.object["error"] as? String {
            case "missingTitle":
                throw VXCacheIdentityError.missingTitle
            case "unreadable":
                throw VXCacheIdentityError.unreadable(path)
            case "notAFile":
                throw VXCacheIdentityError.notAFile(path)
            default:
                throw RustBackend.Failure("The Rust VORTEX backend could not build the cache state.")
            }
        }
        guard let state = Self.decode(object) else {
            throw RustBackend.Failure("The Rust VORTEX backend returned an invalid cache state.")
        }
        return state
    }

    static func decode(_ object: Any?) -> VXCacheState? {
        guard let dictionary = object as? [String: Any],
              let identity = VXCacheIdentity.decode(dictionary["identity"]),
              let layoutObject = dictionary["layout"] as? [String: Any],
              let layout = VXCacheLayout(layoutObject: layoutObject, identity: identity) else {
            return nil
        }
        return VXCacheState(identity: identity, layout: layout)
    }

    static func encodedObject(_ state: VXCacheState) -> [String: Any] {
        ["identity": state.identity.encodedObject(), "layout": state.layout.encodedObject()]
    }
}
