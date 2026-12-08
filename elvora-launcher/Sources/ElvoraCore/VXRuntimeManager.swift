import CryptoKit
import Foundation

/// The build record Elvora keeps for the separate GPL VIctory runtime. It is deliberately a
/// build/ownership layer, not a linked engine: the Windows PE runtime still starts under Wine.
///
/// The record is written beside the Cargo target after a build. Elvora only asks
/// `victory.sh` to skip its Cargo build when this record and the executable still verify, so
/// an edited source tree or a replaced binary falls back to a normal build instead of running
/// stale code.
public struct VXRuntimeManifest: Codable, Equatable, Sendable {
    public static let schemaVersion = 6

    public let version: Int
    public let target: String
    /// The GPU host the build targeted: `d3d12` (D3DMetal) or `metal` (VIctory's own D3D12).
    public let host: String
    /// Whether the build enabled VIctory's diagnostics feature.
    public let diagnostics: Bool
    public let targetDir: String
    /// Path relative to `targetDir`, for example `x86_64-pc-windows-gnullvm/release/victory.exe`.
    public let executable: String
    public let executableBytes: Int64
    public let executableSHA256: String
    /// The executable's mtime at build. A matching mtime/size avoids re-reading 100 MB on
    /// every Play; a changed mtime falls back to the SHA-256 comparison. This is an integrity
    /// cache, not a security boundary against a process that can also rewrite this record.
    public let executableModifiedAt: Int64
    public let d3d12SHA256: String?
    public let dxgiSHA256: String?
    public let sourceHead: String
    /// SHA-256 of every dirty path, its file content (or `MISSING`) at build time.
    public let worktreeSHA256: String
    /// Cheap mtime/size stamp for the same dirty paths. A matching stamp avoids re-reading
    /// every dirty file on launch; a differing stamp falls back to the content hash.
    public let worktreeStamp: String
    public let builtAt: String

    public init(version: Int = VXRuntimeManifest.schemaVersion,
                target: String = "x86_64-pc-windows-gnullvm",
                host: String = "d3d12",
                diagnostics: Bool = false,
                targetDir: String,
                executable: String,
                executableBytes: Int64,
                executableSHA256: String,
                executableModifiedAt: Int64 = 0,
                d3d12SHA256: String? = nil,
                dxgiSHA256: String? = nil,
                sourceHead: String,
                worktreeSHA256: String,
                worktreeStamp: String,
                builtAt: String) {
        self.version = version
        self.target = target
        self.host = host
        self.diagnostics = diagnostics
        self.targetDir = targetDir
        self.executable = executable
        self.executableBytes = executableBytes
        self.executableSHA256 = executableSHA256
        self.executableModifiedAt = executableModifiedAt
        self.d3d12SHA256 = d3d12SHA256
        self.dxgiSHA256 = dxgiSHA256
        self.sourceHead = sourceHead
        self.worktreeSHA256 = worktreeSHA256
        self.worktreeStamp = worktreeStamp
        self.builtAt = builtAt
    }
}

public struct VXRuntime: Equatable, Sendable {
    public let manifest: VXRuntimeManifest
    public let manifestURL: URL
    public let targetDir: URL
    public let executable: URL

    public init(manifest: VXRuntimeManifest, manifestURL: URL, targetDir: URL, executable: URL) {
        self.manifest = manifest
        self.manifestURL = manifestURL
        self.targetDir = targetDir
        self.executable = executable
    }
}

public enum VXRuntimeStatus: Equatable, Sendable {
    case missing
    case ready(VXRuntime)
    case stale(String)
    case invalid(String)

    public var isReady: Bool {
        if case .ready = self { return true }
        return false
    }

    /// The executable digest in the verified build record. Callers may reuse it as a
    /// cache-identity input without reading the runtime again. This is a build-record identity:
    /// `inspect` trusts a matching size/mtime without re-reading the bytes, so do not present it
    /// as a fresh content hash. A malformed record returns nil so callers fall back to hashing.
    public var verifiedExecutableSHA256: String? {
        guard case .ready(let runtime) = self else { return nil }
        return VXSHA256.normalized(runtime.manifest.executableSHA256)
    }

