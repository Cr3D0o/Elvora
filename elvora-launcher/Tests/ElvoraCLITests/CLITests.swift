import XCTest
@testable import ElvoraCLI
@testable import ElvoraCore

final class CLITests: XCTestCase {
    func testControlFrameRoundTripAndDeadline() throws {
        var pair: [Int32] = [0, 0]
        XCTAssertEqual(socketpair(AF_UNIX, SOCK_STREAM, 0, &pair), 0)
        defer { close(pair[0]); close(pair[1]) }
        let payload = Data("{\"protocolVersion\":1,\"action\":\"status\"}".utf8)
        XCTAssertTrue(AppControlProtocol.writeFrame(pair[0], payload, timeout: 1))
        XCTAssertEqual(AppControlProtocol.readFrame(pair[1], timeout: 1), payload)
        let started = Date()
        XCTAssertNil(AppControlProtocol.readFrame(pair[1], timeout: 0.2))
        XCTAssertLessThan(Date().timeIntervalSince(started), 1.5)
    }

    func testParsesOptionsAndPositionals() throws {
        let parsed = try ParsedArguments(["game", "launch", "PPSA00001", "--json", "--timeout", "12", "--start-app"])
        XCTAssertEqual(parsed.positionals, ["game", "launch", "PPSA00001"])
        XCTAssertTrue(parsed.has("json"))
        XCTAssertTrue(parsed.has("start-app"))
        XCTAssertEqual(parsed.timeout, 12)
    }

    func testRejectsUnknownOption() {
        XCTAssertThrowsError(try ParsedArguments(["status", "--not-real"])) { error in
            XCTAssertEqual((error as? CLIError)?.code, "INVALID_ARGUMENTS")
        }
    }

    func testCommandAliasesResolveToCanonicalCommand() throws {
        XCTAssertEqual(try CLICommandSpec.match(["games", "list"]).spec.name, "games list")
        XCTAssertEqual(try CLICommandSpec.match(["launch", "PPSA00001"]).spec.name, "game launch")
        XCTAssertEqual(try CLICommandSpec.match(["unlock", "PPSA00001"]).spec.name, "install")
        XCTAssertEqual(try CLICommandSpec.match(["diagnostics"]).spec.name, "diagnostics health")
        XCTAssertEqual(try CLICommandSpec.match(["compatibility", "report", "PPSA00001"]).spec.name, "compatibility check")
        XCTAssertEqual(try CLICommandSpec.match(["performance", "compare", "checkout-default", "16gb"]).spec.name, "performance compare")
        XCTAssertEqual(try CLICommandSpec.match(["performance", "compare", "run-a", "run-b", "--vx"]).spec.name, "performance compare")
        XCTAssertEqual(try CLICommandSpec.match(["performance", "inspect", "run-a"]).spec.name, "performance inspect")
        XCTAssertEqual(try CLICommandSpec.match(["performance", "export", "run-a", "--file", "/tmp/run.json"]).spec.name, "performance export")
        XCTAssertEqual(try CLICommandSpec.match(["performance", "list", "--vx"]).spec.name, "performance list")
    }

    func testStaticCompatibilityNeverTurnsAnEmptyBlockerListIntoSuccess() {
        XCTAssertEqual(CompatibilityStatus.fromStaticChecks(blockers: []), .notTested)
        XCTAssertEqual(CompatibilityStatus.fromStaticChecks(blockers: ["missing executable"]), .unsupported)
        XCTAssertFalse(CompatibilityStatus.fromStaticChecks(blockers: []).isSuccess)
        XCTAssertTrue(CompatibilityStatus.fullySupported.isSuccess)
    }

