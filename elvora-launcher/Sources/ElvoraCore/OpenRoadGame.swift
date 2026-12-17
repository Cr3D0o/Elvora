import Foundation

/// The built-in original title **Elvora: Open Road**, written in Rust and shipped inside
/// `Elvora.app`. It replaces an external game as the launcher's own playable title.
///
/// The app's Resources carry `Elvora Open Road.app` beside the `elvora-openroad` binary. A source
/// checkout can launch the built binary directly: ``prepareLaunchBundle(executable:in:)`` wraps
/// it in the same tiny app bundle so `NSWorkspace` and the launcher's running-game lifecycle work
/// unchanged.
public enum OpenRoadGame {
    public static let title = "Elvora: Open Road"
    public static let titleID = "ELVORAORIGINAL"
    public static let version = "1.0"
    public static let executableName = "elvora-openroad"
    public static let appBundleName = "Elvora Open Road.app"
    public static let bundleIdentifier = "org.elvora.openroad"
    public static let minimumSystemVersion = "14.0"

    public enum Failure: LocalizedError, Equatable {
        case notExecutable(String)
        case missing

        public var errorDescription: String? {
            switch self {
            case .notExecutable(let path):
                return "The Elvora: Open Road executable at \(path) is missing or not executable."
            case .missing:
                return "Elvora: Open Road is missing. Build it with scripts/build-rust.sh."
            }
        }
    }

    /// The repository root when running from a checkout (`elvora-launcher/`).
    private static var defaultSourceRoot: URL {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
    }