    public var detail: String {
        switch self {
        case .missing:
            return "No verified prebuilt VIctory runtime; the next launch may run Cargo."
        case .ready(let runtime):
            return "Verified prebuilt VIctory runtime \(runtime.manifest.executableSHA256.prefix(12)); its Cargo build is skipped."
        case .stale(let reason):
            return "The prebuilt VIctory runtime is stale: \(reason). The next launch rebuilds it."
        case .invalid(let reason):
            return "The prebuilt VIctory runtime cannot be used: \(reason). The next launch rebuilds it."
        }
    }
}

public enum VXRuntimeManager {
    public static let target = "x86_64-pc-windows-gnullvm"

    /// The record lives in the checkout's build directory so GPL source and build products stay
    /// together. It is metadata only; no VIctory code enters the Elvora process.
    public static func manifestURL(root: URL) -> URL {
        root.appendingPathComponent("target/elvora-victory-runtime.json")
    }

    /// Inspect a prebuilt runtime without launching it. This is intentionally conservative:
    /// a missing or malformed record, a changed source worktree, a replaced executable, or a
    /// symlink means the normal build path is used.
    /// The build record as written, without re-hashing the runtime. Use this only for evidence
    /// attached to a run that already passed the verified launch path; it is not a substitute for
    /// `inspect` before launching.
    public static func recordedManifest(root: URL) -> VXRuntimeManifest? {
        let url = manifestURL(root: root)
        guard let data = try? Data(contentsOf: url) else { return nil }
        return try? JSONDecoder().decode(VXRuntimeManifest.self, from: data)
    }

    public static func inspect(root: URL,
                               expectedHost: String? = nil,
                               expectedDiagnostics: Bool = false,
                               fileManager: FileManager = .default) -> VXRuntimeStatus {
        let root = root.standardizedFileURL
        let manifestURL = manifestURL(root: root)
        guard fileManager.fileExists(atPath: manifestURL.path) else { return .missing }
        let manifest: VXRuntimeManifest
        do {
            let data = try Data(contentsOf: manifestURL)
            manifest = try JSONDecoder().decode(VXRuntimeManifest.self, from: data)
        } catch {
            return .invalid("the runtime manifest is unreadable")
        }
        guard manifest.version == VXRuntimeManifest.schemaVersion else {
            return .invalid("unsupported manifest version \(manifest.version)")
        }
        guard manifest.target == target else {
            return .invalid("the manifest is for \(manifest.target), not \(target)")
        }
        if let expectedHost, manifest.host != expectedHost {
            return .invalid("the runtime was built for \(manifest.host), not \(expectedHost)")
        }
        guard manifest.diagnostics == expectedDiagnostics else {
            return .invalid("the runtime diagnostics setting does not match this launch")
        }
        guard !manifest.executable.hasPrefix("/"),
              !manifest.executable.split(separator: "/").contains("..") else {
            return .invalid("the executable path is not relative")
        }
        let resolvedRoot = root.resolvingSymlinksInPath()
        let targetDir = URL(fileURLWithPath: manifest.targetDir).resolvingSymlinksInPath()
        let rootPath = resolvedRoot.path
        let targetPath = targetDir.path
        guard targetPath == rootPath || targetPath.hasPrefix(rootPath + "/") else {
            return .invalid("the target directory is outside the checkout")
        }
        let executable = targetDir.appendingPathComponent(manifest.executable)
            .resolvingSymlinksInPath()
        guard executable.path.hasPrefix(targetPath + "/") else {
            return .invalid("the executable is outside the target directory")
        }
        guard let values = try? executable.resourceValues(forKeys: [.isRegularFileKey,
                                                                     .isSymbolicLinkKey,
                                                                     .fileSizeKey]),
              values.isRegularFile == true,
              values.isSymbolicLink != true else {
            return .invalid("victory.exe is missing or is not a regular file")
        }
        let bytes = Int64(values.fileSize ?? 0)
        guard bytes > 0, bytes == manifest.executableBytes else {
            return .stale("victory.exe changed size after its build")
        }
        let modified = Int64((try? executable.resourceValues(forKeys: [.contentModificationDateKey])
            .contentModificationDate?.timeIntervalSince1970) ?? 0)
        if modified != manifest.executableModifiedAt {
            guard (try? sha256(executable)) == manifest.executableSHA256 else {
                return .stale("victory.exe changed after its build")
            }
        }
        if manifest.host == "metal" {
            guard let d3d12 = manifest.d3d12SHA256, !d3d12.isEmpty,
                  let dxgi = manifest.dxgiSHA256, !dxgi.isEmpty else {
                return .invalid("the Metal runtime record is missing its host DLL hashes")
            }
            let d3d12URL = targetDir.appendingPathComponent("\(target)/release/d3d12.dll")
            let dxgiURL = targetDir.appendingPathComponent("\(target)/release/dxgi.dll")
            guard (try? sha256(d3d12URL)) == d3d12, (try? sha256(dxgiURL)) == dxgi else {
                return .stale("a Metal host DLL changed after its build")
            }
        } else {
            if let expected = manifest.d3d12SHA256, !expected.isEmpty {
                let dll = targetDir.appendingPathComponent("\(target)/release/d3d12.dll")
                guard (try? sha256(dll)) == expected else {
                    return .stale("d3d12.dll changed after its build")
                }
            }
            if let expected = manifest.dxgiSHA256, !expected.isEmpty {
                let dll = targetDir.appendingPathComponent("\(target)/release/dxgi.dll")
                guard (try? sha256(dll)) == expected else {
                    return .stale("dxgi.dll changed after its build")
                }
            }
        }
        // A source edit invalidates the build. A record written without git is explicitly
        // `unknown`; a known source record that cannot be checked now is stale instead.
        guard let state = gitState(root: root) else {
            // A record written without git is explicitly marked unknown and may be used; a
            // record that claims a known source but cannot be checked is not trusted.
            if manifest.sourceHead == "unknown", manifest.worktreeSHA256 == "unknown",
               manifest.worktreeStamp == "unknown" {
                return .ready(VXRuntime(manifest: manifest, manifestURL: manifestURL,
                                        targetDir: targetDir, executable: executable))
            }
            return .stale("source state cannot be verified; the next launch rebuilds it")
        }
        guard manifest.sourceHead == state.head else {
            return .stale("the source checkout changed after its build")
        }
        if manifest.worktreeStamp != state.stamp {
            // The cheap stamp changed (a file was touched or edited). Re-read only the
            // dirty files; a touch with unchanged content is still safe to reuse.
            let top = gitOutput(root: root, arguments: ["rev-parse", "--show-toplevel"])
                .flatMap { URL(fileURLWithPath: $0.trimmingCharacters(in: .whitespacesAndNewlines)) } ?? root
            guard let content = sourceFingerprint(status: state.status, root: top),
                  content == manifest.worktreeSHA256 else {
                return .stale("the source checkout changed after its build")
            }
        }
        return .ready(VXRuntime(manifest: manifest, manifestURL: manifestURL,
                                targetDir: targetDir, executable: executable))
    }

