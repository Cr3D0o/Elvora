@testable import Elvora
import ElvoraCore
import XCTest

/// Settings rows the Mac launcher took over from the original launcher: the launcher volume, the phone
/// server's switch, menu music without a theme, the talk key, and why upstream's engine is not
/// offered here.
@MainActor
final class DesktopParityTests: XCTestCase {
    func row(_ rows: [PanelRow], _ id: String) throws -> PanelRow { try XCTUnwrap(rows.first { $0.id == id }, "no row \(id)") }

    func rows(_ model: AppModel, _ category: String) throws -> [PanelRow] {
        model.open(.settings)
        return try XCTUnwrap(model.panelCategories().first { $0.id == category }, "no category \(category)").rows
    }

    /// The panel's store read, done here so these synchronous layout tests can build rows from
    /// temporary stores instead of the profile on this Mac.
    func labSnapshot(_ store: PerformanceStore, titleID: String? = nil) -> PerformanceLabSnapshot {
        PerformanceLabSnapshot.read(
            titleID: titleID, hasXbox: false, cache: nil, live: nil, cacheApplied: nil, log: nil,
            performanceStore: store, tuningStore: VXTuningStore(folder: store.folder),
            evidenceArchive: VXEvidenceArchive(folder: store.folder.appendingPathComponent("vx-evidence", isDirectory: true)))
    }

    func testTheLauncherVolumeIsOverTheSoundsAndTheMusic() throws {
        let model = try LauncherFixture.model { $0.sounds = true }
        let behaviour = try rows(model, "behaviour")
        let ids = behaviour.filter { !$0.section }.map(\.id)
        XCTAssertEqual(Array(ids.prefix(3)), ["launcherVolume", "sounds", "music"])
        XCTAssertTrue(behaviour.contains { $0.section && $0.title == "Sound" }, "the sound settings have their heading")
        guard case .stepper(let value, let range, _, _, let set) = try row(behaviour, "launcherVolume").kind else { return XCTFail("not a stepper") }
        XCTAssertEqual(value, 100)
        XCTAssertEqual(range, 0...100)
        model.preferences.musicVolume = 60
        set(50)
        XCTAssertEqual(model.preferences.launcherVolume, 50)
        XCTAssertEqual(Sounds.shared.volume, 0.5, accuracy: 0.001)
        XCTAssertEqual(ThemeMusic.shared.volume, 0.3, accuracy: 0.001)
        set(0)
        XCTAssertFalse(Sounds.shared.enabled, "0 % is silent")
        set(100)
        XCTAssertNil(model.preferences.launcherVolume, "the default is not kept")
        XCTAssertTrue(Sounds.shared.enabled)
    }

    func testThePhoneServerCanBeTurnedOff() throws {
        let model = try LauncherFixture.model()
        let advanced = try rows(model, "advanced")
        guard case .toggle(let on, let set) = try row(advanced, "phoneServer").kind else { return XCTFail("not a toggle") }
        XCTAssertTrue(on)
        XCTAssertTrue(advanced.contains { $0.id == "browserPlay" })
        set(false)
        XCTAssertEqual(model.preferences.phoneServer, false)
        let off = try rows(model, "advanced")
        XCTAssertFalse(off.contains { $0.id == "browserPlay" }, "the browser pad needs the phone server")
        XCTAssertFalse(off.contains { $0.id == "phoneAddress" }, "no server, no address")
        model.setPhoneServer(true)
        XCTAssertNil(model.preferences.phoneServer)
    }

    func testMenuMusicNeedsNoTheme() throws {
        let model = try LauncherFixture.model()
        XCTAssertNotNil(try rows(model, "appearance").first { $0.id == "menuMusic" })
        XCTAssertFalse(try rows(model, "appearance").contains { $0.id == "menuMusicOff" })
        model.preferences.menuMusicFile = "/Music/Menu.m4a"
        let appearance = try rows(model, "appearance")
        XCTAssertEqual(try row(appearance, "menuMusic").detail, "Menu.m4a")
        guard case .action(_, let remove) = try row(appearance, "menuMusicOff").kind else { return XCTFail("not an action") }
        remove()
        XCTAssertNil(model.preferences.menuMusicFile)
    }

