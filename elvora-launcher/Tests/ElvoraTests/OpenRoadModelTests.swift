@testable import Elvora
import ElvoraCore
import AppKit
import XCTest

@MainActor
final class OpenRoadModelTests: XCTestCase {
    func testBuiltInTitleIsInstalledAndHasNoDiskRoot() throws {
        let model = try LauncherFixture.model()
        let game = Game.openRoad
        XCTAssertEqual(model.state(of: game), .installed(outdated: false))
        XCTAssertNil(model.root(of: game))
        XCTAssertNil(model.gameFolder(game))
        model.selected = 0
        model.preview(games: GameLibrary.withBuiltIn(model.games), root: try XCTUnwrap(model.root(of: model.games[0])))
        XCTAssertEqual(model.games.first, game)
        model.measureSelected()
        XCTAssertNil(model.sizes[game.id])
    }

    func testGamePanelHasNoPS5InstallUpdateOrTrophyRows() throws {
        let model = try LauncherFixture.model()
        let root = try XCTUnwrap(model.root(of: model.games[0]))
        model.preview(games: GameLibrary.withBuiltIn(GameLibrary.scan(root)), root: root)
        model.selected = 0
        model.open(.gameSettings)
        let rows = try XCTUnwrap(model.panelCategories().first?.rows)
        let ids = Set(rows.map(\.id))
        XCTAssertTrue(ids.contains("controls"))
        for forbidden in ["uninstall", "deleteGame", "addUpdate", "trophies", "reinstall", "backup", "restore", "resolution", "frameGeneration"] {
            XCTAssertFalse(ids.contains(forbidden), "unexpected PS5 row \(forbidden)")
        }
    }

    func testEmptyLibraryStillShowsTheBuiltInTitle() throws {
        _ = NSApplication.shared
        T.texts = T.load([T.sourceFolder])
        var preferences = Preferences()
        preferences.onboarded = true
        preferences.libraryFolders = []
        let model = AppModel(preferences: preferences)
        model.rescan()
        XCTAssertEqual(model.games, [Game.openRoad])
        XCTAssertEqual(model.state(of: Game.openRoad), .installed(outdated: false))
    }
}
