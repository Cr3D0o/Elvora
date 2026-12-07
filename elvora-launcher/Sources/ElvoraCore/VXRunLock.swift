import Foundation

/// The one process lock shared by Play and the heavy preparation jobs. Both write the same
/// `{pid, token}` JSON so a launcher restart can distinguish a live run from a stale lock.
public enum VXRunLock {
    public enum Held: Error, Equatable {
        case held(pid: Int32?)
    }

    public static func acquire(_ url: URL,
                               token: String,
                               fileManager: FileManager = .default) throws {
        try fileManager.createDirectory(at: url.deletingLastPathComponent(),
                                        withIntermediateDirectories: true)
        let data = Data("{\"pid\":\(getpid()),\"token\":\"\(token)\"}".utf8)
        for attempt in 0..<2 {
            do {
                try data.write(to: url, options: .withoutOverwriting)
                return
            } catch {
                let pid = info(url)?.pid
                // An unreadable lock is a partial write from a crashed run; a readable but dead
                // PID is stale too. A live owner never loses its lock.
                guard attempt == 0, pid == nil || !isAlive(pid!) else {
                    throw Held.held(pid: pid)
                }
                try? fileManager.removeItem(at: url)
            }
        }
        throw Held.held(pid: info(url)?.pid)
    }

    public static func write(_ url: URL, pid: Int32, token: String) {
        try? Data("{\"pid\":\(pid),\"token\":\"\(token)\"}".utf8)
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

    public static func isAlive(_ pid: Int32) -> Bool {
        guard pid > 0 else { return false }
        if kill(pid, 0) == 0 { return true }
        return errno == EPERM
    }
}
