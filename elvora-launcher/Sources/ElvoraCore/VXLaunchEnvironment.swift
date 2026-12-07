import Foundation

/// The one place the launcher adds cache placement to a VX child environment. `VICTORY_DATA_DIR`
/// is deliberately never set here: title saves stay in the Wine prefix and outside the cache, as
/// the runtime requires. A caller that already set `VICTORY_DATA_DIR` keeps that value.
public enum VXLaunchEnvironment {
    public static func apply(_ cache: VXCacheState, to environment: inout [String: String]) {
        environment["VICTORY_CACHE_DIR"] = cache.layout.windowsCachePath
    }

    /// `VICTORY_DATA_DIR` belongs to saves and profiles, never to the shader cache. A caller may
    /// supply it, but a path inside this identity's cache is refused before any process starts.
    public static func validate(_ cache: VXCacheState, environment: [String: String]) throws {
        guard let raw = environment["VICTORY_DATA_DIR"]?.trimmingCharacters(in: .whitespacesAndNewlines),
              !raw.isEmpty else { return }
        let windows = raw.replacingOccurrences(of: "\\", with: "/").lowercased()
        let cacheWindows = cache.layout.windowsCachePath.replacingOccurrences(of: "\\", with: "/").lowercased()
        if windows == cacheWindows || windows.hasPrefix(cacheWindows + "/") {
            throw VXLaunchEnvironmentError.dataInsideCache(raw)
        }
        let data = raw.hasPrefix("Z:") ? String(raw.dropFirst(2)) : raw
        let dataURL = URL(fileURLWithPath: data).standardizedFileURL
        let cacheURL = cache.cacheURL.standardizedFileURL
        let dataPath = dataURL.resolvingSymlinksInPath().standardizedFileURL.path
        let cachePath = cacheURL.resolvingSymlinksInPath().standardizedFileURL.path
        if dataPath == cachePath || dataPath.hasPrefix(cachePath + "/") {
            throw VXLaunchEnvironmentError.dataInsideCache(raw)
        }
    }
}

public enum VXLaunchEnvironmentError: LocalizedError, Equatable, Sendable {
    case dataInsideCache(String)

    public var errorDescription: String? {
        switch self {
        case .dataInsideCache(let path):
            return "VICTORY_DATA_DIR is inside the VX cache (\(path)); saves must stay outside it."
        }
    }
}
