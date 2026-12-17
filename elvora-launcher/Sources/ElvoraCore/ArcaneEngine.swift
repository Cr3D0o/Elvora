import Foundation

/// The ARCANE engine, built into the launcher. It is not a download: `Elvora.app` carries it in
/// `Contents/Resources/arcane`, and a source checkout uses the launcher's Rust workspace output.
public enum ArcaneEngine {
    public static let executableName = "arcane"

    /// The real Metal device ARCANE created, as reported by the engine's `gpu-info` command.
    /// `available` is false with an `error` when Metal refused a device; there is no substitute.
    public struct GraphicsInfo: Decodable, Equatable {
        public let available: Bool
        public let backend: String
        /// True when the engine has the windowed Metal frame presenter (`gpu-present`).
        public let presenter: Bool?
        public let device: String?
        public let error: String?
        public let unifiedMemory: Bool?
        public let lowPower: Bool?
        public let removable: Bool?
        public let headless: Bool?
        public let maxBufferLength: UInt64?
        public let recommendedMaxWorkingSetSize: UInt64?

        enum CodingKeys: String, CodingKey {
            case available, backend, presenter, device, error
            case unifiedMemory = "unified_memory"
            case lowPower = "low_power"
            case removable, headless
            case maxBufferLength = "max_buffer_length"
            case recommendedMaxWorkingSetSize = "recommended_max_working_set_size"
        }

        static func unavailable(_ error: String) -> GraphicsInfo {
            GraphicsInfo(available: false, backend: "metal", presenter: nil, device: nil, error: error,
                         unifiedMemory: nil, lowPower: nil, removable: nil, headless: nil,
                         maxBufferLength: nil, recommendedMaxWorkingSetSize: nil)
        }
    }

    /// ELVORA_ENGINE, the app bundle's Resources, the executable's folder, then the workspace's
    /// release and debug output (so `swift run` and `swift test` work after `scripts/build-rust.sh`).
    public static func locate() -> URL? {
        var candidates: [URL] = []
        if let path = ProcessInfo.processInfo.environment["ELVORA_ENGINE"], !path.isEmpty {
            candidates.append(URL(fileURLWithPath: path))
        }
        if let app = ProcessInfo.processInfo.environment["ELVORA_APP"], !app.isEmpty {
            candidates.append(URL(fileURLWithPath: app).appendingPathComponent("Contents/Resources/\(executableName)"))
        }
        if let resources = Bundle.main.resourceURL {
            candidates.append(resources.appendingPathComponent(executableName))
        }
        if let executable = Bundle.main.executableURL {
            candidates.append(executable.deletingLastPathComponent().appendingPathComponent(executableName))
        }
        let root = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
        candidates.append(root.appendingPathComponent("rust/target/release/\(executableName)"))
        candidates.append(root.appendingPathComponent("rust/target/debug/\(executableName)"))
        return candidates.first { FileManager.default.isExecutableFile(atPath: $0.path) }
    }

    /// The version the engine reports on its `hello` line, or nil when it is not built. Read once:
    /// Settings → Engine shows it, so the bundled engine is the one that reports itself.
    public static let version: String? = readVersion()

    /// Read once at launcher startup. It runs the bundled ARCANE `gpu-info` entry point, which
    /// creates the genuine `MTLDevice`; Settings → Engine shows the result.
    public static let graphics: GraphicsInfo? = readGraphics()

    private static func readVersion() -> String? {
        guard let executable = locate() else { return nil }
        let process = Process()
        let output = Pipe()
        process.executableURL = executable
        process.arguments = ["hello"]
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        do {
            try process.run()
        } catch {
            return nil
        }
        let data = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        guard process.terminationStatus == 0,
              let object = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
              let engine = object["engine"] as? [String: Any] else {
            return nil
        }
        return engine["version"] as? String
    }

    private static func readGraphics() -> GraphicsInfo? {
        guard let executable = locate() else { return nil }
        let process = Process()
        let output = Pipe()
        process.executableURL = executable
        process.arguments = ["gpu-info"]
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        do {
            try process.run()
        } catch {
            return .unavailable("ARCANE could not run: \(error.localizedDescription)")
        }
        let data = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        let info = (try? JSONDecoder().decode(GraphicsInfo.self, from: data))
            ?? .unavailable("ARCANE returned no readable Metal report")
        if ProcessInfo.processInfo.environment["ELVORA_PRINT_ENGINE_GRAPHICS"] == "1" {
            let state: String
            if info.available {
                state = "\(info.device ?? "Metal") unified_memory=\(info.unifiedMemory == true) max_buffer_length=\(info.maxBufferLength ?? 0) recommended_max_working_set_size=\(info.recommendedMaxWorkingSetSize ?? 0)"
            } else {
                state = "unavailable: \(info.error ?? "unknown error")"
            }
            FileHandle.standardError.write(Data("ARCANE Metal: \(state)\n".utf8))
        }
        return info
    }
}
