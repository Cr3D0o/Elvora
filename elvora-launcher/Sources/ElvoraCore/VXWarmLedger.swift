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

    public static func read(cache: URL, fingerprint: String,
                            fileManager: FileManager = .default) -> VXWarmLedger {
        let pipelines = cache.appendingPathComponent("pipelines", isDirectory: true)
        return parse(done: pipelines.appendingPathComponent("warm-done.txt"),
                     bad: pipelines.appendingPathComponent("warm-bad.txt"),
                     fingerprint: fingerprint, fileManager: fileManager)
    }

    public static func parse(done: URL, bad: URL, fingerprint: String,
                             fileManager: FileManager = .default) -> VXWarmLedger {
        var ledger = VXWarmLedger()
        for (url, isBad) in [(done, false), (bad, true)] {
            guard fileManager.fileExists(atPath: url.path) else { continue }
            guard let values = try? url.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey]),
                  values.isRegularFile == true,
                  let size = values.fileSize, size <= Self.maximumBytes,
                  let data = try? Data(contentsOf: url),
                  let text = String(data: data, encoding: .utf8) else {
                ledger.unreadable = true
                continue
            }
            for line in text.split(whereSeparator: \.isNewline).map(String.init) {
                let trimmed = line.trimmingCharacters(in: .whitespaces)
                guard !trimmed.isEmpty else { continue }
                let parts = trimmed.split(whereSeparator: \.isWhitespace).map(String.init)
                if isBad {
                    if parts.count >= 3, parts[0] == fingerprint, isKey(parts[1]) {
                        ledger.currentBad += 1
                        ledger.badKeys.insert(parts[1].lowercased())
                    } else if parts.count >= 2, isKey(parts[0]) {
                        // The old two-token form has no fingerprint. It belongs to no
                        // trustworthy runtime boundary and is never skipped as current.
                        ledger.foreign += 1
                    } else if parts.count >= 2, parts[0] == fingerprint {
                        ledger.malformed += 1
                    } else {
                        ledger.foreign += 1
                    }
                } else if parts.count == 2, parts[0] == fingerprint, isKey(parts[1]) {
                    ledger.currentDone += 1
                } else {
                    ledger.foreign += 1
                }
            }
        }
        return ledger
    }

    public static func isKey(_ value: String) -> Bool {
        value.count == 32 && value.allSatisfy(\.isHexDigit)
    }
}
