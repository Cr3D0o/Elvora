import Darwin
import Foundation

/// The one process lock shared by Play and the heavy preparation jobs. Both write the same
/// `{pid, token, kind}` JSON so a launcher restart can distinguish a live run from a stale lock.
/// A sibling `.guard` flock makes stale-lock recovery atomic: two launchers cannot both decide
/// the same old lock is stale and delete each other's replacement.
public enum VXRunLock {
    public enum Held: Error, Equatable {
        case held(pid: Int32?)
    }

    public static func acquire(_ url: URL,
                               token: String,
                               kind: String? = nil,
                               fileManager: FileManager = .default) throws {
        try fileManager.createDirectory(at: url.deletingLastPathComponent(),
                                        withIntermediateDirectories: true)
        try withGuard(url) {
            let data = Data(ownerJSON(pid: getpid(), token: token, kind: kind).utf8)
            for attempt in 0..<2 {
                do {
                    try data.write(to: url, options: .withoutOverwriting)
                    return
                } catch {
                    let pid = info(url)?.pid
                    // An unreadable lock is a partial write from a crashed run; a readable but
                    // dead PID is stale too. A live owner never loses its lock.
                    guard attempt == 0, pid == nil || !isAlive(pid!) else {
                        throw Held.held(pid: pid)
                    }
                    try? fileManager.removeItem(at: url)
                }
            }
            throw Held.held(pid: info(url)?.pid)
        }
    }

    public static func write(_ url: URL, pid: Int32, token: String, kind: String? = nil) {
        try? Data(ownerJSON(pid: pid, token: token, kind: kind).utf8)
            .write(to: url, options: .atomic)
    }

    /// Removes the lock only when it still names the exact owner. A delayed termination handler
    /// must not delete a newer run's lock.
    public static func releaseIfOwned(_ url: URL, pid: Int32, token: String) {
        guard let owner = info(url), owner.pid == pid, owner.token == token else { return }
        try? FileManager.default.removeItem(at: url)
    }

    public static func release(_ url: URL) {
        try? FileManager.default.removeItem(at: url)
    }

    public static func info(_ url: URL) -> (pid: Int32, token: String?)? {
        guard let data = try? Data(contentsOf: url),
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let number = object["pid"] as? NSNumber else { return nil }
        return (number.int32Value, object["token"] as? String)
    }

    /// The job named in the lock, when a newer launcher wrote one. Older locks have no kind.
    public static func kind(_ url: URL) -> String? {
        guard let data = try? Data(contentsOf: url),
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            return nil
        }
        return object["kind"] as? String
    }

    public static func isAlive(_ pid: Int32) -> Bool {
        guard pid > 0 else { return false }
        if kill(pid, 0) == 0 { return true }
        return errno == EPERM
    }

    private static func ownerJSON(pid: Int32, token: String, kind: String?) -> String {
        let kindField = kind.map { ",\"kind\":\"\($0)\"" } ?? ""
        return "{\"pid\":\(pid),\"token\":\"\(token)\"\(kindField)}"
    }

    /// Serialize stale-lock inspection and replacement across processes. The guard file is
    /// separate from the lock, so the owner's data file remains exactly the compatibility format
    /// older builds expect.
    private static func withGuard<T>(_ url: URL, _ body: () throws -> T) throws -> T {
        let guardURL = URL(fileURLWithPath: url.path + ".guard")
        let fd = Darwin.open(guardURL.path, O_CREAT | O_RDWR, S_IRUSR | S_IWUSR)
        guard fd >= 0 else { throw CocoaError(.fileWriteUnknown) }
        defer {
            _ = flock(fd, LOCK_UN)
            _ = Darwin.close(fd)
        }
        guard flock(fd, LOCK_EX) == 0 else { throw CocoaError(.fileWriteUnknown) }
        return try body()
    }
}