    /// Locates the native `elvora-openroad` executable. The search order is the explicit
    /// environment override, the launcher app bundle's Resources, the executable's own folder,
    /// and then the source checkout's release and debug build outputs.
    public static func locate(environment: [String: String] = ProcessInfo.processInfo.environment,
                              bundleResourceURL: URL? = Bundle.main.resourceURL,
                              executableURL: URL? = Bundle.main.executableURL,
                              sourceRoot: URL? = nil) -> URL? {
        let root = sourceRoot ?? defaultSourceRoot
        var candidates: [URL] = []
        if let path = environment["ELVORA_OPENROAD"], !path.isEmpty {
            let url = URL(fileURLWithPath: path)
            if url.pathExtension.lowercased() == "app" || (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true {
                candidates.append(url.appendingPathComponent("Contents/MacOS/\(executableName)"))
            } else {
                candidates.append(url)
            }
        }
        if let app = environment["ELVORA_APP"], !app.isEmpty {
            candidates.append(URL(fileURLWithPath: app).appendingPathComponent("Contents/Resources/\(executableName)"))
        }
        if let resources = bundleResourceURL {
            candidates.append(resources.appendingPathComponent(executableName))
        }
        if let executable = executableURL {
            candidates.append(executable.deletingLastPathComponent().appendingPathComponent(executableName))
        }
        candidates.append(root.appendingPathComponent("rust/target/release/\(executableName)"))
        candidates.append(root.appendingPathComponent("rust/target/debug/\(executableName)"))
        return candidates.first { FileManager.default.isExecutableFile(atPath: $0.path) }
    }

    /// Locates the packaged `Elvora Open Road.app` bundle, if it is present.
    public static func locateAppBundle(environment: [String: String] = ProcessInfo.processInfo.environment,
                                       bundleResourceURL: URL? = Bundle.main.resourceURL,
                                       executableURL: URL? = Bundle.main.executableURL,
                                       sourceRoot: URL? = nil) -> URL? {
        let root = sourceRoot ?? defaultSourceRoot
        var candidates: [URL] = []
        if let path = environment["ELVORA_OPENROAD_APP"], !path.isEmpty {
            candidates.append(URL(fileURLWithPath: path))
        }
        if let path = environment["ELVORA_OPENROAD"], !path.isEmpty {
            let url = URL(fileURLWithPath: path)
            if url.pathExtension.lowercased() == "app" {
                candidates.append(url)
            } else if url.path.contains(".app/Contents/MacOS/") {
                candidates.append(url.deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent())
            }
        }
        if let app = environment["ELVORA_APP"], !app.isEmpty {
            candidates.append(URL(fileURLWithPath: app).appendingPathComponent("Contents/Resources/\(appBundleName)"))
        }
        if let resources = bundleResourceURL {
            candidates.append(resources.appendingPathComponent(appBundleName))
        }
        if let executable = executableURL {
            candidates.append(executable.deletingLastPathComponent().appendingPathComponent(appBundleName))
        }
        candidates.append(root.appendingPathComponent("rust/target/release/\(appBundleName)"))
        candidates.append(root.appendingPathComponent("rust/target/debug/\(appBundleName)"))
        return candidates.first { bundle in
            FileManager.default.isExecutableFile(atPath: bundle.appendingPathComponent("Contents/MacOS/\(executableName)").path)
        }
    }

    /// The app bundle `NSWorkspace` should open: the packaged bundle when present, otherwise a
    /// small cached wrapper around the built binary so the launcher's normal start and running
    /// lifecycle sees a real `NSRunningApplication`.
    public static func launchBundle(environment: [String: String] = ProcessInfo.processInfo.environment,
                                    bundleResourceURL: URL? = Bundle.main.resourceURL,
                                    executableURL: URL? = Bundle.main.executableURL,
                                    sourceRoot: URL? = nil,
                                    cacheFolder: URL? = nil) throws -> URL {
        if let bundle = locateAppBundle(environment: environment, bundleResourceURL: bundleResourceURL,
                                        executableURL: executableURL, sourceRoot: sourceRoot) {
            return bundle
        }
        guard let executable = locate(environment: environment, bundleResourceURL: bundleResourceURL,
                                      executableURL: executableURL, sourceRoot: sourceRoot) else {
            throw Failure.missing
        }
        let folder = cacheFolder
            ?? FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first?
                .appendingPathComponent("Elvora/OpenRoad", isDirectory: true)
            ?? FileManager.default.temporaryDirectory.appendingPathComponent("Elvora-OpenRoad", isDirectory: true)
        return try prepareLaunchBundle(executable: executable, in: folder)
    }

    /// Writes or refreshes a minimal `.app` bundle around `executable` under `folder`.
    @discardableResult
    public static func prepareLaunchBundle(executable: URL, in folder: URL) throws -> URL {
        let manager = FileManager.default
        guard manager.isExecutableFile(atPath: executable.path) else {
            throw Failure.notExecutable(executable.path)
        }
        let app = folder.appendingPathComponent(appBundleName, isDirectory: true)
        let contents = app.appendingPathComponent("Contents", isDirectory: true)
        let macos = contents.appendingPathComponent("MacOS", isDirectory: true)
        try manager.createDirectory(at: macos, withIntermediateDirectories: true)

        let destination = macos.appendingPathComponent(executableName)
        let sourceValues = try? executable.resourceValues(forKeys: [.fileSizeKey, .contentModificationDateKey])
        let destinationValues = try? destination.resourceValues(forKeys: [.fileSizeKey, .contentModificationDateKey])
        let current = destinationValues?.fileSize == sourceValues?.fileSize
            && destinationValues?.contentModificationDate == sourceValues?.contentModificationDate
        if !current {
            if manager.fileExists(atPath: destination.path) { try manager.removeItem(at: destination) }
            try manager.copyItem(at: executable, to: destination)
        }
        try manager.setAttributes([.posixPermissions: 0o755], ofItemAtPath: destination.path)

        let plistURL = contents.appendingPathComponent("Info.plist")
        let plist = infoPlist()
        if (try? String(contentsOf: plistURL, encoding: .utf8)) != plist {
            try plist.write(to: plistURL, atomically: true, encoding: .utf8)
        }
        return app
    }

    static func infoPlist() -> String {
        """
        <?xml version="1.0" encoding="UTF-8"?>
        <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
        <plist version="1.0">
        <dict>
            <key>CFBundleName</key><string>\(title)</string>
            <key>CFBundleDisplayName</key><string>\(title)</string>
            <key>CFBundleIdentifier</key><string>\(bundleIdentifier)</string>
            <key>CFBundleExecutable</key><string>\(executableName)</string>
            <key>CFBundlePackageType</key><string>APPL</string>
            <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
            <key>CFBundleShortVersionString</key><string>\(version)</string>
            <key>CFBundleVersion</key><string>\(version)</string>
            <key>LSMinimumSystemVersion</key><string>\(minimumSystemVersion)</string>
            <key>NSHighResolutionCapable</key><true/>
            <key>NSPrincipalClass</key><string>NSApplication</string>
        </dict>
        </plist>
        """
    }
}
