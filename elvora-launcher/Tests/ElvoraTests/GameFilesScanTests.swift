@testable import Elvora
import ElvoraCore
import XCTest

@MainActor
final class GameFilesScanTests: XCTestCase {
    private var root: URL!

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory
            .appendingPathComponent("Elvora-files-scan-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(at: root)
    }

    /// Discovery and planning happen away from the main actor, but the queue still follows the
    /// sorted archive paths: A is offered first, then B.
    func testScanFindsAndOffersArchivesInPathOrder() async throws {
        try makeZip(named: "B", titleID: "PPSA09992")
        try makeZip(named: "A", titleID: "PPSA09991")
        let model = try LauncherFixture.model()

        model.filesScanned([root])
        await waitForScan(model, plans: 2)

        XCTAssertFalse(model.gameFilesWork.looking)
        XCTAssertNil(model.gameFilesWork.again)
        XCTAssertEqual(model.gameFilesWork.plans.count, 2)
        XCTAssertEqual(model.gameFilesWork.waiting.compactMap { $0.archive?.name }, ["A.zip", "B.zip"])
        XCTAssertEqual(model.gameFiles.asked?.archive?.name, "A.zip")
    }

    /// A library event while the first directory walk is still running must queue a second scan,
    /// not start a competing one. The queued pass still produces exactly one offer per archive.
    func testASecondScanWhileLookingCoalescesWithoutDuplicateOffers() async throws {
        try makeZip(named: "B", titleID: "PPSA09992")
        try makeZip(named: "A", titleID: "PPSA09991")
        let model = try LauncherFixture.model()

        model.filesScanned([root])
        XCTAssertTrue(model.gameFilesWork.looking)
        model.filesScanned([root])
        XCTAssertEqual(model.gameFilesWork.again, [root])

        await waitForScan(model, plans: 2)

        XCTAssertFalse(model.gameFilesWork.looking)
        XCTAssertNil(model.gameFilesWork.again)
        XCTAssertEqual(model.gameFilesWork.plans.count, 2)
        XCTAssertEqual(model.gameFilesWork.waiting.compactMap { $0.archive?.name }, ["A.zip", "B.zip"])
        XCTAssertEqual(Set(model.gameFilesWork.waiting.compactMap { $0.archive?.name }).count, 2)
        XCTAssertEqual(model.gameFiles.asked?.archive?.name, "A.zip")
    }

    /// If the queued archive a question is about disappears while the folders are rescanned, the
    /// stale question must not stay open over the home screen. The removed path must not be
    /// recorded as Not Now either.
    func testARescanThatRemovesTheAskedArchiveClosesItsQuestion() async throws {
        try makeZip(named: "A", titleID: "PPSA09991")
        let model = try LauncherFixture.model()

        model.filesScanned([root])
        await waitForScan(model, plans: 1)
        XCTAssertEqual(model.gameFiles.asked?.archive?.name, "A.zip")
        XCTAssertEqual(model.overlay, .gameFiles)

        let gone = root.appendingPathComponent("A.zip")
        try FileManager.default.removeItem(at: gone)
        model.filesScanned([root])
        await waitForScan(model, plans: 0)

        XCTAssertNil(model.gameFiles.asked)
        XCTAssertNil(model.overlay)
        XCTAssertFalse(model.gameFilesWork.later.contains(gone.path))
    }

    /// A scan must not close the panel while its unpack job is still writing progress, even if the
    /// job's zip disappeared from the folder in the meantime.
    func testARescanDoesNotCloseAnUnpackQuestionWhileTheJobRuns() async throws {
        let model = try LauncherFixture.model()
        let archive = GameArchive(url: root.appendingPathComponent("Working.zip"), size: 4)
        let plan = ArchivePlan(files: 1, size: 4, strip: "", looksLikeGame: true, refused: [])
        let job = FilesAsk.unpack(archive, plan, into: root.appendingPathComponent("Working"), updateOf: nil)
        model.gameFiles = GameFilesState(asked: job, working: job)
        model.overlay = .gameFiles
        model.gameFilesWork.askedFromScan = true
        model.gameFilesWork.waiting = [job]

        model.filesScanned([root])
        await waitForScan(model, plans: 0)

        XCTAssertEqual(model.gameFiles.asked, job)
        XCTAssertEqual(model.gameFiles.working, job)
        XCTAssertEqual(model.overlay, .gameFiles)
    }

