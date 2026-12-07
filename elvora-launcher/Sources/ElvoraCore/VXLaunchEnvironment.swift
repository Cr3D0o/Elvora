import Foundation

/// The one place the launcher adds cache placement to a VORTEX child environment. `VICTORY_DATA_DIR`
/// is deliberately never set here: title saves stay in the Wine prefix and outside the cache, as
/// the runtime requires. A caller that already set `VICTORY_DATA_DIR` keeps that value.
public enum VXLaunchEnvironment {
    public static func apply(_ cache: VXCacheState, to environment: inout [String: String]) {
        environment["VICTORY_CACHE_DIR"] = cache.layout.windowsCachePath
    }

    /// Whether the selected set turns on VIctory's fault tracking. The launcher passes the set
    /// name to the runtime, so the switch is not in the child environment yet; read the same file
    /// the runtime will read. An explicit environment value wins over the set, as it does in
    /// `victory.sh`.
    public static func faultTrackingEnabled(profile: URL,
                                            environment: [String: String],
                                            fileManager: FileManager = .default) -> Bool {
        if let raw = environment["VICTORY_FAULT_TRACKING"]?.trimmingCharacters(in: .whitespacesAndNewlines) {
            return raw == "1"
        }
        guard let text = try? String(contentsOf: profile, encoding: .utf8) else { return false }
        for line in text.split(separator: "\n", omittingEmptySubsequences: false) {
            let value = line.trimmingCharacters(in: .whitespacesAndNewlines)
            if value.hasPrefix("VICTORY_FAULT_TRACKING=") {
                return value.dropFirst("VICTORY_FAULT_TRACKING=".count) == "1"
            }
        }
        return false
    }

    /// Fault tracking needs a wide-store list for every mapped title image. The runtime reads
    /// those from `<cache>/wide`; its own launch script deliberately skips making them when
    /// `VICTORY_CACHE_DIR` is set. A pre-identity Wine prefix normally already holds the lists for
    /// this title, so copy them into the new identity without removing or changing the source.
    @discardableResult
    public static func migrateWideLists(prefix: URL,
                                        to cache: URL,
                                        fileManager: FileManager = .default) -> Int {
        let users = prefix.appendingPathComponent("drive_c/users", isDirectory: true)
        guard let accounts = try? fileManager.contentsOfDirectory(at: users,
                                                                  includingPropertiesForKeys: nil,
                                                                  options: [.skipsHiddenFiles]) else {
            return 0
        }
        var copied = 0
        for account in accounts {
            let source = account.appendingPathComponent("AppData/Local/victory/cache/wide", isDirectory: true)
            guard let files = try? fileManager.contentsOfDirectory(at: source,
                                                                   includingPropertiesForKeys: [.isRegularFileKey],
                                                                   options: [.skipsHiddenFiles]) else { continue }
            for file in files where file.pathExtension == "txt" {
                guard (try? file.resourceValues(forKeys: [.isRegularFileKey]).isRegularFile) == true else { continue }
                let destination = cache.appendingPathComponent("wide", isDirectory: true)
                    .appendingPathComponent(file.lastPathComponent)
                guard !fileManager.fileExists(atPath: destination.path) else { continue }
                do {
                    try fileManager.createDirectory(at: destination.deletingLastPathComponent(),
                                                    withIntermediateDirectories: true)
                    try fileManager.copyItem(at: file, to: destination)
                    copied += 1
                } catch {
                    // A cache copy is best effort. If no list arrives, the plan leaves
                    // `VICTORY_CACHE_DIR` unset and the runtime seeds the prefix instead.
                    continue
                }
            }
        }
        return copied
    }

    /// The Wine prefix also holds the runtime's early-pipeline history from runs made before the
    /// identity cache existed. It is the title's actual selection, not an arbitrary key set: copy
    /// it into the identity cache without removing or changing the prefix. Keys already in the
    /// destination stay first; the prefix's older keys are appended and duplicates removed.
    /// Returns the number of keys added.
    @discardableResult
    public static func migratePipelineHistory(prefix: URL,
                                              to cache: URL,
                                              fileManager: FileManager = .default) -> Int {
        let users = prefix.appendingPathComponent("drive_c/users", isDirectory: true)
        guard let accounts = try? fileManager.contentsOfDirectory(at: users,
                                                                  includingPropertiesForKeys: nil,
                                                                  options: [.skipsHiddenFiles]) else {
            return 0
        }
        let sources = accounts.map {
            $0.appendingPathComponent("AppData/Local/victory/cache/pipelines/early-pipelines.txt")
        }.filter { fileManager.fileExists(atPath: $0.path) }
        guard let source = sources.max(by: {
            let left = (try? $0.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0
            let right = (try? $1.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0
            return left < right
        }), let sourceText = try? String(contentsOf: source, encoding: .utf8) else { return 0 }
        let destination = cache.appendingPathComponent("pipelines/early-pipelines.txt")
        let existing = (try? String(contentsOf: destination, encoding: .utf8)) ?? ""
        var seen = Set<String>()
        var merged: [String] = []
        for line in (existing + "\n" + sourceText).split(whereSeparator: \.isNewline) {
            let key = line.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            guard key.count == 32, key.allSatisfy({ $0.isHexDigit }) else { continue }
            if seen.insert(key).inserted { merged.append(key) }
        }
        let current = existing.split(whereSeparator: \.isNewline).map {
            $0.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        }.filter { !$0.isEmpty }
        guard merged.count > current.count, !merged.isEmpty else { return 0 }
        do {
            try fileManager.createDirectory(at: destination.deletingLastPathComponent(),
                                            withIntermediateDirectories: true)
            try Data((merged.joined(separator: "\n") + "\n").utf8)
                .write(to: destination, options: .atomic)
            return merged.count - current.count
        } catch {
            return 0
        }
    }

    /// Number of wide-store list files in the identity cache, used as the launch gate. An empty
    /// file is still a valid list: the runtime's own generator writes one for an image with no
    /// 256-bit stores.
    public static func wideListCount(in cache: URL, fileManager: FileManager = .default) -> Int {
        let wide = cache.appendingPathComponent("wide", isDirectory: true)
        guard let files = try? fileManager.contentsOfDirectory(at: wide,
                                                               includingPropertiesForKeys: [.isRegularFileKey],
                                                               options: [.skipsHiddenFiles]) else { return 0 }
        return files.filter { $0.pathExtension == "txt" }.count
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
            return "VICTORY_DATA_DIR is inside the VORTEX cache (\(path)); saves must stay outside it."
        }
    }
}
