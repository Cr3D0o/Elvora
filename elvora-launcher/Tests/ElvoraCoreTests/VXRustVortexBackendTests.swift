import Foundation
import XCTest
@testable import ElvoraCore

final class VXRustVortexBackendTests: XCTestCase {
    private struct Dated: Codable, Equatable {
        let name: String
        let at: Date
        let items: [String: Int]
    }

    func testJSONHelpersRoundTripSecondsSince1970Dates() throws {
        let value = Dated(name: "cache", at: Date(timeIntervalSince1970: 1_800_000_000.25),
                          items: ["a": 1, "b": 2])
        let object = try RustBackend.jsonObject(value)
        let decoded = try RustBackend.decodeJSON(Dated.self, from: object)
        XCTAssertEqual(decoded.name, value.name)
        XCTAssertEqual(decoded.at.timeIntervalSince1970, value.at.timeIntervalSince1970, accuracy: 0.0001)
        XCTAssertEqual(decoded.items, value.items)
    }

    func testTuningAndRuntimeEnvironmentCommandsRoundTripThroughTheRustBackend() throws {
        let tuning = VXTuning.automatic(memoryGB: 8,
                                        state: VXTuningState(renderScale: 0.75,
                                                             mode: "optimised",
                                                             pipelineAheadEnabled: true))
        XCTAssertEqual(tuning.textureHeapMB, 16)
        XCTAssertEqual(tuning.environment["VICTORY_TEXTURE_HEAP_MB"], "16")
        XCTAssertEqual(tuning.environment["VICTORY_RENDER_SCALE"], "0.75")
        XCTAssertEqual(tuning.environment["VICTORY_PIPELINE_AHEAD"], "1")

        let lever = VXMemoryLever.writtenCache.tuning(state: .none)
        XCTAssertTrue(lever.writtenCache)
        XCTAssertEqual(lever.environment["VICTORY_WRITTEN_CACHE"], "1")

        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("elvora-runtime-env-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let target = root.appendingPathComponent("target", isDirectory: true)
        let manifest = VXRuntimeManifest(targetDir: target.path,
                                         executable: "x86_64-pc-windows-gnullvm/release/victory.exe",
                                         executableBytes: 1, executableSHA256: String(repeating: "a", count: 64),
                                         sourceHead: "unknown", worktreeSHA256: "unknown",
                                         worktreeStamp: "unknown", builtAt: "2026-12-07T00:00:00Z")
        let runtime = VXRuntime(manifest: manifest,
                                manifestURL: VXRuntimeManager.manifestURL(root: root),
                                targetDir: target,
                                executable: target.appendingPathComponent("victory.exe"))
        XCTAssertEqual(VXRuntimeManager.environment(for: .ready(runtime)),
                       ["VICTORY_SKIP_BUILD": "1", "VICTORY_RUNTIME_TARGET_DIR": target.path])
    }

    func testRuntimeAndCacheCommandsRoundTripThroughTheRustBackend() throws {
        let manager = FileManager.default
        let root = manager.temporaryDirectory
            .appendingPathComponent("elvora-rust-vortex-\(UUID().uuidString)", isDirectory: true)
        defer { try? manager.removeItem(at: root) }
        try manager.createDirectory(at: root.appendingPathComponent("game"), withIntermediateDirectories: true)
        try manager.createDirectory(at: root.appendingPathComponent("runtime"), withIntermediateDirectories: true)
        let game = root.appendingPathComponent("game/game.exe")
        let runtime = root.appendingPathComponent("runtime/victory.exe")
        let profile = root.appendingPathComponent("profile.txt")
        try Data("game".utf8).write(to: game)
        try Data("runtime".utf8).write(to: runtime)
        try Data("profile".utf8).write(to: profile)

        let cache = try VXCacheState.make(titleID: " TEST ", build: "1",
                                          source: game, runtime: runtime, host: "d3d12",
                                          d3dMetalVersion: "4.0b3", profile: profile,
                                          home: root, driverCacheURL: nil)
        XCTAssertEqual(cache.identity.titleID, "TEST")
        XCTAssertEqual(cache.layout.titleID, "TEST")
        XCTAssertTrue(cache.layout.cacheURL.path.hasPrefix(root.path))
        XCTAssertTrue(cache.layout.windowsCachePath.hasPrefix("Z:\\"))
        XCTAssertTrue(cache.layout.driverCacheURL.path.hasSuffix("/d3dm/victory.exe"))

        let missing = VXRuntimeManager.inspect(root: root.appendingPathComponent("missing-checkout"))
        XCTAssertEqual(missing, .missing)
    }

    func testPrebuildStoreCommandsRoundTripAndMapErrors() throws {
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("elvora-prebuild-store-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let store = VXPrebuildStore(folder: folder)
        XCTAssertEqual(try store.loadThrowing(), VXPrebuildRecords())

        let result = VXPrebuildResult(
            manifestFingerprint: "manifest-fingerprint", mode: "checkout", titleID: "XBXF944C",
            cacheIdentity: "identity", packRoot: "/game/shaders.rpf", packBytes: 1_024,
            selectedKeys: 2, requestedKeys: 2, matchedKeys: 2,
            successfulKeys: 2, successfulKeyList: ["a", "b"],
            logPath: "/tmp/prebuild.log", startedAt: Date(timeIntervalSince1970: 1_800_000_000.25),
            finishedAt: Date(timeIntervalSince1970: 1_800_000_001.5),
            succeeded: true, completed: true)
        let saved = try store.record(result)
        XCTAssertEqual(saved.results["manifest-fingerprint"]?.status, .succeeded)
        let loaded = try store.loadThrowing()
        let stored = try XCTUnwrap(loaded.results["manifest-fingerprint"])
        XCTAssertEqual(stored.startedAt.timeIntervalSince1970, 1_800_000_000.25, accuracy: 0.0001)
        XCTAssertEqual(stored.successfulKeyList, ["a", "b"])

        try Data("not json".utf8).write(to: store.file)
        XCTAssertThrowsError(try store.loadThrowing()) {
            guard case VXPrebuildStoreError.corrupt = $0 else {
                return XCTFail("wrong error: \($0)")
            }
        }
        try JSONEncoder().encode(VXPrebuildRecords(version: 999)).write(to: store.file)
        XCTAssertThrowsError(try store.loadThrowing()) {
            guard case VXPrebuildStoreError.unsupportedVersion(999) = $0 else {
                return XCTFail("wrong error: \($0)")
            }
        }
    }

    func testPrebuildStoreMapsUnreadableAndDirectoryErrors() throws {
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("elvora-prebuild-errors-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let store = VXPrebuildStore(folder: folder)
        let result = VXPrebuildResult(
            manifestFingerprint: "m", mode: "checkout", titleID: "t", cacheIdentity: "c",
            packRoot: "/p", packBytes: 1, selectedKeys: 1, matchedKeys: 1,
            logPath: "/l", succeeded: true, completed: true)
        _ = try store.record(result)
        try FileManager.default.setAttributes([.posixPermissions: 0o000],
                                              ofItemAtPath: store.file.path)
        XCTAssertThrowsError(try store.loadThrowing()) {
            try? FileManager.default.setAttributes([.posixPermissions: 0o600],
                                                    ofItemAtPath: store.file.path)
            guard case VXPrebuildStoreError.unreadable = $0 else {
                return XCTFail("wrong error: \($0)")
            }
        }
        try? FileManager.default.removeItem(at: store.file)
        try FileManager.default.createDirectory(at: store.file, withIntermediateDirectories: true)
        XCTAssertThrowsError(try store.loadThrowing()) {
            guard case VXPrebuildStoreError.corrupt = $0 else {
                return XCTFail("wrong error: \($0)")
            }
        }
    }
}