    /// A manual Add Game File question can name an archive outside the scanned roots; a library
    /// rescan must not close it as stale.
    func testARescanDoesNotCloseAManualAddGameFileQuestion() async throws {
        let model = try LauncherFixture.model()
        let outside = FileManager.default.temporaryDirectory.appendingPathComponent("Manual.zip")
        let archive = GameArchive(url: outside, size: 4)
        let plan = ArchivePlan(files: 1, size: 4, strip: "", looksLikeGame: true, refused: [])
        let ask = FilesAsk.unpack(archive, plan,
                                  into: FileManager.default.temporaryDirectory.appendingPathComponent("Manual"),
                                  updateOf: nil)
        model.gameFiles.asked = ask
        model.overlay = .gameFiles

        model.filesScanned([root])
        await waitForScan(model, plans: 0)

        XCTAssertEqual(model.gameFiles.asked, ask)
        XCTAssertEqual(model.overlay, .gameFiles)
    }

    /// A file that is not a readable archive is kept in the plan cache as unread (it may still be
    /// copying) and no unpack question is offered. The existing retry task is the only follow-up.
    func testAnUnreadArchiveDoesNotOfferAndSchedulesRetry() async throws {
        try Data("not a zip".utf8).write(to: root.appendingPathComponent("Broken.zip"))
        let model = try LauncherFixture.model()

        model.filesScanned([root])
        await waitForScan(model, plans: 1)

        XCTAssertFalse(model.gameFilesWork.looking)
        XCTAssertNil(model.gameFilesWork.again)
        XCTAssertEqual(model.gameFilesWork.plans.count, 1)
        XCTAssertTrue(model.gameFilesWork.waiting.isEmpty)
        XCTAssertNil(model.gameFiles.asked)
        XCTAssertNotNil(model.gameFilesWork.retry)
        model.gameFilesWork.retry?.cancel()
    }

    /// Wait until the asynchronous find/plan/retry path has settled on at least `plans` entries.
    /// The loop is bounded so a regression fails the test rather than hanging it.
    private func waitForScan(_ model: AppModel, plans: Int) async {
        for _ in 0..<250 {
            if !model.gameFilesWork.looking, model.gameFilesWork.again == nil,
               model.gameFilesWork.plans.count >= plans {
                return
            }
            try? await Task.sleep(for: .milliseconds(20))
        }
    }

    private func makeZip(named name: String, titleID: String) throws {
        let source = root.appendingPathComponent("source-\(name)/\(titleID)")
        let system = source.appendingPathComponent("sce_sys")
        try FileManager.default.createDirectory(at: system, withIntermediateDirectories: true)
        let json = #"{"titleId":"\#(titleID)","contentVersion":"01.000.000","localizedParameters":{"defaultLanguage":"en-US","en-US":{"titleName":"Game \#(titleID)"}}}"#
        try Data(json.utf8).write(to: system.appendingPathComponent("param.json"))
        try Data([0x7F, 0x45, 0x4C, 0x46, 0, 0, 0, 0]).write(to: source.appendingPathComponent("eboot.bin"))

        let zip = root.appendingPathComponent("\(name).zip")
        let ditto = Process()
        ditto.executableURL = URL(fileURLWithPath: "/usr/bin/ditto")
        ditto.arguments = ["-c", "-k", "--keepParent", source.path, zip.path]
        try ditto.run()
        ditto.waitUntilExit()
        XCTAssertEqual(ditto.terminationStatus, 0, "could not create \(name).zip")
    }
}