    func testCompatibilityStatusLabelsAreStableAndOnlyFullSupportSucceeds() {
        XCTAssertEqual(CompatibilityStatus.fullySupported.rawValue, "fully_supported")
        XCTAssertEqual(CompatibilityStatus.partiallySupported.rawValue, "partially_supported")
        XCTAssertEqual(CompatibilityStatus.unsupported.rawValue, "unsupported")
        XCTAssertEqual(CompatibilityStatus.notTested.rawValue, "not_tested")
        XCTAssertEqual(CompatibilityStatus.fullySupported.label, "Fully supported")
        XCTAssertEqual(CompatibilityStatus.partiallySupported.label, "Partially supported")
        XCTAssertEqual(CompatibilityStatus.unsupported.label, "Unsupported")
        XCTAssertEqual(CompatibilityStatus.notTested.label, "Not tested")
        XCTAssertTrue(CompatibilityStatus.fullySupported.isSuccess)
        XCTAssertFalse(CompatibilityStatus.partiallySupported.isSuccess)
        XCTAssertFalse(CompatibilityStatus.unsupported.isSuccess)
        XCTAssertFalse(CompatibilityStatus.notTested.isSuccess)
    }

    func testCompatibilityReportsExposeTheFourStateFields() throws {
        let compatibility = try XCTUnwrap(commandOutputSchema("compatibility check")["data"] as? [String: Any])
        let keys = try XCTUnwrap(compatibility["keys"] as? [String])
        for key in ["compatible", "tested", "status", "status_label"] {
            XCTAssertTrue(keys.contains(key), key)
        }
        let test = try XCTUnwrap(commandOutputSchema("game test")["data"] as? [String: Any])
        let testKeys = try XCTUnwrap(test["keys"] as? [String])
        for key in ["compatible", "tested", "status", "status_label"] {
            XCTAssertTrue(testKeys.contains(key), key)
        }
        XCTAssertFalse(testKeys.contains("ready"), "game test must not expose a ready success signal")
    }

    func testCompatibilityCommandsCannotReportAFailedStaticGameAsSuccess() throws {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("elvora-compat-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let game = Game(folder: root, titleID: "PPSA00001", name: "Synthetic", version: "1.0",
                        icon: nil, background: nil, music: nil, executable: .elf)
        let library = LibraryView(games: [game], roots: [game.id: root], folders: [],
                                  incomplete: [], source: "test")
        let compatibilityContext = Context(
            options: try ParsedArguments(["compatibility", "check", "PPSA00001", "--json"]),
            command: "compatibility check", arguments: ["PPSA00001"], started: Date())
        let compatibilityReport = try compatibility(context: compatibilityContext, library: library)
        let compatibilityData = try XCTUnwrap(compatibilityReport.data as? [String: Any])
        XCTAssertEqual(compatibilityData["compatible"] as? Bool, false)
        XCTAssertEqual(compatibilityData["tested"] as? Bool, false)
        XCTAssertEqual(compatibilityData["status"] as? String, "unsupported")
        XCTAssertEqual(compatibilityData["status_label"] as? String, "Unsupported")
        XCTAssertEqual(compatibilityReport.exit, 6)

        let testContext = Context(
            options: try ParsedArguments(["game", "test", "PPSA00001", "--json"]),
            command: "game test", arguments: ["PPSA00001"], started: Date())
        let testReport = try gameTest(context: testContext, library: library)
        let testData = try XCTUnwrap(testReport.data as? [String: Any])
        XCTAssertNil(testData["ready"])
        XCTAssertEqual(testData["compatible"] as? Bool, false)
        XCTAssertEqual(testData["tested"] as? Bool, false)
        XCTAssertEqual(testData["status"] as? String, "unsupported")
        XCTAssertEqual(testReport.exit, 6)
    }

    func testUnknownCommandIsInvalidArguments() {
        XCTAssertThrowsError(try CLICommandSpec.match(["not-a-command"])) { error in
            XCTAssertEqual((error as? CLIError)?.exit, 2)
        }
    }

    func testSchemaHasUsageAndTruthfulGUIRequirements() {
        XCTAssertGreaterThan(CLICommandSpec.specs.count, 40)
        for spec in CLICommandSpec.specs {
            XCTAssertFalse(spec.usage.isEmpty, spec.name)
            XCTAssertFalse(spec.summary.isEmpty, spec.name)
        }
        XCTAssertTrue(CLICommandSpec.find(["status"])?.readOnly == true)
        XCTAssertTrue(CLICommandSpec.find(["install"])?.confirmation == true)
        XCTAssertTrue(CLICommandSpec.find(["game", "launch"])?.requiresGUI == true)
    }

