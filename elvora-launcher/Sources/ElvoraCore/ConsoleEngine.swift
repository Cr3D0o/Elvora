import Foundation

/// The console identity a title belongs to. ARCANE owns PlayStation execution; VORTEX is the Elvora
/// identity for the separate, externally executed VIctory Xbox runtime.
///
/// This is deliberately only an identity and a routing key. It does not claim that ARCANE's native
/// renderer is wired into the current PlayStation play path, or that VORTEX contains VIctory code.
/// `vx` remains the legacy code prefix and persisted raw value; VORTEX is the product name.
public enum ConsoleEngine: String, CaseIterable, Codable, Sendable, Identifiable {
    case arcane
    case vx

    /// The single product-name owner for the Xbox identity. `vx` is only the persisted code
    /// prefix; UI and tests should read these constants rather than repeat the brand.
    public static let vortexName = "VORTEX"
    public static let vortexExpansion = "Virtualized Orchestration Runtime for Translated EXecution"

    public var id: String { rawValue }

    /// The short name shown in the launcher. VORTEX is an Elvora identity, not a rename of
    /// upstream VIctory: attribution and the GPL process boundary still use the upstream name.
    public var name: String {
        switch self {
        case .arcane: return "ARCANE"
        case .vx: return ConsoleEngine.vortexName
        }
    }

    public var platform: String {
        switch self {
        case .arcane: return "PlayStation"
        case .vx: return "Xbox"
        }
    }

    /// The expansion used in documentation. VORTEX is an Elvora identity, not a rename of the
    /// upstream VIctory project or its `VICTORY_*` process contract.
    public var expansion: String {
        switch self {
        case .arcane: return "Advanced Runtime for Compatibility And Native Execution"
        case .vx: return ConsoleEngine.vortexExpansion
        }
    }

    /// Xbox images use VORTEX (the `.vx` case). Every other recognised dump (ELF, SELF/container,
    /// or unreadable) is a PlayStation dump and belongs to ARCANE.
    public static func forExecutable(_ executable: Game.Executable) -> ConsoleEngine {
        executable == .xbox ? .vx : .arcane
    }

    public static func forGame(_ game: Game) -> ConsoleEngine {
        game.xbox == nil ? .arcane : .vx
    }
}