    /// Environment switches the runtime script understands. Empty unless the build verifies.
    public static func environment(for status: VXRuntimeStatus) -> [String: String] {
        guard case .ready(let runtime) = status else { return [:] }
        return [
            "VICTORY_SKIP_BUILD": "1",
            "VICTORY_RUNTIME_TARGET_DIR": runtime.targetDir.path,
        ]
    }

    private static func sha256(_ url: URL) throws -> String {
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }
        var hasher = SHA256()
        while true {
            let data = try handle.read(upToCount: 1 << 20) ?? Data()
            if data.isEmpty { break }
            hasher.update(data: data)
        }
        return hasher.finalize().map { String(format: "%02x", $0) }.joined()
    }

    private static func gitState(root: URL) -> (head: String, status: String, stamp: String)? {
        // Scope both identity and status to the runtime checkout. The vendored checkout is a
        // subdirectory of Elvora; an unrelated commit or dirty file elsewhere in the app must
        // not make its verified runtime stale.
        guard let head = gitOutput(root: root, arguments: ["log", "-1", "--format=%H", "--", "."]),
              let status = gitOutput(root: root, arguments: ["status", "--porcelain", "--", "."]) else {
            return nil
        }
        let cleanHead = head.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanHead.isEmpty else { return nil }
        // `git -C <subdir> status --porcelain` names paths from the repository root, not from
        // <subdir>. The vendored checkout is a subdirectory of Elvora, so resolve against the
        // top level or every hash would silently be `MISSING`.
        let top = gitOutput(root: root, arguments: ["rev-parse", "--show-toplevel"])
            .flatMap { URL(fileURLWithPath: $0.trimmingCharacters(in: .whitespacesAndNewlines)) } ?? root
        return (cleanHead, status, sourceStamp(status: status, root: top))
    }

    private static func sourcePath(for entry: String) -> String {
        if let arrow = entry.range(of: " -> ") {
            return String(entry[arrow.upperBound...])
        }
        return String(entry.dropFirst(3))
    }

    /// The shell writer's `stat -f '%m:%z'` for every dirty path, prefixed by the porcelain
    /// line. This is the fast check; only a changed stamp triggers `sourceFingerprint`. One
    /// `stat` process keeps the normal launch cheap even when the checkout has many dirty files.
    private static func sourceStamp(status: String, root: URL) -> String {
        let entries = status.split(separator: "\n", omittingEmptySubsequences: true).map { line -> (String, String) in
            let entry = String(line)
            return (entry, sourcePath(for: entry))
        }
        let paths = entries.map { root.appendingPathComponent($0.1).path }
        if let lines = statLines(paths: paths), lines.count == paths.count {
            var hasher = SHA256()
            for (index, entry) in entries.enumerated() {
                hasher.update(data: Data("\(entry.0)\n\(lines[index])\n".utf8))
            }
            return hasher.finalize().map { String(format: "%02x", $0) }.joined()
        }
        // A deleted or unreadable path: keep the exact MISSING contract per entry.
        var hasher = SHA256()
        for (entry, path) in entries {
            hasher.update(data: Data("\(entry)\n".utf8))
            let file = root.appendingPathComponent(path)
            let values = try? file.resourceValues(forKeys: [.fileSizeKey, .contentModificationDateKey])
            if let values, let date = values.contentModificationDate {
                hasher.update(data: Data("\(Int64(date.timeIntervalSince1970)):\(values.fileSize ?? 0)\n".utf8))
            } else {
                hasher.update(data: Data("MISSING\n".utf8))
            }
        }
        return hasher.finalize().map { String(format: "%02x", $0) }.joined()
    }

    private static func statLines(paths: [String]) -> [String]? {
        guard !paths.isEmpty else { return [] }
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/stat")
        process.arguments = ["-f", "%m:%z"] + paths
        let output = Pipe()
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        do {
            try process.run()
            let data = output.fileHandleForReading.readDataToEndOfFile()
            process.waitUntilExit()
            guard process.terminationStatus == 0,
                  let text = String(data: data, encoding: .utf8) else { return nil }
            let lines = text.split(separator: "\n", omittingEmptySubsequences: false).dropLast()
            return lines.map(String.init)
        } catch {
            return nil
        }
    }

    /// Hash the actual changed source, not just `git status` paths. Two different edits to the
    /// same already-dirty file must not look identical, or an old runtime could be reused. The
    /// shell writer must produce the same bytes: every porcelain line, then the SHA-256 of the
    /// file it names (or `MISSING`). Hashing only changed files is the fallback after a stamp
    /// mismatch, so a clean or unchanged launch stays cheap.
    private static func sourceFingerprint(status: String, root: URL) -> String? {
        var hasher = SHA256()
        for line in status.split(separator: "\n", omittingEmptySubsequences: true) {
            let entry = String(line)
            hasher.update(data: Data("\(entry)\n".utf8))
            let file = root.appendingPathComponent(sourcePath(for: entry))
            if let digest = try? sha256(file) {
                hasher.update(data: Data("\(digest)\n".utf8))
            } else {
                hasher.update(data: Data("MISSING\n".utf8))
            }
        }
        return hasher.finalize().map { String(format: "%02x", $0) }.joined()
    }

    private static func gitOutput(root: URL, arguments: [String]) -> String? {
        gitOutputData(root: root, arguments: arguments).flatMap { String(data: $0, encoding: .utf8) }
    }

    private static func gitOutputData(root: URL, arguments: [String]) -> Data? {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/git")
        process.arguments = ["-C", root.path] + arguments
        let output = Pipe()
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        do {
            try process.run()
            let data = output.fileHandleForReading.readDataToEndOfFile()
            process.waitUntilExit()
            guard process.terminationStatus == 0 else { return nil }
            return data
        } catch {
            return nil
        }
    }
}
