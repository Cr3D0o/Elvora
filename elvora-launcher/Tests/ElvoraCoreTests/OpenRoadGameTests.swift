import Foundation
import XCTest
@testable import ElvoraCore

final class OpenRoadGameTests: XCTestCase {
    private var root: URL!

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent("OpenRoadTests-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(at: root)
    }

    private func executable(_ relative: String) throws -> URL {
        let url = root.appendingPathComponent(relative)
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("#!/bin/sh\nexit 0\n".utf8).write(to: url)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
        return url
    }

    func testBuiltInRecordIsNativeAndAlwaysFirst() {
        let game = Game.openRoad
        XCTAssertEqual(game.name, "Elvora: Open Road")
        XCTAssertEqual(game.version, "1.0")
        XCTAssertEqual(game.titleID, "ELVORAORIGINAL")
        XCTAssertEqual(game.executable, .native)
        XCTAssertNil(game.xbox)
        XCTAssertEqual(game.id, Game.openRoadID)
        XCTAssertEqual(game.bundleIdentifier, "org.elvora.elvoraoriginal")

        let disk = Game(folder: root.appendingPathComponent("PPSA00001"), titleID: "PPSA00001", name: "A Game", version: "1.0",
                        icon: nil, background: nil, music: nil, executable: .elf)
        let merged = GameLibrary.withBuiltIn([disk])
        XCTAssertEqual(merged.map(\.id), [game.id, disk.id])
        XCTAssertEqual(GameLibrary.withBuiltIn(merged).map(\.id), [game.id, disk.id], "never duplicated")
    }

    func testLibraryTrackerDoesNotAnnounceTheBuiltInGame() {
        var tracker = LibraryTracker()
        let initial = GameLibrary.withBuiltIn([])
        XCTAssertEqual(tracker.update(initial), [])
        XCTAssertEqual(tracker.update(initial), [])
        let disk = Game(folder: root.appendingPathComponent("PPSA00002"), titleID: "PPSA00002", name: "New", version: "1.0",
                        icon: nil, background: nil, music: nil, executable: .elf)
        let added = tracker.update(GameLibrary.withBuiltIn([disk]))
        XCTAssertEqual(added.map(\.titleID), ["PPSA00002"])
    }

    func testLocateUsesEnvironmentOverrideFirst() throws {
        let binary = try executable("custom/elvora-openroad")
        let found = OpenRoadGame.locate(environment: ["ELVORA_OPENROAD": binary.path],
                                        bundleResourceURL: nil, executableURL: nil, sourceRoot: root)
        XCTAssertEqual(found?.standardizedFileURL.path, binary.standardizedFileURL.path)
    }

    func testLocateFindsSourceCheckoutBinary() throws {
        let binary = try executable("rust/target/release/elvora-openroad")
        let found = OpenRoadGame.locate(environment: [:], bundleResourceURL: root.appendingPathComponent("Resources"),
                                        executableURL: nil, sourceRoot: root)
        XCTAssertEqual(found?.standardizedFileURL.path, binary.standardizedFileURL.path)
    }

    func testLaunchBundlePrefersPackagedApp() throws {
        let binary = try executable("Resources/Elvora Open Road.app/Contents/MacOS/elvora-openroad")
        let bundle = binary.deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let found = OpenRoadGame.locateAppBundle(environment: [:], bundleResourceURL: root.appendingPathComponent("Resources"),
                                                 executableURL: nil, sourceRoot: root)
        XCTAssertEqual(found?.standardizedFileURL.path, bundle.standardizedFileURL.path)
    }

    func testPrepareLaunchBundleCopiesBinaryAndWritesPlist() throws {
        let binary = try executable("bin/elvora-openroad")
        let cache = root.appendingPathComponent("cache", isDirectory: true)
        let app = try OpenRoadGame.prepareLaunchBundle(executable: binary, in: cache)
        XCTAssertEqual(app.lastPathComponent, "Elvora Open Road.app")
        let copied = app.appendingPathComponent("Contents/MacOS/elvora-openroad")
        XCTAssertTrue(FileManager.default.isExecutableFile(atPath: copied.path))
        XCTAssertEqual(try Data(contentsOf: copied), try Data(contentsOf: binary))
        let data = try Data(contentsOf: app.appendingPathComponent("Contents/Info.plist"))
        let plist = try XCTUnwrap(PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any])
        XCTAssertEqual(plist["CFBundleIdentifier"] as? String, "org.elvora.openroad")
        XCTAssertEqual(plist["CFBundleExecutable"] as? String, "elvora-openroad")
        XCTAssertEqual(plist["CFBundleName"] as? String, "Elvora: Open Road")
        XCTAssertEqual(plist["CFBundleShortVersionString"] as? String, "1.0")
        XCTAssertEqual(plist["LSMinimumSystemVersion"] as? String, "14.0")
        XCTAssertEqual(try OpenRoadGame.prepareLaunchBundle(executable: binary, in: cache).path, app.path)
    }

    func testLaunchBundleFallsBackToCachedWrapper() throws {
        let binary = try executable("bin/elvora-openroad")
        let cache = root.appendingPathComponent("cache", isDirectory: true)
        let app = try OpenRoadGame.launchBundle(environment: ["ELVORA_OPENROAD": binary.path],
                                                bundleResourceURL: nil, executableURL: nil,
                                                sourceRoot: root, cacheFolder: cache)
        XCTAssertEqual(app.lastPathComponent, "Elvora Open Road.app")
        XCTAssertTrue(FileManager.default.isExecutableFile(atPath: app.appendingPathComponent("Contents/MacOS/elvora-openroad").path))
    }
}