    func testTheTalkKeyIsChosenAndARefusedOneKeepsTheOld() throws {
        let model = try LauncherFixture.model()
        guard case .keys(let keys, false, _) = try row(model.voiceControlRows(), "voice-key").kind else { return XCTFail("not a key row") }
        XCTAssertEqual(keys, ["⌥V"])
        XCTAssertEqual(try row(model.voiceControlRows(), "voice-mic").detail, "⌥V turns the microphone on and off, in a game too.")
        model.chooseTalkKey(KeyChord(keyCode: 9, name: "V"))
        XCTAssertNil(model.preferences.talkKey, "a plain V would be taken from every app")
        model.chooseTalkKey(KeyChord(keyCode: 11, modifiers: .control, name: "B"))
        XCTAssertEqual(model.preferences.talkKey, KeyChord(keyCode: 11, modifiers: .control, name: "B"))
        XCTAssertEqual(try row(model.voiceControlRows(), "voice-mic").detail, "⌃B turns the microphone on and off, in a game too.")
        model.chooseTalkKey(TalkKey.standard)
        XCTAssertNil(model.preferences.talkKey, "back to ⌥V: nothing kept")
    }

    func testNoiseSuppressionSitsBesideTheMicrophoneOnByDefault() throws {
        let model = try LauncherFixture.model()
        let ids = model.voiceControlRows().map(\.id)
        XCTAssertEqual(try XCTUnwrap(ids.firstIndex(of: "voice-noise")), try XCTUnwrap(ids.firstIndex(of: "voice-mic")) + 1)
        guard case .toggle(true, let set) = try row(model.voiceControlRows(), "voice-noise").kind else { return XCTFail("not a switch, or not on") }
        XCTAssertEqual(try row(model.voiceControlRows(), "voice-noise").detail, "Background noise is filtered out of your microphone.")
        set(false)
        XCTAssertEqual(model.preferences.noiseSuppression, false)
        XCTAssertEqual(try row(model.voiceControlRows(), "voice-noise").detail, "Your microphone goes as it is: for music, or a quiet room.")
        XCTAssertTrue(AppModel.personalKeys.contains("noiseSuppression"))
    }

    func testThePublicProfileSwitchComesFirstInPrivacy() throws {
        let model = try LauncherFixture.model()
        model.togetherUser = TogetherUser(id: "u1", handle: "robin", displayName: "Robin", avatar: nil)
        model.previewOwnProfile(TogetherOwnProfile(handle: "robin", displayName: "Robin", bio: nil, avatar: nil, country: nil, handleChangeAt: nil, privacy: .standard))
        let ids = model.togetherRows().map(\.id)
        let open = try XCTUnwrap(ids.firstIndex(of: "privacy-public-profile"))
        XCTAssertEqual(open, try XCTUnwrap(ids.firstIndex(of: "together-privacy")) + 1)
        guard case .toggle(false, _) = try row(model.togetherRows(), "privacy-public-profile").kind else { return XCTFail("off for a new account") }
        XCTAssertTrue(try XCTUnwrap(row(model.togetherRows(), "privacy-public-profile").detail).hasSuffix(TChat.text(.publicProfileOffNote)))
        model.togetherProfile?.publicProfile = true
        XCTAssertEqual(try row(model.togetherRows(), "privacy-public-profile").detail, TChat.text(.publicProfileHint))
    }

