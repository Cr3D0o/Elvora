import Foundation

/// The SELF / fSELF container boundary used by the launcher. The container bytes are parsed and
/// rewritten by the Rust backend (`elvora-self` through `elvora-backend`); this Swift layer only
/// recognizes the file magic and forwards the file-based unwrap request.
public enum SelfUnwrap {
    public struct Refused: LocalizedError {
        public let reason: String
        public var errorDescription: String? { reason }
    }

    static let selfMagic: UInt32 = 0x1D3D_154F
    static let selfMagicKernel: UInt32 = 0xEEF5_1454

    /// Whether the file starts with a SELF container's magic.
    public static func isContainer(_ url: URL) -> Bool {
        guard let handle = try? FileHandle(forReadingFrom: url) else { return false }
        defer { try? handle.close() }
        let head = handle.readData(ofLength: 4)
        guard head.count == 4 else { return false }
        let magic = head.withUnsafeBytes { $0.loadUnaligned(as: UInt32.self) }
        return magic == selfMagic || magic == selfMagicKernel
    }

    /// Unwraps `input` into `output`; returns the ELF's size. The Rust backend owns the
    /// parsing, layout checks and output bytes.
    @discardableResult
    public static func unwrap(_ input: URL, to output: URL) throws -> Int {
        if input.standardizedFileURL.resolvingSymlinksInPath() == output.standardizedFileURL.resolvingSymlinksInPath() {
            throw Refused(reason: "output aliases the input container")
        }
        return try RustBackend.unwrapSelf(input, to: output)
    }
}
