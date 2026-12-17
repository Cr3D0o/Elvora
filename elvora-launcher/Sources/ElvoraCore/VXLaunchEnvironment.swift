import Foundation

/// The one place the launcher adds cache placement to a VORTEX child environment. The decision
/// and migration logic live in Rust; Swift keeps the thin entry points used by callers/tests.
public enum VXLaunchEnvironment {
    public static func apply(_ cache: VXCacheState, to environment: inout [String: String]) {
        environment["VICTORY_CACHE_DIR"] = cache.layout.windowsCachePath
    }

    /// Copies the pre-identity prefix wide-store lists into the identity cache (best effort).
    @discardableResult
    public static func migrateWideLists(prefix: URL,
                                        to cache: URL,
                                        fileManager: FileManager = .default) -> Int {
        guard let object = try? RustBackend.jsonCommand("vx-wide-lists-migrate",
                                                        payload: ["prefix": prefix.path, "cache": cache.path]),
              let dictionary = object as? [String: Any],
              let copied = (dictionary["copied"] as? NSNumber)?.intValue else { return 0 }
        return copied
    }

    /// Merges the prefix's early-pipeline history into the identity cache.
    @discardableResult
    public static func migratePipelineHistory(prefix: URL,
                                              to cache: URL,
                                              fileManager: FileManager = .default) -> Int {
        guard let object = try? RustBackend.jsonCommand("vx-pipeline-history-migrate",
                                                        payload: ["prefix": prefix.path, "cache": cache.path]),
              let dictionary = object as? [String: Any],
              let added = (dictionary["added"] as? NSNumber)?.intValue else { return 0 }
        return added
    }

    /// Number of wide-store list files in the identity cache.
    public static func wideListCount(in cache: URL, fileManager: FileManager = .default) -> Int {
        guard let object = try? RustBackend.jsonCommand("vx-wide-list-count",
                                                        payload: ["cache": cache.path]),
              let dictionary = object as? [String: Any],
              let count = (dictionary["count"] as? NSNumber)?.intValue else { return 0 }
        return count
    }

    /// `VICTORY_DATA_DIR` belongs to saves and profiles, never to the shader cache.
    public static func validate(_ cache: VXCacheState, environment: [String: String]) throws {
        do {
            _ = try RustBackend.jsonCommand("vx-environment-validate",
                                            payload: [
                                                "cacheWindowsPath": cache.layout.windowsCachePath,
                                                "cacheURL": cache.cacheURL.path,
                                                "environment": environment,
                                            ])
        } catch let failure as RustBackend.JSONCommandFailure {
            if failure.object["error"] as? String == "dataInsideCache" {
                throw VXLaunchEnvironmentError.dataInsideCache(failure.object["path"] as? String ?? "")
            }
            throw RustBackend.Failure("The Rust VORTEX backend could not validate the launch environment.")
        }
    }
}

public enum VXLaunchEnvironmentError: LocalizedError, Equatable, Sendable {
    case dataInsideCache(String)

    public var errorDescription: String? {
        switch self {
        case .dataInsideCache(let path):
            return "VICTORY_DATA_DIR is inside the VORTEX cache (\(path)); saves must stay outside it."
        }
    }
}
