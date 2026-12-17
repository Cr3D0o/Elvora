import Foundation
import XCTest
@testable import ElvoraCore

final class VXCacheIdentityTests: XCTestCase {
    private var root: URL!
    private var game: URL!
    private var runtime: URL!
    private var profile: URL!
    private let manager = FileManager.default

    override func setUpWithError() throws {
        root = manager.temporaryDirectory.appendingPathComponent("vx-cache-identity-\(UUID().uuidString)", isDirectory: true)
        game = root.appendingPathComponent("game/game_scarlett_master.exe")
        runtime = root.appendingPathComponent("checkout/target/release/victory.exe")
        profile = root.appendingPathComponent("checkout/tools/macos/sets/16gb.txt")
        try manager.createDirectory(at: game.deletingLastPathComponent(), withIntermediateDirectories: true)
        try manager.createDirectory(at: runtime.deletingLastPathComponent(), withIntermediateDirectories: true)
        try manager.createDirectory(at: profile.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("MZ-title".utf8).write(to: game)
        try Data("MZ-runtime".utf8).write(to: runtime)
        try "VICTORY_OUTPUT=1280x720\n".write(to: profile, atomically: true, encoding: .utf8)
    }

    override func tearDownWithError() throws {
        try? manager.removeItem(at: root)
    }

    private func context(titleID: String? = "PPSA01234",
                         build: String? = "01.002.000",
                         runtime: URL? = nil,
                         runtimeHash: String? = nil,
                         profile: URL? = nil,
                         host: String = "d3d12",
                         d3dMetalVersion: String? = "4.0b3") throws -> VXCacheState {
        try VXCacheState.make(titleID: titleID,
                                build: build,
                                source: game,
                                runtime: runtime ?? self.runtime,
                                runtimeHash: runtimeHash,
                                host: host,
                                d3dMetalVersion: d3dMetalVersion,
                                profile: profile ?? self.profile,
                                home: root)
    }

    func testTheIdentityUsesTheTitleAndChangesWithContent() throws {
        let first = try context()
        XCTAssertEqual(first.identity.titleID, "PPSA01234")
        XCTAssertEqual(first.identity.build, "01.002.000")
        XCTAssertEqual(first.identity.short.count, 16)
        XCTAssertEqual(first.layout.titleID, "PPSA01234")
        XCTAssertEqual(first.cacheURL.path,
                       root.appendingPathComponent("Library/Caches/Elvora/Victory/PPSA01234/\(first.identity.digest)/cache").path)
        XCTAssertEqual(first.prepareFingerprint, first.identity.digest)
        XCTAssertTrue(first.windowsCachePath.hasPrefix("Z:"))
        XCTAssertTrue(first.windowsCachePath.contains("Library\\Caches\\Elvora\\Victory"))

        let again = try context()
        XCTAssertEqual(first.identity.digest, again.identity.digest)
        XCTAssertEqual(try? context(runtimeHash: first.identity.runtimeHash).identity.digest,
                       first.identity.digest)

        try Data("MZ-title-changed".utf8).write(to: game)
        let changed = try context()
        XCTAssertNotEqual(first.identity.digest, changed.identity.digest)
        XCTAssertNotEqual(first.cacheURL, changed.cacheURL)
    }

    func testAVerifiedRuntimeHashWinsOverRehashingItsBytes() throws {
        let verified = String(repeating: "a", count: 64)
        let cache = try context(runtimeHash: verified)
        XCTAssertEqual(cache.identity.runtimeHash, verified)

        // The optimization skips hashing, not the requirement that the selected runtime is a
        // real readable file. A caller cannot manufacture an identity for an absent executable.
        try manager.removeItem(at: runtime)
        XCTAssertThrowsError(try context(runtimeHash: verified)) { error in
            XCTAssertEqual(error as? VXCacheIdentityError, .unreadable(runtime.path))
        }
    }

    func testAnInvalidRuntimeHashFallsBackToReadingTheRuntime() throws {
        let base = try context()
        let fallback = try context(runtimeHash: "not-a-sha256")
        XCTAssertEqual(fallback.identity.runtimeHash, base.identity.runtimeHash)

        try manager.removeItem(at: runtime)
        XCTAssertThrowsError(try context(runtimeHash: "not-a-sha256")) { error in
            XCTAssertEqual(error as? VXCacheIdentityError, .unreadable(runtime.path))
        }
    }

    func testAnUnsafeTitleCannotEscapeTheCacheRoot() throws {
        let unsafe = try context(titleID: "../../escape")
        XCTAssertEqual(unsafe.layout.safeTitleID, "escape")
        XCTAssertFalse(unsafe.cacheURL.path.contains(".."))
        XCTAssertTrue(unsafe.cacheURL.path.hasPrefix(root.path + "/Library/Caches/Elvora/Victory/"))
    }

    func testAnEmptyTitleAndANonRegularInputAreRefusedWithTypedErrors() throws {
        XCTAssertThrowsError(try VXCacheIdentity.make(titleID: "   ",
                                                      game: game,
                                                      runtime: runtime,
                                                      host: "d3d12",
                                                      profile: profile)) { error in
            XCTAssertEqual(error as? VXCacheIdentityError, .missingTitle)
        }
        XCTAssertThrowsError(try VXCacheIdentity.make(titleID: "PPSA01234",
                                                      game: root,
                                                      runtime: runtime,
                                                      host: "d3d12",
                                                      profile: profile)) { error in
            XCTAssertEqual(error as? VXCacheIdentityError, .notAFile(root.path))
        }
    }

    func testMissingTitleFallsBackToTheSourceFolder() throws {
        let fallback = try context(titleID: nil)
        XCTAssertEqual(fallback.layout.titleID, "game")
        XCTAssertEqual(fallback.identity.titleID, "game")
    }

    func testQuarantineMovesOnlyTheIdentityDirectoryAndKeepsItsBytes() throws {
        let context = try context()
        try manager.createDirectory(at: context.cacheURL, withIntermediateDirectories: true)
        let cacheFile = context.cacheURL.appendingPathComponent("pipelines/host-pipelines.bin")
        try manager.createDirectory(at: cacheFile.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data(repeating: 7, count: 4_096).write(to: cacheFile)
        let prefix = root.appendingPathComponent("prefix/drive_c/save.dat")
        try manager.createDirectory(at: prefix.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("save".utf8).write(to: prefix)

        let moved = try context.layout.quarantine(reason: "test reason",
                                                  now: Date(timeIntervalSince1970: 1_700_000_000))
        let destination = try XCTUnwrap(moved)
        XCTAssertTrue(destination.path.hasPrefix(context.layout.quarantineRoot.path + "/"))
        XCTAssertTrue(destination.lastPathComponent.hasSuffix(context.identity.short))
        XCTAssertTrue(destination.lastPathComponent.contains("test-reason"))
        XCTAssertFalse(manager.fileExists(atPath: context.layout.identityRoot.path))
        XCTAssertEqual(try Data(contentsOf: destination.appendingPathComponent("cache/pipelines/host-pipelines.bin")),
                       Data(repeating: 7, count: 4_096))
        XCTAssertEqual(try Data(contentsOf: prefix), Data("save".utf8))

        let old = VXCache.report(cache: context.cacheURL)
        XCTAssertTrue(old.isCold)
        let movedReport = VXCache.report(cache: destination.appendingPathComponent("cache"))
        XCTAssertEqual(movedReport.files, 1)
        XCTAssertGreaterThanOrEqual(movedReport.bytes, 4_096)
        XCTAssertEqual(movedReport.libraryBytes, 4_096)
    }

    func testChangingTheRuntimeProfileHostOrD3DMetalCreatesANewIdentity() throws {
        let base = try context()
        let otherRuntime = root.appendingPathComponent("checkout/target/release/victory-2.exe")
        try Data("MZ-runtime-2".utf8).write(to: otherRuntime)
        let otherProfile = root.appendingPathComponent("checkout/tools/macos/sets/24gb.txt")
        try "VICTORY_OUTPUT=1920x1080\n".write(to: otherProfile, atomically: true, encoding: .utf8)

        let cases = [
            try context(runtime: otherRuntime),
            try context(profile: otherProfile),
            try context(host: "metal"),
            try context(d3dMetalVersion: "4.0b4"),
            try context(build: "01.002.001"),
        ]
        for changed in cases {
            XCTAssertNotEqual(base.identity.digest, changed.identity.digest)
            XCTAssertNotEqual(base.cacheURL, changed.cacheURL)
        }
    }

    func testQuarantineWithoutACacheDoesNothing() throws {
        let context = try context()
        XCTAssertNil(try context.layout.quarantine(reason: "user"))
        XCTAssertFalse(manager.fileExists(atPath: context.layout.quarantineRoot.path))
    }

    func testDriverBoundaryIsStableAndChangesWithItsHostTranslatorInputs() throws {
        let base = try context()
        XCTAssertEqual(base.identity.driverIdentity, try context().identity.driverIdentity)
        XCTAssertEqual(base.identity.driverIdentity.count, 64)
        XCTAssertNotEqual(base.identity.driverIdentity, try context(host: "metal").identity.driverIdentity)
        XCTAssertNotEqual(base.identity.driverIdentity,
                          try context(d3dMetalVersion: "4.0b4").identity.driverIdentity)
    }

    func testQuarantineWorksWhenTheHomePathIsSymlinked() throws {
        let realHome = root.appendingPathComponent("real-home")
        let linkedHome = root.appendingPathComponent("linked-home")
        try manager.createDirectory(at: realHome, withIntermediateDirectories: true)
        try manager.createSymbolicLink(at: linkedHome, withDestinationURL: realHome)
        let cache = try VXCacheState.make(titleID: "PPSA01234", build: "01.002.000",
                                          source: game, runtime: runtime,
                                          host: "d3d12", d3dMetalVersion: "4.0b3",
                                          profile: profile, home: linkedHome)
        try manager.createDirectory(at: cache.cacheURL, withIntermediateDirectories: true)
        try Data("cache".utf8).write(to: cache.cacheURL.appendingPathComponent("keep.bin"))

        let moved = try cache.layout.quarantine(reason: "linked home")
        let destination = try XCTUnwrap(moved)
        XCTAssertEqual(try Data(contentsOf: destination.appendingPathComponent("cache/keep.bin")),
                       Data("cache".utf8))
        XCTAssertTrue(destination.resolvingSymlinksInPath().path.hasPrefix(realHome.path))
    }

    func testQuarantineRefusesASymlinkedTitleRoot() throws {
        let cache = try context()
        let outside = root.appendingPathComponent("outside-title")
        let outsideIdentity = outside.appendingPathComponent(cache.identity.digest)
        try manager.createDirectory(at: outsideIdentity.appendingPathComponent("cache"), withIntermediateDirectories: true)
        try Data("outside".utf8).write(to: outsideIdentity.appendingPathComponent("cache/keep.bin"))
        try manager.createDirectory(at: root.appendingPathComponent("Library/Caches/Elvora/Victory"),
                                   withIntermediateDirectories: true)
        try manager.createSymbolicLink(at: cache.layout.titleRoot, withDestinationURL: outside)

        XCTAssertThrowsError(try cache.layout.quarantine()) { error in
            XCTAssertEqual(error as? VXCacheQuarantineError, .symbolicLink)
        }
        XCTAssertEqual(try Data(contentsOf: outsideIdentity.appendingPathComponent("cache/keep.bin")),
                       Data("outside".utf8))
    }

    func testQuarantineRefusesASymlinkedQuarantineRoot() throws {
        let cache = try context()
        try manager.createDirectory(at: cache.cacheURL, withIntermediateDirectories: true)
        try Data("cache".utf8).write(to: cache.cacheURL.appendingPathComponent("keep.bin"))
        let outside = root.appendingPathComponent("outside-quarantine")
        try manager.createDirectory(at: outside, withIntermediateDirectories: true)
        try manager.createSymbolicLink(at: cache.layout.quarantineRoot, withDestinationURL: outside)

        XCTAssertThrowsError(try cache.layout.quarantine()) { error in
            XCTAssertEqual(error as? VXCacheQuarantineError, .symbolicLink)
        }
        XCTAssertTrue(manager.fileExists(atPath: cache.cacheURL.appendingPathComponent("keep.bin").path))
    }

    func testQuarantineRefusesAnIdentitySymlink() throws {
        let context = try context()
        let outside = root.appendingPathComponent("outside")
        try manager.createDirectory(at: outside, withIntermediateDirectories: true)
        try Data("outside".utf8).write(to: outside.appendingPathComponent("keep.txt"))
        try manager.createDirectory(at: context.layout.titleRoot, withIntermediateDirectories: true)
        try manager.createSymbolicLink(at: context.layout.identityRoot, withDestinationURL: outside)

        XCTAssertThrowsError(try context.layout.quarantine()) { error in
            XCTAssertEqual(error as? VXCacheQuarantineError, .symbolicLink)
        }
        XCTAssertEqual(try Data(contentsOf: outside.appendingPathComponent("keep.txt")), Data("outside".utf8))
    }

    func testADataDirectoryInsideTheCacheIsRefused() throws {
        let cache = try context()
        XCTAssertThrowsError(try VXLaunchEnvironment.validate(cache, environment: [
            "VICTORY_DATA_DIR": cache.cacheURL.path,
        ])) { error in
            XCTAssertEqual(error as? VXLaunchEnvironmentError, .dataInsideCache(cache.cacheURL.path))
        }
        XCTAssertThrowsError(try VXLaunchEnvironment.validate(cache, environment: [
            "VICTORY_DATA_DIR": cache.layout.windowsCachePath + "\\saves",
        ]))
        XCTAssertNoThrow(try VXLaunchEnvironment.validate(cache, environment: [
            "VICTORY_DATA_DIR": "/saves",
        ]))
    }

    func testTheLaunchEnvironmentSetsTheCacheButNotTheDataDirectory() throws {
        let cache = try context()
        var environment = ["VICTORY_DATA_DIR": "/saves", "KEEP": "1"]
        VXLaunchEnvironment.apply(cache, to: &environment)
        XCTAssertEqual(environment["VICTORY_CACHE_DIR"], cache.layout.windowsCachePath)
        XCTAssertEqual(environment["VICTORY_DATA_DIR"], "/saves")
        XCTAssertEqual(environment["KEEP"], "1")

        var absent = [String: String]()
        VXLaunchEnvironment.apply(cache, to: &absent)
        XCTAssertNil(absent["VICTORY_DATA_DIR"])
    }

    func testTheDriverCacheIsSharedAndOutsideTheIdentity() throws {
        let cache = try context()
        XCTAssertTrue(cache.layout.driverCacheURL.path.hasSuffix("/d3dm/victory.exe"))
        XCTAssertFalse(cache.layout.driverCacheURL.path.hasPrefix(cache.layout.identityRoot.path))
    }

    func testFallbackLayoutKeepsSafePathsInsideHomeAndOutsideTheIdentity() throws {
        let cache = try context(titleID: "../../escape")
        let identity = cache.identity
        let fallback = VXCacheLayout.resolvedLayout(home: root,
                                                    titleID: "../../escape",
                                                    identity: identity,
                                                    driverCacheURL: nil) { nil }
        let normalizedRoot = root.standardizedFileURL
        let titleRoot = normalizedRoot.appendingPathComponent("Library/Caches/Elvora/Victory/escape",
                                                              isDirectory: true)
        let identityRoot = titleRoot.appendingPathComponent(identity.digest, isDirectory: true)
        let cacheURL = identityRoot.appendingPathComponent("cache", isDirectory: true)

        XCTAssertEqual(fallback.home, normalizedRoot)
        XCTAssertEqual(fallback.safeTitleID, "escape")
        XCTAssertEqual(fallback.titleRoot, titleRoot)
        XCTAssertEqual(fallback.identityRoot, identityRoot)
        XCTAssertEqual(fallback.cacheURL, cacheURL)
        XCTAssertEqual(fallback.quarantineRoot,
                       titleRoot.appendingPathComponent("quarantine", isDirectory: true))
        XCTAssertEqual(fallback.windowsCachePath,
                       "Z:" + cacheURL.path.replacingOccurrences(of: "/", with: "\\"))
        XCTAssertFalse(fallback.cacheURL.path.contains(".."))
        XCTAssertTrue(fallback.cacheURL.path.hasPrefix(normalizedRoot.path + "/"))
        XCTAssertTrue(fallback.driverCacheURL.path.hasSuffix("/d3dm/victory.exe"))
        XCTAssertFalse(fallback.driverCacheURL.path.hasPrefix(fallback.identityRoot.path))
    }

    func testFallbackLayoutIsUsedWhenTheRustResultIsMalformed() throws {
        let cache = try context(titleID: "PPSA01234")
        let fallback = VXCacheLayout.resolvedLayout(home: root,
                                                    titleID: "PPSA01234",
                                                    identity: cache.identity,
                                                    driverCacheURL: nil) {
            ["cacheURL": NSNull()]
        }
        XCTAssertEqual(fallback.cacheURL.path,
                       root.standardizedFileURL
                           .appendingPathComponent("Library/Caches/Elvora/Victory/PPSA01234/\(cache.identity.digest)/cache")
                           .path)
        XCTAssertEqual(fallback.titleID, "PPSA01234")
        XCTAssertTrue(fallback.windowsCachePath.hasPrefix("Z:"))
        XCTAssertFalse(fallback.driverCacheURL.path.hasPrefix(fallback.identityRoot.path))
    }

    func testFallbackLayoutMatchesRustForAnExecutableNameWithASpace() throws {
        let state = try VXCacheState.make(titleID: "PPSA01234", build: "01.002.000",
                                          source: game, runtime: runtime, host: "d3d12",
                                          d3dMetalVersion: "4.0b3", profile: profile,
                                          executableName: "My Game.exe", home: root)
        let fallback = VXCacheLayout.fallbackLayout(home: root,
                                                    titleID: "PPSA01234",
                                                    identity: state.identity)
        XCTAssertEqual(state.identity.executableName, "My Game.exe")
        XCTAssertTrue(fallback.driverCacheURL.path.hasSuffix("/d3dm/My Game.exe"))
        XCTAssertEqual(fallback.home.path, state.layout.home.path)
        XCTAssertEqual(fallback.safeTitleID, state.layout.safeTitleID)
        XCTAssertEqual(fallback.titleRoot.path, state.layout.titleRoot.path)
        XCTAssertEqual(fallback.identityRoot.path, state.layout.identityRoot.path)
        XCTAssertEqual(fallback.cacheURL.path, state.layout.cacheURL.path)
        XCTAssertEqual(fallback.quarantineRoot.path, state.layout.quarantineRoot.path)
        XCTAssertEqual(fallback.windowsCachePath, state.layout.windowsCachePath)
        XCTAssertEqual(fallback.driverCacheURL.path, state.layout.driverCacheURL.path)
    }

    func testFallbackLayoutHonorsAnExplicitDriverCacheAndSanitizesComponents() throws {
        let cache = try context(titleID: "../../escape")
        let identity = VXCacheIdentity(titleID: cache.identity.titleID,
                                       build: cache.identity.build,
                                       gameBytes: cache.identity.gameBytes,
                                       gameHash: cache.identity.gameHash,
                                       runtimeHash: cache.identity.runtimeHash,
                                       host: cache.identity.host,
                                       d3dMetalVersion: cache.identity.d3dMetalVersion,
                                       profileHash: cache.identity.profileHash,
                                       executableName: "../../escape.exe",
                                       driverIdentity: cache.identity.driverIdentity,
                                       digest: cache.identity.digest)
        let explicitDriver = root.appendingPathComponent("explicit-driver", isDirectory: true)
        let fallback = VXCacheLayout.fallbackLayout(home: root,
                                                    titleID: "../../escape",
                                                    identity: identity,
                                                    driverCacheURL: explicitDriver)
        XCTAssertEqual(fallback.driverCacheURL.path, explicitDriver.standardizedFileURL.path)
        XCTAssertEqual(fallback.cacheURL.path,
                       root.standardizedFileURL
                           .appendingPathComponent("Library/Caches/Elvora/Victory/escape/\(identity.digest)/cache")
                           .path)

        let defaultDriver = VXCacheLayout.fallbackLayout(home: root,
                                                         titleID: "../../escape",
                                                         identity: identity)
        XCTAssertTrue(defaultDriver.driverCacheURL.path.hasSuffix("/d3dm/escape.exe"))
        XCTAssertFalse(defaultDriver.driverCacheURL.path.contains(".."))
    }
}
