@testable import ElvoraCore
import XCTest

final class ArcanePlayTests: XCTestCase {
    private let blocked = """
    image: /tmp/game.exe
    A PARSE: READY — PE32+ accepted, 1 section(s)
    D IAT: READY — 10 bound, 0 partial, 0 unresolved across 1 module(s)
    F ENTRY: BLOCKED — unresolved=507
    G GDK: READY — all handlers installed
    H GFX: BLOCKED — no device exists
    I ASSET: READY — package decoded
    J RENDER: BLOCKED — depends on H
    K START: NOT RUN — no native start
    verdict: execution has not reached game startup
    """

    private let ready = """
    image: /tmp/game.exe
    A PARSE: READY — PE32+ accepted, 1 section(s)
    D IAT: READY — 10 bound, 0 partial, 0 unresolved across 1 module(s)
    F ENTRY: READY — entry 0x140001000, executable=true, imports_resolved=true
    G GDK: READY — all handlers installed
    H GFX: READY — device created
    I ASSET: READY — package decoded
    J RENDER: READY — first frame presented
    K START: READY — startup reached
    verdict: all stages reached
    """

    private func allReady(overrides: [String: String] = [:]) -> String {
        let stages: [(String, String, String)] = [
            ("D", "IAT", "READY — 10 bound, 0 unresolved"),
            ("F", "ENTRY", "READY — entry 0x140001000"),
            ("G", "GDK", "READY — all handlers installed"),
            ("H", "GFX", "READY — device created"),
            ("I", "ASSET", "READY — package decoded"),
            ("J", "RENDER", "READY — first frame presented"),
            ("K", "START", "READY — startup reached"),
        ]
        return stages.map { code, name, detail in
            let state = overrides[code] ?? detail.split(separator: " ", maxSplits: 1).first.map(String.init) ?? "READY"
            let rest = overrides[code] == nil
                ? detail.split(separator: " ", maxSplits: 1).dropFirst().joined(separator: " ")
                : "test evidence"
            return "\(code) \(name): \(state) — \(rest)"
        }.joined(separator: "\n")
    }

    func testParseBlockedStagesAndVerdict() {
        let report = ArcanePlay.parse(blocked)
        XCTAssertEqual(report.status, .unsupported)
        XCTAssertFalse(report.isPlayable)
        XCTAssertEqual(report.blockers.map(\.code), ["F", "H", "J", "K"])
        XCTAssertEqual(report.stage("F")?.name, "ENTRY")
        XCTAssertEqual(report.stage("F")?.state, "BLOCKED")
        XCTAssertEqual(report.stage("F")?.detail, "unresolved=507")
        XCTAssertEqual(report.stage("H")?.name, "GFX")
        XCTAssertEqual(report.stage("J")?.name, "RENDER")
        XCTAssertEqual(report.stage("A")?.name, "PARSE")
        XCTAssertNil(report.stage("verdict"))
        XCTAssertTrue(report.summary.hasPrefix("Unsupported:"))
        XCTAssertFalse(report.summary.contains("passed all required"))
        XCTAssertTrue(report.summary.contains("F ENTRY: BLOCKED — unresolved=507"))
        XCTAssertTrue(report.summary.contains("H GFX: BLOCKED — no device exists"))
        XCTAssertTrue(report.summary.contains("J RENDER: BLOCKED — depends on H"))
        XCTAssertTrue(report.summary.contains("verdict: execution has not reached game startup"))
    }

    func testStaticAllReadyStagesAreNotTested() {
        let report = ArcanePlay.parse(ready)
        XCTAssertEqual(report.status, .notTested)
        XCTAssertFalse(report.isPlayable)
        XCTAssertTrue(report.blockers.isEmpty)
        XCTAssertTrue(report.summary.hasPrefix("Not tested:"))
        XCTAssertFalse(report.summary.contains("passed all required"))
        XCTAssertTrue(report.summary.contains("static checks cannot prove compatibility"))
    }

