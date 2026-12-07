@testable import Elvora
import ElvoraCore
import XCTest

/// Elvora ships one language file: English. These tests keep l10n/en.json in step with the keys
/// the code reads and check that no other launcher language is exposed.
final class LanguageCheckTests: XCTestCase {
    let folder = T.sourceFolder

    override func setUp() {
        T.texts = T.load([T.sourceFolder])
    }

    func file(_ code: String) throws -> LanguageFile {
        try LanguageFiles.parse(Data(contentsOf: folder.appendingPathComponent("\(code).json")), code: code)
    }

    func testTheOnlyLanguageFileIsEnglish() throws {
        let codes = try FileManager.default.contentsOfDirectory(atPath: folder.path)
            .filter { $0.hasSuffix(".json") }
            .map { String($0.dropLast(5)) }
            .sorted()
        XCTAssertEqual(codes, ["en"])
        XCTAssertEqual(Language.english.rawValue, "en")
        XCTAssertEqual(Language.english.consoleLanguage, 1)
        XCTAssertEqual(Language.english.locale.identifier, "en_US")
    }

    /// VX is now only the legacy code prefix. A future UI edit must not reintroduce it as the
    /// Xbox product name; every localized value can be checked cheaply.
    func testNoEnglishTextStillNamesTheOldXboxIdentity() throws {
        let english = try file("en").texts
        for (key, value) in english {
            XCTAssertFalse(value.contains("VX"), "\(key) still names the old VX identity")
        }
    }

    func testEnglishFilePassesTheCheck() throws {
        let english = try file("en").texts
        let data = try Data(contentsOf: folder.appendingPathComponent("en.json"))
        guard let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            return XCTFail("en.json is not one JSON object: { \"key\": \"text\", ... }")
        }
        XCTAssertNil(object[LanguageFiles.legacyMeta], "en.json has the old \"@meta\" object")
        XCTAssertFalse((object[LanguageFiles.nameKey] as? String ?? "x").trimmingCharacters(in: .whitespaces).isEmpty,
                       "en.json: \"\(LanguageFiles.nameKey)\" cannot be empty")
        for (key, value) in object where !(value is String) {
            XCTFail("en.json: \"\(key)\" has to be a text in quotes")
        }
        XCTAssertGreaterThan(english.count, 500, "en.json carries the launcher texts")
        for problem in LanguageFiles.problems(try file("en"), english: english) { XCTFail(problem) }
    }

    func testEnglishHasEveryKeyTheCodeUsesAndNoOther() throws {
        let english = try file("en").texts
        let used = Set(T.codeKeys + [LanguageFiles.nameKey])
        XCTAssertEqual(used.subtracting(english.keys).sorted(), [], "keys the code uses that en.json lacks")
        XCTAssertEqual(Set(english.keys).subtracting(used).sorted(), [], "keys of en.json no code uses")
        XCTAssertEqual(T.codeKeys.count + 1, used.count, "two code keys share one JSON key")
    }

    /// A texts enum the list in T.codeKeys does not name would escape the check above.
    func testCodeKeysNamesEveryTextsEnum() throws {
        let sources = folder.deletingLastPathComponent().appendingPathComponent("Sources/Elvora")
        var enums = 0
        for name in try FileManager.default.contentsOfDirectory(atPath: sources.path) where name.hasSuffix(".swift") {
            let text = try String(contentsOf: sources.appendingPathComponent(name), encoding: .utf8)
            enums += text.components(separatedBy: "    enum Key: String, CaseIterable {").count - 1
        }
        let localization = try String(contentsOf: sources.appendingPathComponent("Localization.swift"), encoding: .utf8)
        let listed = localization.components(separatedBy: ".Key.allCases.map(\\.rawValue)").count - 1
        XCTAssertEqual(enums, listed)
    }

    func testFormatsFillTheirEnglishArguments() {
        XCTAssertEqual(T.format(.profileHoursMinutes, 2, 5), "2 h 5 min")
        XCTAssertEqual(TP.format(.battery, 80), "80%")
        XCTAssertEqual(TL.format(.levelNext, "1,200", 7), "1,200 points to level 7")
        XCTAssertEqual(T.text(.accentMint), "Mint")
        // One player in the singular, as on Windows and Linux.
        XCTAssertEqual(TS.format(.boardPlayersOne, 1), "1 player")
        XCTAssertEqual(TS.format(.boardPlayers, 2), "2 players")
        XCTAssertEqual(FP.format(.playersOne, 1), "1 player on Elvora")
        XCTAssertEqual(T.format(.gamePlayersOne, 1, 1), "1 of 1 player")
        XCTAssertEqual(T.locale.identifier, "en_US")
    }

    func testAGameReadyWithoutSomeFilesSaysSoInOneShortSentenceWithoutTheFiles() {
        XCTAssertNil(AppModel.leftOutText("Orbit Runner", []))
        XCTAssertEqual(
            AppModel.leftOutText("Orbit Runner", [
                LeftOutModule("sce_module/libSceNpCppWebApi.prx", .notRelinked, "bad"),
                LeftOutModule("sce_module/libSceNpWebApi.prx", .notRelinked, "bad"),
            ]),
            "Orbit Runner is ready. A few of its files could not be converted and were left out."
        )
        XCTAssertEqual(
            AppModel.leftOutText("Orbit Runner", [
                LeftOutModule("sce_module/libSceNpCppWebApi.prx", .notRelinked),
                LeftOutModule("sce_module/libSceFace.prx", .encrypted),
            ]),
            "Orbit Runner is ready, but some of its files are encrypted in the dump. If it does not start, dump it again."
        )
        XCTAssertEqual(
            AppModel.leftOutText("Gran Turismo 7", [LeftOutModule("sce_module/pdiWheel_0.prx", .encrypted)]),
            "Gran Turismo 7 is ready, but some of its files are encrypted in the dump. If it does not start, dump it again."
        )
    }
}
