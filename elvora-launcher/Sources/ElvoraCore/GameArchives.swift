import Foundation

/// A zip a game was dropped into the games folder as, and the folder beside it that it unpacks
/// into: PPSA01234.zip becomes PPSA01234/, and PPSA01234-UPDATE.zip an update the game finds. The
/// same rules as ElvoraLauncher Port's game_archives.dart.
public struct GameArchive: Hashable, Sendable {
    public let url: URL
    /// The zip's own size on the disk.
    public let size: Int64

    public init(url: URL, size: Int64) {
        self.url = url
        self.size = size
    }

    public var name: String { url.lastPathComponent }

    /// The folder it unpacks into, named as the zip without ".zip".
    public var folder: URL { url.deletingPathExtension() }

    /// Where it unpacks first: a hidden folder the library does not read, renamed to `folder` once
    /// every file is in it, so no half-unpacked dump shows as a game.
    public var partial: URL { GameArchives.partial(for: folder) }

    /// A game packed in one .ffpfsc file rather than a zip.
    public var isFfpfsc: Bool { url.pathExtension.lowercased() == "ffpfsc" }
}

/// What a zip holds, read from its list of files (not their contents, but a param.json).
public struct ArchivePlan: Equatable, Sendable {
    /// The files it unpacks (folders and links left out).
    public var files: Int
    /// The bytes they come to unpacked.
    public var size: Int64
    /// The one folder every file is in ("PPSA01234/"), left out when it unpacks: the folder beside
    /// the zip is the dump itself. Empty when the files are not all in one folder.
    public var strip: String
    /// Whether it holds a dump: an eboot.bin and a sce_sys/param.json.
    public var looksLikeGame: Bool
    /// The names that would land outside the folder (an absolute path, a drive, "..", a name that
    /// cannot be made on every system). An archive with any is never unpacked.
    public var refused: [String]
    /// The dump's title ID and contentVersion from its param.json, nil when it has none that
    /// reads: what tells an update for a game in the library from a game of its own.
    public var titleID: String?
    public var version: String?
    /// A .ffpfsc that reads but will not be unpacked, and why (the panel says so). Nil for a zip.
    public var problem: ArchiveProblem?
    /// A .ffpfsc's game name and icon0.png from its files, nil when they cannot be read.
    public var titleName: String?
    public var icon: Data?

    public init(files: Int, size: Int64, strip: String, looksLikeGame: Bool, refused: [String], titleID: String? = nil, version: String? = nil, problem: ArchiveProblem? = nil, titleName: String? = nil, icon: Data? = nil) {
        self.files = files
        self.size = size
        self.strip = strip
        self.looksLikeGame = looksLikeGame
        self.refused = refused
        self.titleID = titleID
        self.version = version
        self.problem = problem
        self.titleName = titleName
        self.icon = icon
    }
}

/// Unpacking or copying stopped on purpose; what was written is gone.
public struct UnpackCancelled: Error, Equatable {
    public init() {}
}

public struct ArchiveError: LocalizedError, Equatable {
    public let message: String
    public init(_ message: String) { self.message = message }
    public var errorDescription: String? { message }
}

/// Why a .ffpfsc is not unpacked though it reads as one: the two the launcher can say for sure,
/// unlike a file that is damaged or still being copied.
public enum ArchiveProblem: String, Sendable, Equatable {
    /// Its PFSC blocks are compressed. ElvoraDevKit's packager never writes those, other tools do.
    case compressed
    /// A layout the launcher does not read: signed, encrypted, 64-bit inodes, or any other than
    /// the one ElvoraDevKit's FfpfscPackager writes.
    case unsupported
}

/// A stop asked for from the interface while a job runs on another thread.
public final class UnpackCancel: @unchecked Sendable {
    private let lock = NSLock()
    private var stopped = false

    public init() {}

    public func cancel() {
        lock.lock()
        stopped = true
        lock.unlock()
    }

    public var cancelled: Bool {
        lock.lock()
        defer { lock.unlock() }
        return stopped
    }
}

public enum GameArchives {
    public static let extensions: Set<String> = ["zip", "ffpfsc"]
    /// How far below a games folder an archive is looked for: in it, and in its folders.
    public static let depth = 1
    /// Room kept free beyond what the files take, for the file system's own use.
    public static let spaceMargin: Int64 = 512 * 1024 * 1024
    /// How often a copy tells its progress and looks for a stop, in bytes written.
    static let reportEvery: Int64 = 8 * 1024 * 1024
    static let chunk = 1024 * 1024

    /// The hidden folder `folder` is filled in first.
    public static func partial(for folder: URL) -> URL {
        folder.deletingLastPathComponent().appendingPathComponent(".\(folder.lastPathComponent).unpacking")
    }

    /// The archives in `roots` (and one folder below) with no folder of their name beside them
    /// yet, sorted by path. Hidden files and the launcher's own folder are skipped.
    public static func find(_ roots: [URL]) -> [GameArchive] {
        var found: [GameArchive] = []
        let fileManager = FileManager.default
        func visit(_ folder: URL, _ level: Int) {
            guard let entries = try? fileManager.contentsOfDirectory(at: folder, includingPropertiesForKeys: [.isDirectoryKey, .isRegularFileKey, .isSymbolicLinkKey, .fileSizeKey, .isPackageKey], options: [.skipsHiddenFiles]) else { return }
            for entry in entries where !entry.lastPathComponent.hasPrefix(".") {
                let values = try? entry.resourceValues(forKeys: [.isDirectoryKey, .isRegularFileKey, .isSymbolicLinkKey, .fileSizeKey, .isPackageKey])
                if values?.isSymbolicLink == true { continue }
                if values?.isDirectory == true, values?.isPackage != true, level < depth { visit(entry, level + 1) }
                guard values?.isRegularFile == true, extensions.contains(entry.pathExtension.lowercased()) else { continue }
                let archive = GameArchive(url: entry, size: Int64(values?.fileSize ?? 0))
                if fileManager.fileExists(atPath: archive.folder.path) { continue }
                found.append(archive)
            }
        }
        for root in roots { visit(root, 0) }
        return found.sorted { $0.url.path < $1.url.path }
    }