    func testStaticExpectedGraphicsBlockersAreNotTested() {
        let report = ArcanePlay.parse("""
        image: /tmp/game.exe
        D IAT: READY — 10 bound, 0 unresolved
        F ENTRY: READY — entry 0x140001000, executable=true
        G GDK: PARTIAL — static bind only
        H GFX: BLOCKED — this static command executes no guest code
        I ASSET: PARTIAL — package discovery only
        J RENDER: BLOCKED — depends on H and a sustained guest run
        K START: NOT RUN — static inspection
        verdict: execution has not reached game startup
        """)
        XCTAssertEqual(report.status, .notTested)
        XCTAssertFalse(report.isPlayable)
        XCTAssertTrue(report.summary.hasPrefix("Not tested:"))
        XCTAssertFalse(report.summary.contains("Unsupported:"))
    }

    func testExecutedAllReadyStagesAreFullySupported() {
        let report = ArcanePlay.parse(ready, executed: true)
        XCTAssertEqual(report.status, .fullySupported)
        XCTAssertTrue(report.isPlayable)
        XCTAssertTrue(report.blockers.isEmpty)
        XCTAssertEqual(report.summary, "Fully supported: ARCANE passed all required Xbox checks.")
    }

    func testMissingStagesAreNotTested() {
        let report = ArcanePlay.parse("""
        image: /tmp/game.exe
        A PARSE: READY — PE32+ accepted, 1 section(s)
        """)
        XCTAssertEqual(report.status, .notTested)
        XCTAssertFalse(report.isPlayable)
        XCTAssertEqual(report.blockers.map(\.code), ArcanePlay.requiredStages)
        XCTAssertEqual(report.blockers.map(\.state), Array(repeating: "NOT RUN", count: 7))
        XCTAssertTrue(report.summary.hasPrefix("Not tested:"))
        XCTAssertTrue(report.summary.contains("F ENTRY: NOT RUN"))
    }

    func testPartialStageIsPartiallySupportedAfterExecution() {
        let report = ArcanePlay.parse(allReady(overrides: ["H": "PARTIAL"]), executed: true)
        XCTAssertEqual(report.status, .partiallySupported)
        XCTAssertFalse(report.isPlayable)
        XCTAssertEqual(report.blockers.map(\.code), ["H"])
        XCTAssertEqual(report.stage("H")?.state, "PARTIAL")
        XCTAssertTrue(report.summary.hasPrefix("Partially supported:"))
    }

    func testUnsupportedApiIsUnsupported() {
        let report = ArcanePlay.parse(allReady(overrides: ["G": "BLOCKED"]), executed: true)
        XCTAssertEqual(report.status, .unsupported)
        XCTAssertEqual(report.blockers.map(\.code), ["G"])
        XCTAssertFalse(report.isPlayable)
    }

    func testMissingImportsAreUnsupported() {
        let report = ArcanePlay.parse(allReady(overrides: ["D": "PARTIAL", "F": "BLOCKED"]),
                                         executed: true)
        XCTAssertEqual(report.status, .unsupported)
        XCTAssertEqual(report.blockers.map(\.code), ["D", "F"])
        XCTAssertTrue(report.summary.contains("D IAT: PARTIAL"))
    }

    func testFailedAssetDecodeIsUnsupported() {
        let report = ArcanePlay.parse(allReady(overrides: ["I": "BLOCKED"]), executed: true)
        XCTAssertEqual(report.status, .unsupported)
        XCTAssertEqual(report.blockers.map(\.code), ["I"])
        XCTAssertFalse(report.isPlayable)
    }

    func testIncompleteRuntimeIsPartiallySupported() {
        let report = ArcanePlay.parse(allReady(overrides: ["K": "STOPPED"]), executed: true)
        XCTAssertEqual(report.status, .partiallySupported)
        XCTAssertEqual(report.blockers.map(\.code), ["K"])
        XCTAssertTrue(report.summary.contains("K START: STOPPED"))
        XCTAssertFalse(report.isPlayable)
    }

