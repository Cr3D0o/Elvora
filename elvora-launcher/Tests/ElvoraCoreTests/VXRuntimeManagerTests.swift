import CryptoKit
import Foundation
import XCTest
@testable import ElvoraCore

final class VXRuntimeManagerTests: XCTestCase {
    private let manager = FileManager.default

    private func temporaryRoot() throws -> URL {
        let root = manager.temporaryDirectory
            .appendingPathComponent("elvora-runtime-\(UUID().uuidString)", isDirectory: true)
        try manager.createDirectory(at: root.appendingPathComponent("target/x86_64-pc-windows-gnullvm/release"),
                                    withIntermediateDirectories: true)
        return root
    }

    private func sha256(_ data: Data) -> String {
        SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }

    private func writeManifest(root: URL, data: Data, version: Int = VXRuntimeManifest.schemaVersion) throws {
        let targetDir = root.appendingPathComponent("target", isDirectory: true)
        let executable = "x86_64-pc-windows-gnullvm/release/victory.exe"
        let manifest = VXRuntimeManifest(
            version: version,
            targetDir: targetDir.path,
            executable: executable,
            executableBytes: Int64(data.count),
            executableSHA256: sha256(data),
            executableModifiedAt: 0,
            sourceHead: "unknown",
            worktreeSHA256: "unknown",
            worktreeStamp: "unknown",
            builtAt: "2026-12-07T00:00:00Z")
        let encoded = try JSONEncoder().encode(manifest)
        try encoded.write(to: VXRuntimeManager.manifestURL(root: root))
    }

    func testTheCurrentOwnedBuildRecordVerifiesWhenProvided() throws {
        guard let path = ProcessInfo.processInfo.environment["ELVORA_VX_RUNTIME_ROOT"] else {
            throw XCTSkip("set ELVORA_VX_RUNTIME_ROOT to inspect a real checkout")
        }
        let status = VXRuntimeManager.inspect(root: URL(fileURLWithPath: path))
        XCTAssertTrue(status.isReady, status.detail)
    }

    func testAVerifiedManifestSuppliesTheSkipBuildEnvironment() throws {
        let root = try temporaryRoot()
        defer { try? manager.removeItem(at: root) }
        let data = Data("MZ fake victory runtime".utf8)
        let executable = root.appendingPathComponent("target/x86_64-pc-windows-gnullvm/release/victory.exe")
        try data.write(to: executable)
        try writeManifest(root: root, data: data)

        let status = VXRuntimeManager.inspect(root: root)
        guard case .ready(let runtime) = status else {
            return XCTFail("expected a verified runtime, got \(status)")
        }
        XCTAssertEqual(runtime.executable, executable)
        XCTAssertTrue(status.detail.contains("its Cargo build is skipped"))
        XCTAssertEqual(VXRuntimeManager.environment(for: status),
                       ["VICTORY_SKIP_BUILD": "1",
                        "VICTORY_RUNTIME_TARGET_DIR": root.appendingPathComponent("target").path])
    }

    func testAChangedExecutableOrUnknownSchemaIsNotReady() throws {
        let root = try temporaryRoot()
        defer { try? manager.removeItem(at: root) }
        let data = Data("MZ fake victory runtime".utf8)
        let executable = root.appendingPathComponent("target/x86_64-pc-windows-gnullvm/release/victory.exe")
        try data.write(to: executable)
        try writeManifest(root: root, data: data)
        XCTAssertTrue(VXRuntimeManager.inspect(root: root).isReady)

        try Data("MZ changed".utf8).write(to: executable)
        guard case .stale(let reason) = VXRuntimeManager.inspect(root: root) else {
            return XCTFail("a changed executable must be stale")
        }
        XCTAssertTrue(reason.contains("changed"))

        try writeManifest(root: root, data: data, version: 99)
        guard case .invalid(let invalid) = VXRuntimeManager.inspect(root: root) else {
            return XCTFail("an unknown schema must be rejected")
        }
        XCTAssertTrue(invalid.contains("unsupported"))
    }

    func testAManifestOutsideTheCheckoutIsRejected() throws {
        let root = try temporaryRoot()
        defer { try? manager.removeItem(at: root) }
        let data = Data("MZ fake victory runtime".utf8)
        try data.write(to: root.appendingPathComponent("target/x86_64-pc-windows-gnullvm/release/victory.exe"))
        let manifest = VXRuntimeManifest(targetDir: "/tmp/not-this-checkout",
                                         executable: "x86_64-pc-windows-gnullvm/release/victory.exe",
                                         executableBytes: Int64(data.count),
                                         executableSHA256: sha256(data),
                                         executableModifiedAt: 0,
                                         sourceHead: "unknown", worktreeSHA256: "unknown",
                                         worktreeStamp: "unknown",
                                         builtAt: "2026-12-07T00:00:00Z")
        try JSONEncoder().encode(manifest).write(to: VXRuntimeManager.manifestURL(root: root))
        guard case .invalid(let reason) = VXRuntimeManager.inspect(root: root) else {
            return XCTFail("a target outside the checkout must be rejected")
        }
        XCTAssertTrue(reason.contains("outside"))
    }
}