    /// Hidden folders a job left when the launcher stopped half way: `.<name>.unpacking` and
    /// `.<name>.copying` in a games folder or one below. Removed while no job runs.
    public static func removeLeftovers(_ roots: [URL]) {
        let fileManager = FileManager.default
        func visit(_ folder: URL, _ level: Int) {
            guard let entries = try? fileManager.contentsOfDirectory(at: folder, includingPropertiesForKeys: [.isDirectoryKey]) else { return }
            for entry in entries {
                let name = entry.lastPathComponent
                let directory = (try? entry.resourceValues(forKeys: [.isDirectoryKey]))?.isDirectory == true
                if name.hasPrefix("."), name.hasSuffix(".unpacking") || name.hasSuffix(".copying"), directory {
                    try? fileManager.removeItem(at: entry)
                } else if directory, level < depth, !name.hasPrefix(".") {
                    visit(entry, level + 1)
                }
            }
        }
        for root in roots { visit(root, 0) }
    }

    /// Letters Windows does not allow in a name (":" would also write an alternate data stream
    /// there): a zip ElvoraLauncher Port refuses is refused here too.
    static func unmakeable(_ part: String) -> Bool {
        part.unicodeScalars.contains { "<>:\"|?*".unicodeScalars.contains($0) || $0.value < 0x20 }
    }

    /// The parts of an entry's name below `strip`, or nil when the name would leave the folder it
    /// unpacks into: an absolute path, a drive, a "..", or a name another system cannot make.
    public static func safeParts(_ name: String, strip: String = "") -> [String]? {
        var relative = name.replacingOccurrences(of: "\\", with: "/")
        if relative.hasPrefix("/") { return nil }
        let characters = Array(relative.unicodeScalars)
        if characters.count >= 2, characters[1] == ":", CharacterSet.letters.contains(characters[0]), characters[0].isASCII { return nil }
        if !strip.isEmpty {
            guard relative.hasPrefix(strip) else { return nil }
            relative = String(relative.dropFirst(strip.count))
        }
        let parts = relative.split(separator: "/", omittingEmptySubsequences: true).map(String.init).filter { $0 != "." }
        if parts.contains(where: { $0 == ".." || unmakeable($0) || $0.trimmingCharacters(in: .whitespaces) != $0 }) { return nil }
        return parts
    }

    /// Where `name` is written under `into`, nil when it would land outside it (`safeParts`).
    public static func safePath(_ into: URL, _ name: String, strip: String = "") -> URL? {
        guard let parts = safeParts(name, strip: strip) else { return nil }
        let target = parts.reduce(into.standardizedFileURL) { $0.appendingPathComponent($1) }.standardizedFileURL
        let base = into.standardizedFileURL.path
        guard target.path == base || target.path.hasPrefix(base + "/") else { return nil }
        return target
    }

    /// What the zip or .ffpfsc at `url` holds, read by the Rust conversion backend. Throws when it
    /// is not one (or not a whole one yet).
    public static func plan(_ url: URL) throws -> ArchivePlan {
        let read = try RustBackend.plan(url)
        return ArchivePlan(files: read.files, size: read.size, strip: read.strip, looksLikeGame: read.looksLikeGame,
                           refused: read.refused, titleID: read.titleID, version: read.version,
                           problem: read.problem, titleName: read.titleName, icon: read.icon)
    }

    /// Unpacks `url` into `into` (made fresh; it must not be there), the one folder every file is
    /// in left out. `progress` hears the bytes written and the whole every few megabytes;
    /// `cancelled` is asked as often. On any failure or a stop, `into` is removed again.
    public static func unpackSync(_ url: URL, into: URL, progress: ((Int64, Int64) -> Void)? = nil, cancelled: (() -> Bool)? = nil) throws {
        if cancelled?() == true { throw UnpackCancelled() }
        do {
            try RustBackend.unpack(url, into: into, progress: progress, cancelled: cancelled)
        } catch is RustBackend.Cancelled {
            throw UnpackCancelled()
        } catch let failure as RustBackend.Failure {
            throw ArchiveError(failure.message)
        }
    }

    /// Unpacks `archive` into a hidden folder beside `into` (the archive's `folder` when not
    /// given), then renames that to it. Throws `UnpackCancelled` after `cancel`, the archive's or
    /// the disk's error otherwise; nothing is left behind either way.
    public static func unpack(_ archive: GameArchive, into: URL? = nil, progress: ((Int64, Int64) -> Void)? = nil, cancel: UnpackCancel? = nil) throws {
        let folder = into ?? archive.folder
        let partial = partial(for: folder)
        let fileManager = FileManager.default
        try? fileManager.removeItem(at: partial)
        if fileManager.fileExists(atPath: folder.path) { throw ArchiveError("A folder of that name is there already: \(folder.path)") }
        try unpackSync(archive.url, into: partial, progress: progress, cancelled: cancel.map { cancel in { cancel.cancelled } })
        do {
            try fileManager.moveItem(at: partial, to: folder)
        } catch {
            try? fileManager.removeItem(at: partial)
            throw error
        }
    }
}