    func testUnknownRequiredStageIsNotTested() {
        let report = ArcanePlay.parse(allReady(overrides: ["H": "UNKNOWN"]), executed: true)
        XCTAssertEqual(report.status, .notTested)
        XCTAssertFalse(report.isPlayable)
    }

    func testInspectRunsXboxStagesAgainstTheTitle() throws {
        let root = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: root) }
        let title = root.appendingPathComponent("game.exe")
        try Data("MZ".utf8).write(to: title)
        let engine = root.appendingPathComponent("arcane")
        let script = """
        #!/bin/sh
        if [ "$1" != "xbox-stages" ]; then
            echo "wrong command: $1" >&2
            exit 9
        fi
        if [ "$2" != "\(title.path)" ]; then
            echo "wrong title: $2" >&2
            exit 10
        fi
        cat <<'EOF'
        image: /tmp/game.exe
        D IAT: READY — 10 bound, 0 unresolved
        F ENTRY: BLOCKED — unresolved=507
        G GDK: READY — all handlers installed
        H GFX: BLOCKED — no device exists
        I ASSET: READY — package decoded
        J RENDER: BLOCKED — depends on H
        K START: NOT RUN — static inspection
        verdict: execution has not reached game startup
        EOF
        """
        try script.write(to: engine, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: engine.path)

        let report = try ArcanePlay.inspect(title: title, engine: engine, timeout: 5)
        XCTAssertEqual(report.status, .unsupported)
        XCTAssertFalse(report.isPlayable)
        XCTAssertFalse(report.executed)
        XCTAssertTrue(report.output.contains("F ENTRY: BLOCKED"))
        XCTAssertTrue(report.summary.contains("verdict: execution has not reached game startup"))
    }

    func testStartRunsXboxStartWithTheInstructionBudget() throws {
        let root = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: root) }
        let title = root.appendingPathComponent("game.exe")
        try Data("MZ".utf8).write(to: title)
        let engine = root.appendingPathComponent("arcane")
        let script = """
        #!/bin/sh
        if [ "$1" != "xbox-start" ]; then
            echo "wrong command: $1" >&2
            exit 9
        fi
        if [ "$2" != "\(title.path)" ] || [ "$3" != "--execute" ] || [ "$4" != "12345" ]; then
            echo "wrong arguments: $2 $3 $4" >&2
            exit 10
        fi
        cat <<'EOF'
        image: /tmp/game.exe
        D IAT: PARTIAL — 10 bound, 1 unresolved
        F ENTRY: PARTIAL — executed 12345 instruction(s), imports_resolved=false, unresolved=507
        G GDK: PARTIAL — 20 handler(s), 1 skipped
        H GFX: BLOCKED — no D3D12.X device; 0 frame(s)
        I ASSET: NOT TESTED — native start opens no assets
        J RENDER: BLOCKED — depends on H; 0 frame(s)
        K START: STOPPED — instruction budget 12345 reached; no sustained startup; 0 frame(s)
        verdict: native start attempted; instruction budget 12345 reached; no frame presented
        EOF
        """
        try script.write(to: engine, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: engine.path)

        let report = try ArcanePlay.start(title: title, engine: engine, instructions: 12_345, timeout: 5)
        XCTAssertEqual(report.status, .unsupported)
        XCTAssertTrue(report.executed)
        XCTAssertFalse(report.isPlayable)
        XCTAssertEqual(report.stage("F")?.state, "PARTIAL")
        XCTAssertEqual(report.stage("K")?.name, "START")
        XCTAssertEqual(report.stage("K")?.state, "STOPPED")
        XCTAssertTrue(report.summary.contains("K START: STOPPED"))
        XCTAssertTrue(report.summary.contains("no frame presented"))
    }

    func testNativePlayExceptionAllowsExecutedPartialReportWithoutPromotingCompatibility() {
        let report = ArcanePlay.parse(allReady(overrides: ["H": "PARTIAL", "K": "STOPPED"]), executed: true)
        XCTAssertEqual(report.status, .partiallySupported)
        XCTAssertFalse(report.isPlayable)
        XCTAssertTrue(ArcanePlay.allowsNativeLaunchWithoutFullCompatibility)
        XCTAssertTrue(ArcanePlay.nativeLaunchExceptionAllows(report))
        XCTAssertFalse(ArcanePlay.nativeLaunchExceptionAllows(ArcanePlay.parse(blocked)))
    }

    func testPlayStartsAResumableSessionAndStopsOnStandardInput() throws {
        let root = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: root) }
        let title = root.appendingPathComponent("game.exe")
        try Data("MZ".utf8).write(to: title)
        let engine = root.appendingPathComponent("arcane")
        let script = """
        #!/bin/sh
        if [ "$1" != "xbox-start" ]; then
            echo "wrong command: $1" >&2
            exit 9
        fi
        if [ "$2" != "\(title.path)" ] || [ "$3" != "--execute" ] || [ "$4" != "12345" ] || [ "$5" != "--session" ] || [ "$6" != "--window" ]; then
            echo "wrong arguments: $*" >&2
            exit 10
        fi
        echo "session: ready — fixture ready"
        echo "session: slice 1 instructions=12345 total_instructions=12345 rip=0x140001000"
        IFS= read -r line
        if [ "$line" != "stop" ]; then
            echo "wrong stop command: $line" >&2
            exit 11
        fi
        echo "F ENTRY: PARTIAL — executed 12345 instruction(s), imports_resolved=false, unresolved=493"
        echo "H GFX: BLOCKED — no frame; 0 frame(s)"
        echo "J RENDER: BLOCKED — 0 frame(s)"
        echo "K START: STOPPED — native session stopped by request after 12345 instruction(s); no sustained startup; 0 frame(s)"
        echo "frame: none — this session presented no frame"
        """
        try script.write(to: engine, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: engine.path)

        let run = ArcanePlay.Run()
        let output = ArcaneOutputBox()
        let stopOnce = ArcaneStopOnce()
        let report = try ArcanePlay.play(title: title, engine: engine, instructions: 12_345,
                                         timeout: 5, run: run) { chunk in
            output.add(chunk)
            if stopOnce.stopOnReady(chunk) { run.requestStop() }
        }
        XCTAssertTrue(report.executed)
        XCTAssertFalse(report.isPlayable)
        XCTAssertEqual(report.status, .unsupported)
        XCTAssertEqual(report.stage("K")?.state, "STOPPED")
        XCTAssertTrue(report.summary.contains("K START: STOPPED"))
        XCTAssertTrue(output.value.contains("session: ready"))
        XCTAssertTrue(output.value.contains("session: slice 1"))
        XCTAssertTrue(report.output.contains("frame: none"))
    }

    func testStopKeepsTheExactReportWhenASliceTakesLongerThanThreeSeconds() throws {
        let root = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: root) }
        let title = root.appendingPathComponent("game.exe")
        try Data("MZ".utf8).write(to: title)
        let engine = root.appendingPathComponent("arcane")
        let script = """
        #!/bin/sh
        if [ "$1" != "xbox-start" ] || [ "$3" != "--execute" ] || [ "$5" != "--session" ] || [ "$6" != "--window" ]; then
            echo "wrong arguments: $*" >&2
            exit 10
        fi
        echo "session: ready — slow fixture"
        echo "session: slice 1 instructions=12345 total_instructions=12345 rip=0x140001000"
        IFS= read -r line
        if [ "$line" != "stop" ]; then
            echo "wrong stop command: $line" >&2
            exit 11
        fi
        sleep 3.4
        echo "F ENTRY: PARTIAL — executed 12345 instruction(s), imports_resolved=false, unresolved=493"
        echo "H GFX: BLOCKED — no frame; 0 frame(s)"
        echo "J RENDER: BLOCKED — 0 frame(s)"
        echo "K START: STOPPED — native session stopped by request after 12345 instruction(s); no sustained startup; 0 frame(s)"
        echo "session: ended — slices=1 instructions=12345 stopped_by_request=true"
        echo "frame: none — this session presented no frame"
        """
        try script.write(to: engine, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: engine.path)

        let run = ArcanePlay.Run()
        let output = ArcaneOutputBox()
        let stopOnce = ArcaneStopOnce()
        let report = try ArcanePlay.play(title: title, engine: engine, instructions: 12_345,
                                         timeout: 8, run: run) { chunk in
            output.add(chunk)
            if stopOnce.stopOnReady(chunk) { run.requestStop() }
        }
        XCTAssertTrue(report.executed)
        XCTAssertEqual(report.stage("K")?.state, "STOPPED")
        XCTAssertTrue(report.summary.contains("K START: STOPPED"))
        XCTAssertTrue(output.value.contains("session: ended"))
        XCTAssertTrue(output.value.contains("frame: none"))
    }

    func testPlayNeedsAPositiveBudget() throws {
        let root = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: root) }
        let title = root.appendingPathComponent("game.exe")
        try Data("MZ".utf8).write(to: title)
        XCTAssertThrowsError(try ArcanePlay.play(title: title,
                                                 engine: root.appendingPathComponent("missing-arcane"),
                                                 instructions: 0, timeout: 1)) { error in
            XCTAssertEqual((error as? ArcanePlay.Failure)?.title, "ARCANE start needs an instruction budget")
        }
    }

    func testStartNeedsAPositiveBudget() throws {
        let root = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: root) }
        let title = root.appendingPathComponent("game.exe")
        try Data("MZ".utf8).write(to: title)
        XCTAssertThrowsError(try ArcanePlay.start(title: title,
                                                  engine: root.appendingPathComponent("missing-arcane"),
                                                  instructions: 0, timeout: 1)) { error in
            XCTAssertEqual((error as? ArcanePlay.Failure)?.title, "ARCANE start needs an instruction budget")
        }
    }

    /// Opt-in integration test: the real Elvora `ArcanePlay` path, the release ARCANE engine and
    /// the user's GTA VI image. It is skipped unless the caller explicitly asks for it because it
    /// runs 290M guest instructions and reads a multi-gigabyte title.
    func testGTAVIDeviceCreationThroughElvora() throws {
        guard ProcessInfo.processInfo.environment["ELVORA_GTA_INTEGRATION"] == "1" else {
            throw XCTSkip("set ELVORA_GTA_INTEGRATION=1 to run against the real GTA VI image")
        }
        let title = URL(fileURLWithPath: "/Volumes/T7 Shield/PS5/GTA6/game_scarlett_master.exe")
        let engine = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appendingPathComponent("rust/target/release/arcane")
        let report = try ArcanePlay.start(title: title, engine: engine,
                                          instructions: ArcanePlay.diagnosticStartInstructions,
                                          timeout: ArcanePlay.diagnosticStartTimeout)
        XCTAssertEqual(report.stage("H")?.state, "PARTIAL")
        XCTAssertTrue(report.stage("H")?.detail.contains("genuine Metal-backed D3D12.X device") == true)
        XCTAssertTrue(report.output.contains("D3D12.X"))
        XCTAssertEqual(report.stage("J")?.state, "BLOCKED")
    }

    func testMissingEngineThrows() throws {
        let root = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: root) }
        let title = root.appendingPathComponent("game.exe")
        try Data("MZ".utf8).write(to: title)
        XCTAssertThrowsError(try ArcanePlay.inspect(title: title,
                                                    engine: root.appendingPathComponent("missing-arcane"),
                                                    timeout: 1)) { error in
            XCTAssertEqual((error as? ArcanePlay.Failure)?.title, "ARCANE is missing")
        }
    }

    func testMissingTitleThrows() throws {
        let fixture = try makeFixture("""
        #!/bin/sh
        echo "should not run"
        """)
        let missing = fixture.root.appendingPathComponent("missing.exe")
        XCTAssertThrowsError(try ArcanePlay.inspect(title: missing, engine: fixture.engine, timeout: 1)) { error in
            XCTAssertEqual((error as? ArcanePlay.Failure)?.title, "The Xbox title cannot be read")
        }
    }

    func testNonzeroExitThrowsWithItsOutput() throws {
        let fixture = try makeFixture("""
        #!/bin/sh
        echo "load failed: bad image" >&2
        exit 1
        """)
        XCTAssertThrowsError(try ArcanePlay.inspect(title: fixture.title, engine: fixture.engine, timeout: 5)) { error in
            let failure = error as? ArcanePlay.Failure
            XCTAssertEqual(failure?.title, "ARCANE could not read this title")
            XCTAssertTrue(failure?.message.contains("load failed: bad image") == true)
        }
    }

    func testTimeoutStopsTheChild() throws {
        let fixture = try makeFixture("""
        #!/bin/sh
        exec sleep 5
        """)
        XCTAssertThrowsError(try ArcanePlay.inspect(title: fixture.title, engine: fixture.engine, timeout: 0.2)) { error in
            XCTAssertEqual((error as? ArcanePlay.Failure)?.title, "ARCANE took too long")
        }
    }

    func testCancelStopsTheChild() throws {
        let fixture = try makeFixture("""
        #!/bin/sh
        exec sleep 5
        """)
        defer { try? FileManager.default.removeItem(at: fixture.root) }
        let run = ArcanePlay.Run()
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 0.1) { run.cancel() }
        XCTAssertThrowsError(try ArcanePlay.inspect(title: fixture.title, engine: fixture.engine,
                                                    timeout: 30, run: run)) { error in
            XCTAssertEqual((error as? ArcanePlay.Failure)?.title, "ARCANE check was stopped")
        }
    }

    func testEmptyReportThrows() throws {
        let fixture = try makeFixture("""
        #!/bin/sh
        exit 0
        """)
        XCTAssertThrowsError(try ArcanePlay.inspect(title: fixture.title, engine: fixture.engine, timeout: 5)) { error in
            XCTAssertEqual((error as? ArcanePlay.Failure)?.title, "ARCANE said nothing")
        }
    }

    private struct Fixture {
        let root: URL
        let title: URL
        let engine: URL
    }

    private func temporaryFolder() throws -> URL {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("ArcanePlayTests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        return root
    }

    private func makeFixture(_ script: String) throws -> Fixture {
        let root = try temporaryFolder()
        let title = root.appendingPathComponent("game.exe")
        try Data("MZ".utf8).write(to: title)
        let engine = root.appendingPathComponent("arcane")
        try script.write(to: engine, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: engine.path)
        return Fixture(root: root, title: title, engine: engine)
    }
}

/// Collects streamed session lines across the callback boundary.
private final class ArcaneOutputBox: @unchecked Sendable {
    private let lock = NSLock()
    private var text = ""
    func add(_ chunk: String) {
        lock.lock()
        text += chunk
        lock.unlock()
    }
    var value: String {
        lock.lock()
        defer { lock.unlock() }
        return text
    }
}

/// Sends one stop request when the session reports ready.
private final class ArcaneStopOnce: @unchecked Sendable {
    private let lock = NSLock()
    private var stopped = false
    func stopOnReady(_ text: String) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard !stopped, text.contains("session: ready") else { return false }
        stopped = true
        return true
    }
}