    func testJSONSafeConvertsFoundationValuesAndDictionaryKeys() throws {
        let url = URL(fileURLWithPath: "/tmp/elvora")
        let date = Date(timeIntervalSince1970: 0)
        let value: [String: Any] = ["url": url, "date": date, "map": [0: "success", 11: "still running"], "null": NSNull()]
        let safe = jsonSafe(value)
        XCTAssertTrue(JSONSerialization.isValidJSONObject(safe))
        let data = try JSONSerialization.data(withJSONObject: safe)
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(object["url"] as? String, "/tmp/elvora")
        XCTAssertNotNil(object["date"] as? String)
        XCTAssertEqual((object["map"] as? [String: Any])?["11"] as? String, "still running")
        let numbers = jsonSafe(["theme": 0, "enabled": false] as [String: Any])
        let numberObject = try XCTUnwrap(numbers as? [String: Any])
        let encoded = try JSONSerialization.data(withJSONObject: numberObject)
        let decoded = try XCTUnwrap(JSONSerialization.jsonObject(with: encoded) as? [String: Any])
        XCTAssertEqual(decoded["theme"] as? Int, 0)
        XCTAssertEqual(decoded["enabled"] as? Bool, false)
    }

    func testEnvelopeCarriesCommandVersionAndError() {
        let envelope = makeEnvelope(command: "game launch", data: ["state": "request_accepted"], error: nil, started: Date(), gui: nil, verbose: false)
        XCTAssertEqual(envelope["success"] as? Bool, true)
        XCTAssertEqual(envelope["command"] as? String, "game launch")
        XCTAssertEqual((envelope["metadata"] as? [String: Any])?["schema_version"] as? Int, 1)
        let error = makeEnvelope(command: "games list", data: nil, error: CLIError("GAME_NOT_FOUND", "missing", exit: 3), started: Date(), gui: nil, verbose: false)
        XCTAssertEqual(error["success"] as? Bool, false)
        XCTAssertEqual((error["error"] as? [String: Any])?["code"] as? String, "GAME_NOT_FOUND")
    }

    func testBoundedJobFailureCarriesAnErrorEnvelopeAndGeneralExit() {
        let outcome = boundedJobOutcome(data: ["partial": true], human: "job output",
                                        succeeded: false,
                                        failure: "The runtime did not report ledger v2.")
        XCTAssertNotNil(outcome.error)
        XCTAssertEqual(outcome.error?.code, "JOB_FAILED")
        XCTAssertEqual(outcome.error?.exit, 1)
        XCTAssertEqual(outcome.exit, 1)
        XCTAssertEqual(outcome.human, "job output")
        XCTAssertNotNil(outcome.data)
    }

    func testBoundedJobTimeoutKeepsTheTimeoutCodeAndExitSeven() {
        let outcome = boundedJobOutcome(data: [:], human: "timed out", succeeded: false,
                                        failure: "The host prebuild exceeded 30 seconds.")
        XCTAssertEqual(outcome.error?.code, "TIMEOUT")
        XCTAssertEqual(outcome.error?.exit, 7)
        XCTAssertEqual(outcome.exit, 7)
    }

    func testSettingsParsingRejectsOutOfRangeAndUnknownChoices() throws {
        let theme = try XCTUnwrap(SettingsCatalogue.find("theme"))
        XCTAssertEqual(try SettingsCatalogue.parse("aurora", as: theme) as? Int, 1)
        XCTAssertEqual(try SettingsCatalogue.parse("1", as: theme) as? Int, 1)
        XCTAssertThrowsError(try SettingsCatalogue.parse("not-a-theme", as: theme))
        let volume = try XCTUnwrap(SettingsCatalogue.find("musicVolume"))
        XCTAssertEqual(try SettingsCatalogue.parse("55", as: volume) as? Int, 55)
        XCTAssertThrowsError(try SettingsCatalogue.parse("101", as: volume))
        let bool = try XCTUnwrap(SettingsCatalogue.find("sounds"))
        XCTAssertEqual(try SettingsCatalogue.parse("false", as: bool) as? Bool, false)
        XCTAssertFalse(SettingsCatalogue.documentProblems(in: ["theme": 0, "games": "broken"]).isEmpty)
        XCTAssertTrue(SettingsCatalogue.documentProblems(in: ["theme": 0, "games": [:]]).isEmpty)
    }

