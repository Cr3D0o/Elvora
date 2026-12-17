import Foundation

/// The build record Elvora keeps for the separate GPL VIctory runtime. It is deliberately a
/// build/ownership layer, not a linked engine: the Windows PE runtime still starts under Wine.
///
/// Rust owns the verification: schema/target/host/diagnostics checks, path containment, file
/// hashes, git-scoped source state and the environment switch for a verified build.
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
    public let executableModifiedAt: Int64
    public let d3d12SHA256: String?
    public let dxgiSHA256: String?
    public let sourceHead: String
    public let worktreeSHA256: String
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
    /// cache-identity input without reading the runtime again. A malformed record returns nil so
    /// callers fall back to hashing.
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

    /// The build record as written, without re-hashing the runtime. Use this only for evidence
    /// attached to a run that already passed the verified launch path.
    public static func recordedManifest(root: URL) -> VXRuntimeManifest? {
        guard let object = try? RustBackend.jsonCommand("vx-runtime-recorded",
                                                        payload: ["root": root.standardizedFileURL.path]),
              let dictionary = object as? [String: Any],
              let manifestObject = dictionary["manifest"], !(manifestObject is NSNull) else {
            return nil
        }
        return try? RustBackend.decodeJSON(VXRuntimeManifest.self, from: manifestObject)
    }

    /// Inspect a prebuilt runtime without launching it. Rust owns the verification.
    public static func inspect(root: URL,
                               expectedHost: String? = nil,
                               expectedDiagnostics: Bool = false,
                               fileManager: FileManager = .default) -> VXRuntimeStatus {
        let payload: [String: Any] = [
            "root": root.standardizedFileURL.path,
            "expectedHost": expectedHost ?? NSNull(),
            "expectedDiagnostics": expectedDiagnostics,
        ]
        guard let object = try? RustBackend.jsonCommand("vx-runtime-inspect", payload: payload),
              let dictionary = object as? [String: Any],
              let status = dictionary["status"] as? String else {
            return .invalid("the Rust VORTEX backend could not inspect the runtime manifest")
        }
        let reason = dictionary["reason"] as? String ?? "the runtime manifest is unreadable"
        switch status {
        case "missing":
            return .missing
        case "ready":
            guard let manifestObject = dictionary["manifest"],
                  let manifest = try? RustBackend.decodeJSON(VXRuntimeManifest.self, from: manifestObject),
                  let manifestPath = dictionary["manifestPath"] as? String,
                  let targetDir = dictionary["targetDir"] as? String,
                  let executable = dictionary["executable"] as? String else {
                return .invalid(reason)
            }
            return .ready(VXRuntime(manifest: manifest,
                                    manifestURL: URL(fileURLWithPath: manifestPath),
                                    targetDir: URL(fileURLWithPath: targetDir, isDirectory: true),
                                    executable: URL(fileURLWithPath: executable)))
        case "stale":
            return .stale(reason)
        default:
            return .invalid(reason)
        }
    }

    /// Environment switches the runtime script understands. Empty unless the build verifies.
    public static func environment(for status: VXRuntimeStatus) -> [String: String] {
        guard case .ready(let runtime) = status else { return [:] }
        guard let raw = try? RustBackend.jsonCommand("vx-runtime-environment", payload: [
            "targetDir": runtime.targetDir.path,
        ]),
        let object = raw as? [String: Any],
        let environment = object["environment"] as? [String: Any] else { return [:] }
        return environment.compactMapValues { $0 as? String }
    }
}
