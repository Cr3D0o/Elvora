import Foundation

/// The only four compatibility outcomes Elvora may report. A result is never inferred from an
/// empty blocker list: each outcome must be produced by evidence in the calling report.
public enum CompatibilityStatus: String, CaseIterable, Codable, Equatable, Sendable {
    case fullySupported = "fully_supported"
    case partiallySupported = "partially_supported"
    case unsupported
    case notTested = "not_tested"

    /// The stable human label used by the GUI, CLI and reports.
    public var label: String {
        switch self {
        case .fullySupported: return "Fully supported"
        case .partiallySupported: return "Partially supported"
        case .unsupported: return "Unsupported"
        case .notTested: return "Not tested"
        }
    }

    /// True only for the one outcome that permits a success message.
    public var isSuccess: Bool { self == .fullySupported }

    /// Static checks can prove a blocker, but they cannot prove support. This helper keeps that
    /// rule in one place instead of repeating `blockers.isEmpty` as a success condition.
    public static func fromStaticChecks(blockers: [String]) -> CompatibilityStatus {
        blockers.isEmpty ? .notTested : .unsupported
    }
}