    func testMomentParsesDurationsAndISO8601() throws {
        let now = Date()
        let duration = try parseMoment("30m")
        XCTAssertEqual(duration.timeIntervalSince(now), -1800, accuracy: 5)
        XCTAssertNoThrow(try parseMoment("2026-01-01T10:00:00Z"))
        XCTAssertThrowsError(try parseMoment("yesterday"))
    }

    func testCapabilityMetadataMatchesImplementedOptions() {
        let unwrap = CLICommandSpec.find(["backend", "unwrap-self"])
        XCTAssertEqual(unwrap?.confirmation, true)
        XCTAssertEqual(unwrap?.options.contains { $0.name == "yes" }, true)
        let launch = CLICommandSpec.find(["game", "launch"])
        XCTAssertEqual(launch?.options.contains { $0.name == "background" }, true)
        let install = CLICommandSpec.find(["install"])
        XCTAssertEqual(install?.asynchronous, true)
        XCTAssertEqual(install?.options.contains { $0.name == "dry-run" }, true)
        let schema = commandOutputSchema("install")["data"] as? [String: Any]
        XCTAssertEqual((schema?["keys"] as? [String])?.contains("dry_run"), true)
        let launchSchema = commandOutputSchema("game launch")["data"] as? [String: Any]
        XCTAssertEqual((launchSchema?["keys"] as? [String])?.contains("background"), true)
    }

    func testUnconfirmedLauncherExitIsNotCalledACrash() {
        let unexplained = LauncherProblem(kind: .crash, at: Date(), version: "0.1.9", platform: "macOS", error: LauncherHealth.noMacOSReport)
        XCTAssertFalse(unexplained.confirmedCrash)
        let reported = LauncherProblem(kind: .crash, at: Date(), version: "0.1.9", platform: "macOS", error: "macOS crash report (a.ips): Exception: SIGSEGV")
        XCTAssertTrue(reported.confirmedCrash)
        let hang = LauncherProblem(kind: .hang, at: Date(), version: "0.1.9", platform: "macOS", stalledMs: 6000)
        XCTAssertFalse(hang.confirmedCrash)
    }