    func testSettingsNamesArcaneForPlayStationAndTheNativeXboxLauncher() throws {
        let engine = try rows(try LauncherFixture.model(), "engine")
        XCTAssertEqual(engine.map(\.id), ["engineArcane", "engineVX", "engineToolkit"])
        XCTAssertEqual(try row(engine, "engineArcane").title, "ARCANE")
        XCTAssertEqual(try row(engine, "engineArcane").detail, TE.text(.engineArcaneDetail))
        XCTAssertEqual(try row(engine, "engineVX").title, "ARCANE · Xbox")
        XCTAssertEqual(try row(engine, "engineVX").detail, TE.text(.engineVXDetail))
        XCTAssertEqual(try row(engine, "engineToolkit").title, "Toolkit")
    }

    func testThePerformanceLabShowsNoMeasuredRunAndNamesBothEngines() throws {
        let model = try LauncherFixture.model()
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("Elvora-performance-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let rows = model.performanceRows(labSnapshot(PerformanceStore(folder: folder)))
                XCTAssertEqual(rows.map(\.id), ["performance-section", "performance-real", "performance-arcane", "performance-vx", "performance-vx-cache", "performance-models", "performance-gates", "performance-vx-tuning", "performance-vx-mode", "performance-vx-scene", "performance-vx-warmup", "performance-vx-lever", "performance-vx-pipeline-ahead", "performance-vx-lowdetail", "performance-vx-ladder", "performance-vx-governor", "performance-vx-ceiling", "performance-vx-reset", "performance-protocol"])
        XCTAssertTrue(try XCTUnwrap(row(rows, "performance-real").detail).contains("None recorded"))
        XCTAssertTrue(try row(rows, "performance-arcane").title.contains("ARCANE"))
        XCTAssertTrue(try row(rows, "performance-vx").title.contains("VORTEX"))
        XCTAssertTrue(try XCTUnwrap(row(rows, "performance-gates").detail).contains("50 techniques"))
    }

    func testThePerformanceLabShowsAPartialVortexHostCapture() throws {
        let model = try LauncherFixture.model()
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("Elvora-performance-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let store = PerformanceStore(folder: folder)
        let provenance = PerformanceProvenance(captureID: "token", engine: .vx, method: "vx-process-tree-ps",
                                                sampleIntervalSeconds: 2, frameMetricsAvailable: false)
        var capture = PerformanceCapture(fingerprint: PerformanceFingerprint(
            engine: .vx, titleID: "XBOX", gameBuild: "1.0", scene: "live-launch", input: "launcher",
            machine: "Mac14,2", os: "macOS 14"), profile: "checkout-default",
            source: .realOther, provenance: provenance)
        capture.record(atSeconds: 10, cpuPercent: 50, residentMB: 2_000)
        try store.save(capture.makeRun(warmupSeconds: 5, notes: "host only"))
        let rows = model.performanceRows(labSnapshot(store))
        XCTAssertTrue(try XCTUnwrap(row(rows, "performance-real").detail).contains("partial VORTEX host capture"))
        XCTAssertTrue(try XCTUnwrap(row(rows, "performance-gates").detail).contains("50 techniques"))
    }

    func testThePerformanceLabShowsAThreeRunComparisonWhenEvidenceExists() throws {
        let model = try LauncherFixture.model()
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("Elvora-performance-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let store = PerformanceStore(folder: folder)
        let fingerprint = PerformanceFingerprint(engine: .vx, titleID: "PPSA00001", gameBuild: "1.0",
                                                 scene: "same", input: "menu", machine: "Mac14,2", os: "macOS 14")
        let provenance = PerformanceProvenance(captureID: "fixture", engine: .vx, method: "fixture",
                                                sampleIntervalSeconds: 1, frameMetricsAvailable: true)
        for profile in ["checkout-default", "16gb"] {
            for _ in 0..<3 {
                let frame = profile == "checkout-default" ? 20.0 : 18.0
                let samples = Array(repeating: PerformanceSample(frameTimeMS: frame), count: 120)
                try store.save(PerformanceRun(fingerprint: fingerprint, profile: profile,
                                             source: .realGTAVI, samples: samples, provenance: provenance))
            }
        }
        let rows = model.performanceRows(labSnapshot(store))
        let comparison = try row(rows, "performance-comparison")
        XCTAssertTrue(try XCTUnwrap(comparison.detail).contains("baseline"))
        guard case .info(let verdict) = comparison.kind else { return XCTFail("not an evidence verdict") }
        XCTAssertEqual(verdict, "improvement")
    }

    func testTheEngineScreenShowsALegacyToolkitAsInUse() throws {
        let model = try LauncherFixture.model()
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("Elvora-toolkit-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        try "0.2.14-arm-legacy\n".write(to: folder.appendingPathComponent("version.txt"), atomically: true, encoding: .utf8)
        model.previewEngines(custom: Toolkit(root: folder))
        let engine = try rows(model, "engine")
        let toolkit = try row(engine, "engineToolkit")
        guard case .info(let value) = toolkit.kind else { return XCTFail("not a version") }
        XCTAssertEqual(value, Toolkit.shortVersion("0.2.14-arm-legacy"))
        XCTAssertNil(toolkit.detail, "a toolkit in use needs no warning")
        XCTAssertFalse(model.needsToolkit)
    }

    func testTheXboxPanelKeepsRetryAboveCopy() throws {
        let model = try LauncherFixture.model()
        let game = try XCTUnwrap(model.games.first)
        model.selected = 0
        model.xboxReport = XboxReportState(gameID: game.id, text: "the report")
        let rows = model.xboxReportRows()
        XCTAssertEqual(rows.map(\.id), ["xbox-play", "xbox-arcane", "xbox-report", "xbox-retry", "xbox-copy"])
        XCTAssertEqual(rows[0].title, T.text(.xboxPlayNative))
        XCTAssertEqual(rows[1].title, T.text(.xboxCheckArcane))
        XCTAssertEqual(rows[2].title, T.text(.xboxTitle))
        XCTAssertTrue(try XCTUnwrap(rows[2].detail).hasPrefix(T.text(.xboxNotSupported)))
        guard case .action = rows[0].kind else { return XCTFail("Play is an action") }
        guard case .action = rows[3].kind else { return XCTFail("Retry is an action") }
        guard case .action = rows[4].kind else { return XCTFail("Copy is an action") }
    }

    func testTheXboxPanelShowsTheArcaneBlocker() throws {
        let model = try LauncherFixture.model()
        let game = try XCTUnwrap(model.games.first)
        model.selected = 0
        model.xboxReport = XboxReportState(gameID: game.id, text: "the report")
        model.xboxArcane = XboxArcaneState(gameID: game.id,
                                           status: "ARCANE cannot start this title yet.",
                                           output: "F ENTRY: BLOCKED — unresolved=507\nH GFX: BLOCKED — no device\nJ RENDER: BLOCKED",
                                           isInspecting: false)
        let rows = model.xboxReportRows()
        XCTAssertEqual(rows.map(\.id), ["xbox-play", "xbox-arcane", "xbox-arcane-status",
                                        "xbox-arcane-recheck", "xbox-report", "xbox-retry", "xbox-copy"])
        XCTAssertEqual(rows[0].title, T.text(.xboxPlayNative))
        XCTAssertEqual(rows[1].title, T.text(.xboxCheckArcane))
        XCTAssertEqual(rows[2].title, T.text(.xboxArcaneStages))
        XCTAssertTrue(try XCTUnwrap(rows[2].detail).contains("F ENTRY: BLOCKED"))
        XCTAssertTrue(try XCTUnwrap(rows[2].detail).contains("J RENDER: BLOCKED"))
        guard case .action = rows[0].kind else { return XCTFail("Play is an action") }
        guard case .action = rows[3].kind else { return XCTFail("Recheck is an action") }
    }

    func testAnotherTitlesRuntimeAlsoSkipsThePreflightAndItsRows() throws {
        let model = try LauncherFixture.model()
        let game = try XCTUnwrap(model.games.first)
        model.selected = 0
        model.xboxReport = XboxReportState(gameID: game.id, text: "the report")
        model.xboxNative = XboxNativeState(gameID: "another-title", phase: .running,
                                           status: "running", output: nil)
        model.readXboxReport(game)
        XCTAssertEqual(model.xboxReport?.text, T.text(.xboxNativePreflightSkipped))
        let rows = model.xboxReportRows()
        XCTAssertFalse(rows.contains { $0.id == "xbox-retry" }, "no preflight for another title")
        XCTAssertFalse(rows.contains { $0.id == "xbox-arcane" }, "no native start while a title runs")
    }

    func testTheXboxPanelHidesDeadActionsWhileTheRuntimeStops() throws {
        let model = try LauncherFixture.model()
        let game = try XCTUnwrap(model.games.first)
        model.selected = 0
        model.xboxReport = XboxReportState(gameID: game.id, text: "the report")
        model.xboxNative = XboxNativeState(gameID: game.id, phase: .stopping,
                                           status: T.text(.xboxPlayNativeStopping), output: nil)
        let rows = model.xboxReportRows()
        XCTAssertFalse(rows.contains { $0.id == "xbox-native-stop" }, "Stop cannot run while stopping")
        XCTAssertFalse(rows.contains { $0.id == "xbox-arcane" }, "the native check waits")
        XCTAssertFalse(rows.contains { $0.id == "xbox-retry" }, "no preflight while the session is live")
    }

    func testTheXboxPanelShowsOnlyTheArcaneStatusWhileInspecting() throws {
        let model = try LauncherFixture.model()
        let game = try XCTUnwrap(model.games.first)
        model.selected = 0
        model.xboxReport = XboxReportState(gameID: game.id, text: "the report")
        model.xboxArcane = XboxArcaneState(gameID: game.id, status: T.text(.xboxArcaneChecking),
                                           output: nil, isInspecting: true)
        let rows = model.xboxReportRows()
        XCTAssertEqual(rows.map(\.id), ["xbox-arcane-status", "xbox-arcane-cancel",
                                        "xbox-report", "xbox-retry", "xbox-copy"])
        XCTAssertEqual(rows[0].title, T.text(.xboxArcaneStages))
        XCTAssertEqual(rows[0].detail, T.text(.xboxArcaneChecking))
        XCTAssertEqual(rows[1].title, T.text(.xboxArcaneCancel))
        guard case .action = rows[1].kind else { return XCTFail("Cancel is an action") }
    }

    func testTheXboxPanelOffersStopForTheNativeArcaneSession() throws {
        let model = try LauncherFixture.model()
        let game = try XCTUnwrap(model.games.first)
        model.selected = 0
        model.xboxReport = XboxReportState(gameID: game.id, text: "the report")
        model.xboxNative = XboxNativeState(gameID: game.id, phase: .running,
                                           status: T.text(.xboxPlayNativeRunning),
                                           output: "session: ready — fixture")
        let rows = model.xboxReportRows()
        XCTAssertEqual(rows.map(\.id), ["xbox-native-status", "xbox-native-stop", "xbox-report", "xbox-copy"])
        XCTAssertEqual(rows[0].title, T.text(.xboxPlayNativeRunning))
        XCTAssertEqual(rows[1].title, T.text(.xboxPlayNativeStop))
        XCTAssertNil(rows.first { $0.id == "xbox-play" }, "Play is not offered twice while running")
        guard case .action = rows[1].kind else { return XCTFail("Stop is an action") }
        let snapshot = model.controlSnapshot()
        XCTAssertEqual(snapshot.games.first { $0.id == game.id }?.state, "running")
        XCTAssertEqual(snapshot.running?.gameID, game.id)
        XCTAssertFalse(snapshot.stopping)
    }
}
