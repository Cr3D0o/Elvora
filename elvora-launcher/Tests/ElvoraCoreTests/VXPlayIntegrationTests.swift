import XCTest
@testable import ElvoraCore

final class VXPlayIntegrationTests: XCTestCase {
    /// Opt-in: the real `preparePlay` → `start` → `stop` path with the user's GTA VI image and
    /// VIctory checkout. It opens a window and reads the multi-gigabyte dump, so it is skipped
    /// unless the caller asks for it.
    func testTheRealTitleStartsOnTheGPUBackendAndExitsCleanly() throws {
        guard ProcessInfo.processInfo.environment["ELVORA_VX_INTEGRATION"] == "1" else {
            throw XCTSkip("set ELVORA_VX_INTEGRATION=1 to run against the real GTA VI image")
        }
        guard !wineIsRunning() else {
            throw XCTSkip("a Wine session is already running; refusing to disturb it")
        }
        let title = URL(fileURLWithPath: "/Volumes/T7 Shield/PS5/GTA6/game_scarlett_master.exe")
        let scratch = URL(fileURLWithPath: NSTemporaryDirectory())
            .appendingPathComponent("elvora-vx-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: scratch, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: scratch) }
        let log = scratch.appendingPathComponent("run.log")
        let plan = try VXPlay.preparePlay(executable: title,
                                          log: log,
                                          lock: scratch.appendingPathComponent("run.lock"),
                                          quit: scratch.appendingPathComponent("quit"))
        let session = try VXPlay.start(plan)
        var stopped = false
        defer { if !stopped { _ = VXPlay.stop(session, timeout: 15) } }

        // The script can spend minutes in its own prelude (killing a previous wineserver,
        // updating the prefix) before the runtime's first log line, so the window is generous.
        let deadline = Date().addingTimeInterval(300)
        var text = ""
        while Date() < deadline {
            text = (try? String(contentsOf: log, encoding: .utf8)) ?? ""
            if text.contains("frame presented") { break }
            Thread.sleep(forTimeInterval: 1)
        }
        let running = try VXPlay.status(log: log)
        let outcome = VXPlay.stop(session, timeout: 30)
        stopped = true
        let finished = try VXPlay.status(log: log)
        text = (try? String(contentsOf: log, encoding: .utf8)) ?? text

        XCTAssertEqual(running.host, "d3d12", "the runtime must draw through D3DMetal")
        XCTAssertTrue(text.contains("selected host GPU backend"), "the runtime never named its backend")
        XCTAssertTrue(text.contains("frame presented"), "no frame was presented")
        XCTAssertTrue(text.contains("exiting with 0"), "the runtime did not report a clean exit")
        XCTAssertTrue(finished.summary.hasPrefix("The title exited"), finished.summary)
        XCTAssertTrue(finished.summary.contains("GPU d3d12"), finished.summary)
        XCTAssertTrue(outcome.quitWritten)
        XCTAssertTrue(outcome.exited, "Wine did not exit after the quit file")
        XCTAssertFalse(outcome.forced, "the runtime had to be killed instead of quitting")
    }

    /// Opt-in: the real GTA VI image and the runtime's key file. The title's first screen is its
    /// account picker, VORTEX exposes one offline local user, and the launcher writes Enter there
    /// to choose it. This checks that the runtime actually consumed that key, not only that the
    /// file was written. It opens a window and reads the dump, so it is skipped by default.
    func testTheRealTitleTakesTheLauncherPlayerChoice() throws {
        guard ProcessInfo.processInfo.environment["ELVORA_VX_ACCOUNT_INTEGRATION"] == "1" else {
            throw XCTSkip("set ELVORA_VX_ACCOUNT_INTEGRATION=1 to run against the real GTA VI image")
        }
        guard !wineIsRunning() else {
            throw XCTSkip("a Wine session is already running; refusing to disturb it")
        }
        let title = URL(fileURLWithPath: "/Volumes/T7 Shield/PS5/GTA6/game_scarlett_master.exe")
        guard FileManager.default.fileExists(atPath: title.path) else {
            throw XCTSkip("the GTA VI image is not mounted")
        }
        let scratch = URL(fileURLWithPath: NSTemporaryDirectory())
            .appendingPathComponent("elvora-vx-account-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: scratch, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: scratch) }
        let log = scratch.appendingPathComponent("run.log")
        let keys = scratch.appendingPathComponent("account.keys")
        let plan = try VXPlay.preparePlay(executable: title,
                                          log: log,
                                          lock: scratch.appendingPathComponent("run.lock"),
                                          quit: scratch.appendingPathComponent("quit"),
                                          accountKeys: keys)
        let session = try VXPlay.start(plan)
        var stopped = false
        defer { if !stopped { _ = VXPlay.stop(session, timeout: 15) } }

        // The script's prelude and shader compile can take minutes; the request line is the
        // marker that the account picker is about to be shown.
        let requestDeadline = Date().addingTimeInterval(300)
        var requested = false
        while Date() < requestDeadline {
            let text = (try? String(contentsOf: log, encoding: .utf8)) ?? ""
            if text.contains("XUserAddAsync") { requested = true; break }
            Thread.sleep(forTimeInterval: 1)
        }
        XCTAssertTrue(requested, "the title never asked for its player")
        guard requested else { return }
        Thread.sleep(forTimeInterval: VXPlay.accountPickerConfirmDelay)
        XCTAssertTrue(VXPlay.confirmDefaultPlayer(plan), "the launcher could not write its key file")

        let keyDeadline = Date().addingTimeInterval(30)
        var consumed = false
        while Date() < keyDeadline {
            let text = (try? String(contentsOf: log, encoding: .utf8)) ?? ""
            if text.contains("a key was asked for (VICTORY_KEYS_FILE)") { consumed = true; break }
            Thread.sleep(forTimeInterval: 1)
        }
        XCTAssertTrue(consumed, "the runtime never read the launcher's Enter")
        _ = VXPlay.stop(session, timeout: 30)
        stopped = true
    }

    /// The script's prelude runs `wineserver -k`, which would end a session the user started, so
    /// this test refuses to run while any Wine or VIctory process is alive.
    private func wineIsRunning() -> Bool {
        let pgrep = Process()
        pgrep.executableURL = URL(fileURLWithPath: "/usr/bin/pgrep")
        pgrep.arguments = ["-f", "victory|wineserver"]
        pgrep.standardOutput = Pipe()
        pgrep.standardError = Pipe()
        do { try pgrep.run() } catch { return false }
        pgrep.waitUntilExit()
        return pgrep.terminationStatus == 0
    }
}
