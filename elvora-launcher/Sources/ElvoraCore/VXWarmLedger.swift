import Foundation

/// The runtime's `warm-done.txt` and `warm-bad.txt` records, filtered to one exact runtime
/// fingerprint. A legacy or foreign line is evidence, never a reason to call this cache warm.
public struct VXWarmLedger: Equatable, Sendable {
    /// Two text ledgers cannot legitimately exceed this; a larger app-owned file is refused
    /// before it is read into memory.
    public static let maximumBytes = 16 << 20

    public var currentDone: Int
    public var currentBad: Int
    public var foreign: Int
    public var malformed: Int
    /// A ledger exists but could not be read as text. This is corrupt state, not an empty one.
    public var unreadable: Bool
    public var badKeys: Set<String>

    public init(currentDone: Int = 0, currentBad: Int = 0, foreign: Int = 0,
                malformed: Int = 0, unreadable: Bool = false,
                badKeys: Set<String> = []) {
        self.currentDone = currentDone
        self.currentBad = currentBad
        self.foreign = foreign
        self.malformed = malformed
        self.unreadable = unreadable
        self.badKeys = badKeys
    }

    public static func read(cache: URL, fingerprint: String) -> VXWarmLedger {
        let pipelines = cache.appendingPathComponent("pipelines", isDirectory: true)
        return parse(done: pipelines.appendingPathComponent("warm-done.txt"),
                     bad: pipelines.appendingPathComponent("warm-bad.txt"),
                     fingerprint: fingerprint)
    }

    public static func parse(done: URL, bad: URL, fingerprint: String) -> VXWarmLedger {
        guard let read = try? RustBackend.warmLedger(done: done, bad: bad, fingerprint: fingerprint) else {
            // A checker that cannot run is unknown state, never an empty healthy ledger.
            return VXWarmLedger(unreadable: true)
        }
        return VXWarmLedger(currentDone: read.currentDone, currentBad: read.currentBad,
                            foreign: read.foreign, malformed: read.malformed,
                            unreadable: read.unreadable, badKeys: Set(read.badKeys))
    }
}
