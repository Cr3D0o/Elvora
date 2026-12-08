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

    @discardableResult
    private func git(_ arguments: [String], at root: URL) throws -> String {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/git")
        process.arguments = ["-C", root.path] + arguments
        let output = Pipe()
        process.standardOutput = output
        process.standardError = output
        try process.run()
        let data = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        guard process.terminationStatus == 0 else {
            throw NSError(domain: "git", code: Int(process.terminationStatus))
        }
        return String(decoding: data, as: UTF8.self)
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

    func testAnUnrelatedDirtyFileDoesNotInvalidateANestedRuntimeRecord() throws {
        let repo = manager.temporaryDirectory
            .appendingPathComponent("elvora-runtime-git-\(UUID().uuidString)", isDirectory: true)
        let vendor = repo.appendingPathComponent("vendor", isDirectory: true)
        let root = vendor
        defer { try? manager.removeItem(at: repo) }
        try manager.createDirectory(at: root.appendingPathComponent("target/x86_64-pc-windows-gnullvm/release"),
                                    withIntermediateDirectories: true)
        try "target/\n".write(to: repo.appendingPathComponent(".gitignore"), atomically: true, encoding: .utf8)
        try "one\n".write(to: root.appendingPathComponent("source.txt"), atomically: true, encoding: .utf8)
        let data = Data("MZ fake victory runtime".utf8)
        try data.write(to: root.appendingPathComponent("target/x86_64-pc-windows-gnullvm/release/victory.exe"))
        try git(["init"], at: repo)
        try git(["add", "."], at: repo)
        try git(["-c", "user.name=Elvora", "-c", "user.email=elvora@example.invalid",
                 "commit", "-m", "runtime"], at: repo)
        let head = try git(["rev-parse", "HEAD"], at: repo)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let empty = sha256(Data())
        let manifest = VXRuntimeManifest(targetDir: root.appendingPathComponent("target").path,
                                         executable: "x86_64-pc-windows-gnullvm/release/victory.exe",
                                         executableBytes: Int64(data.count),
                                         executableSHA256: sha256(data),
                                         executableModifiedAt: 0,
                                         sourceHead: head,
                                         worktreeSHA256: empty, worktreeStamp: empty,
                                         builtAt: "2026-12-07T00:00:00Z")
        try JSONEncoder().encode(manifest).write(to: VXRuntimeManager.manifestURL(root: root))
        XCTAssertTrue(VXRuntimeManager.inspect(root: root).isReady)

        // An unrelated launcher file, even after it is committed, must not stale the runtime.
        try "unrelated\n".write(to: repo.appendingPathComponent("launcher.swift"),
                                atomically: true, encoding: .utf8)
        try git(["add", "launcher.swift"], at: repo)
        try git(["-c", "user.name=Elvora", "-c", "user.email=elvora@example.invalid",
                 "commit", "-m", "launcher only"], at: repo)
        XCTAssertTrue(VXRuntimeManager.inspect(root: root).isReady)

        // A change inside the runtime checkout must stale it.
        try "two\n".write(to: root.appendingPathComponent("source.txt"), atomically: true, encoding: .utf8)
        guard case .stale(let reason) = VXRuntimeManager.inspect(root: root) else {
            return XCTFail("an edited runtime source must be stale")
        }
        XCTAssertTrue(reason.contains("source checkout changed"))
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

    func testAKnownSourceRecordWithoutGitIsStale() throws {
        let root = try temporaryRoot()
        defer { try? manager.removeItem(at: root) }
        let data = Data("MZ fake victory runtime".utf8)
        try data.write(to: root.appendingPathComponent("target/x86_64-pc-windows-gnullvm/release/victory.exe"))
        let manifest = VXRuntimeManifest(targetDir: root.appendingPathComponent("target").path,
                                         executable: "x86_64-pc-windows-gnullvm/release/victory.exe",
                                         executableBytes: Int64(data.count),
                                         executableSHA256: sha256(data),
                                         sourceHead: "deadbeef", worktreeSHA256: "deadbeef",
                                         worktreeStamp: "deadbeef",
                                         builtAt: "2026-12-07T00:00:00Z")
        try JSONEncoder().encode(manifest).write(to: VXRuntimeManager.manifestURL(root: root))
        guard case .stale(let reason) = VXRuntimeManager.inspect(root: root) else {
            return XCTFail("a known source record must not be accepted without git")
        }
        XCTAssertTrue(reason.contains("cannot be verified"))
    }

    func testADiagnosticsMismatchIsRejected() throws {
        let root = try temporaryRoot()
        defer { try? manager.removeItem(at: root) }
        let data = Data("MZ fake victory runtime".utf8)
        try data.write(to: root.appendingPathComponent("target/x86_64-pc-windows-gnullvm/release/victory.exe"))
        let manifest = VXRuntimeManifest(targetDir: root.appendingPathComponent("target").path,
                                         executable: "x86_64-pc-windows-gnullvm/release/victory.exe",
                                         executableBytes: Int64(data.count),
                                         executableSHA256: sha256(data),
                                         sourceHead: "unknown", worktreeSHA256: "unknown",
                                         worktreeStamp: "unknown",
                                         builtAt: "2026-12-07T00:00:00Z")
        try JSONEncoder().encode(manifest).write(to: VXRuntimeManager.manifestURL(root: root))
        guard case .invalid(let reason) = VXRuntimeManager.inspect(root: root,
                                                                    expectedDiagnostics: true) else {
            return XCTFail("a diagnostics launch must not reuse a non-diagnostics build")
        }
        XCTAssertTrue(reason.contains("diagnostics"))
    }

    func testAMetalRecordWithoutHostDLLHashesIsRejected() throws {
        let root = try temporaryRoot()
        defer { try? manager.removeItem(at: root) }
        let data = Data("MZ fake victory runtime".utf8)
        try data.write(to: root.appendingPathComponent("target/x86_64-pc-windows-gnullvm/release/victory.exe"))
        let manifest = VXRuntimeManifest(host: "metal",
                                         targetDir: root.appendingPathComponent("target").path,
                                         executable: "x86_64-pc-windows-gnullvm/release/victory.exe",
                                         executableBytes: Int64(data.count),
                                         executableSHA256: sha256(data),
                                         sourceHead: "unknown", worktreeSHA256: "unknown",
                                         worktreeStamp: "unknown",
                                         builtAt: "2026-12-07T00:00:00Z")
        try JSONEncoder().encode(manifest).write(to: VXRuntimeManager.manifestURL(root: root))
        guard case .invalid(let reason) = VXRuntimeManager.inspect(root: root, expectedHost: "metal") else {
            return XCTFail("a Metal record without DLL hashes must not be reused")
        }
        XCTAssertTrue(reason.contains("DLL"))
    }

    func testASymlinkedTargetOutsideTheCheckoutIsRejected() throws {
        let root = try temporaryRoot()
        let outside = manager.temporaryDirectory.appendingPathComponent("elvora-outside-\(UUID().uuidString)",
                                                                        isDirectory: true)
        defer {
            try? manager.removeItem(at: root)
            try? manager.removeItem(at: outside)
        }
        try manager.createDirectory(at: outside.appendingPathComponent("x86_64-pc-windows-gnullvm/release"),
                                    withIntermediateDirectories: true)
        try manager.removeItem(at: root.appendingPathComponent("target"))
        try manager.createSymbolicLink(at: root.appendingPathComponent("target"), withDestinationURL: outside)
        let data = Data("MZ fake victory runtime".utf8)
        try data.write(to: outside.appendingPathComponent("x86_64-pc-windows-gnullvm/release/victory.exe"))
        let manifest = VXRuntimeManifest(targetDir: root.appendingPathComponent("target").path,
                                         executable: "x86_64-pc-windows-gnullvm/release/victory.exe",
                                         executableBytes: Int64(data.count),
                                         executableSHA256: sha256(data),
                                         sourceHead: "unknown", worktreeSHA256: "unknown",
                                         worktreeStamp: "unknown",
                                         builtAt: "2026-12-07T00:00:00Z")
        try JSONEncoder().encode(manifest).write(to: VXRuntimeManager.manifestURL(root: root))
        guard case .invalid(let reason) = VXRuntimeManager.inspect(root: root) else {
            return XCTFail("a target symlinked outside the checkout must be rejected")
        }
        XCTAssertTrue(reason.contains("outside"))
    }

    func testAManifestForAnotherHostIsRejected() throws {
        let root = try temporaryRoot()
        defer { try? manager.removeItem(at: root) }
        let data = Data("MZ fake victory runtime".utf8)
        try data.write(to: root.appendingPathComponent("target/x86_64-pc-windows-gnullvm/release/victory.exe"))
        let manifest = VXRuntimeManifest(host: "metal",
                                         targetDir: root.appendingPathComponent("target").path,
                                         executable: "x86_64-pc-windows-gnullvm/release/victory.exe",
                                         executableBytes: Int64(data.count),
                                         executableSHA256: sha256(data),
                                         sourceHead: "unknown", worktreeSHA256: "unknown",
                                         worktreeStamp: "unknown",
                                         builtAt: "2026-12-07T00:00:00Z")
        try JSONEncoder().encode(manifest).write(to: VXRuntimeManager.manifestURL(root: root))
        guard case .invalid(let reason) = VXRuntimeManager.inspect(root: root, expectedHost: "d3d12") else {
            return XCTFail("a runtime built for another host must not be reused")
        }
        XCTAssertTrue(reason.contains("metal"))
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