    func testOutputWritesHumanAndJSONFilesWithParents() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("elvora-output-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: root) }
        let humanPath = root.appendingPathComponent("human/report.txt").path
        let human = Context(options: try ParsedArguments(["status", "--quiet", "--output", humanPath]),
                            command: "status", arguments: [], started: Date())
        _ = try output(CLIOutcome(data: ["ok": true], human: "hello"), context: human)
        XCTAssertEqual(try String(contentsOfFile: humanPath, encoding: .utf8), "hello")

        let jsonPath = root.appendingPathComponent("json/report.json").path
        let json = Context(options: try ParsedArguments(["status", "--json", "--output", jsonPath]),
                           command: "status", arguments: [], started: Date())
        _ = try output(CLIOutcome(data: ["ok": true], human: "hello"), context: json)
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: URL(fileURLWithPath: jsonPath))) as? [String: Any])
        XCTAssertEqual(object["success"] as? Bool, true)
        XCTAssertEqual((object["data"] as? [String: Any])?["ok"] as? Bool, true)
    }

    func testTextOutputCreatesParents() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("elvora-write-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: root) }
        let target = root.appendingPathComponent("nested/report.txt")
        try writeText("hello", to: target.path)
        XCTAssertEqual(try String(contentsOf: target, encoding: .utf8), "hello")
    }

    func testFollowReaderEmitsOnlyAppendedCompleteLines() throws {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("elvora-follow-\(UUID().uuidString).log")
        defer { try? FileManager.default.removeItem(at: url) }
        try "one\n".write(to: url, atomically: true, encoding: .utf8)
        var buffer = ""
        var offset: UInt64 = 0
        var result = readAppendedLogLines(url, offset: offset, buffer: &buffer)
        XCTAssertEqual(result.lines, ["one"])
        offset = result.offset
        if let handle = try? FileHandle(forWritingTo: url) {
            try handle.seekToEnd(); handle.write(Data("two\nthree".utf8)); try handle.close()
        }
        result = readAppendedLogLines(url, offset: offset, buffer: &buffer)
        XCTAssertEqual(result.lines, ["two"])
        XCTAssertEqual(buffer, "three")
        offset = result.offset
        if let handle = try? FileHandle(forWritingTo: url) {
            try handle.seekToEnd(); handle.write(Data("\nfour\n".utf8)); try handle.close()
        }
        result = readAppendedLogLines(url, offset: offset, buffer: &buffer)
        XCTAssertEqual(result.lines, ["three", "four"])
        XCTAssertEqual(buffer, "")
    }

    func testOperationLogFiltersApplyTextLevelAndTime() {
        let now = Date()
        let entries = [
            LogLine(source: "operation", file: "/tmp/op.log", titleID: "PPSA00001", timestamp: now, level: "error", message: "disk full"),
            LogLine(source: "operation", file: "/tmp/op.log", titleID: "PPSA00001", timestamp: now, level: "info", message: "started"),
            LogLine(source: "operation", file: "/tmp/op.log", titleID: "PPSA00001", timestamp: nil, level: "info", message: "worker output"),
        ]
        XCTAssertEqual(applyLogFilters(entries, filter: "disk", level: nil, since: nil, until: nil).count, 1)
        XCTAssertEqual(applyLogFilters(entries, filter: nil, level: "info", since: nil, until: nil).count, 2)
        XCTAssertEqual(applyLogFilters(entries, filter: nil, level: nil, since: now.addingTimeInterval(-1), until: nil).count, 2,
                       "untimed operation lines cannot claim to match a time window")
    }

    func testOperationLogTailIsBounded() throws {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("elvora-log-tail-\(UUID().uuidString).log")
        defer { try? FileManager.default.removeItem(at: url) }
        let body = (0..<2000).map { "line-\($0)-" + String(repeating: "a", count: 100) }.joined(separator: "\n")
        try body.write(to: url, atomically: true, encoding: .utf8)
        let tail = try XCTUnwrap(readLogTail(url, maxBytes: 1024))
        XCTAssertLessThan(tail.utf8.count, 1200)
        XCTAssertTrue(tail.hasPrefix("line-"), "the partial first line should be dropped")
        XCTAssertTrue(tail.contains("line-1999-"))
    }

    func testDiagnosticRedactionHidesPathRoots() {
        XCTAssertEqual(redactedText("/Volumes/T7 Shield/PS5/GTA5"), "<volume>/PS5/GTA5")
        XCTAssertEqual(redactedText("\(NSHomeDirectory())/Games"), "~/Games")
        let value = redactedDiagnostic(["folder": "/Volumes/T7 Shield/PS5/GTA5", "log": "read /Volumes/T7 Shield/PS5/GTA5/eboot.bin"])
        let object = value as? [String: Any]
        XCTAssertEqual(object?["folder"] as? String, "…/GTA5")
        XCTAssertEqual(object?["log"] as? String, "read <volume>/PS5/GTA5/eboot.bin")
    }

    func testExitCodeMappingIsStable() {
        XCTAssertEqual(CLIError.invalidArguments("x").exit, 2)
        XCTAssertEqual(CLIError.notFound("x").exit, 3)
        XCTAssertEqual(CLIError.unsupported("x").exit, 4)
        XCTAssertEqual(CLIError.compatibility("x").exit, 6)
        XCTAssertEqual(CLIError.timeout("x").exit, 7)
        XCTAssertEqual(CLIError.appUnavailable("x").exit, 10)
        XCTAssertEqual(CLIError.stillRunning("x").exit, 11)
    }
}