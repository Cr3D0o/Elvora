import Foundation
import XCTest
@testable import ElvoraCore

final class VXPrebuildTests: XCTestCase {
    private func temporaryFolder() throws -> URL {
        let url = FileManager.default.temporaryDirectory
            .appendingPathComponent("elvora-rank4-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        return url
    }

    private func identity() -> VXCacheIdentity {
        VXCacheIdentity(titleID: "XBXF944C", build: "1.0", gameBytes: 1, gameHash: "game",
                        runtimeHash: "runtime", host: "d3d12", d3dMetalVersion: "4.0",
                        profileHash: "profile", executableName: "victory.exe",
                        driverIdentity: String(repeating: "b", count: 64), digest: "identity")
    }

    private func sealedLibrary(_ payload: Data) -> Data {
        var hash: UInt64 = 0xcbf2_9ce4_8422_2325
        for byte in payload { hash = (hash ^ UInt64(byte)) &* 0x100_0000_01b3 }
        var data = Data("VPL2".utf8)
        data.append(contentsOf: [0, 0, 0, 0])
        for shift in stride(from: 0, through: 56, by: 8) {
            data.append(UInt8((hash >> UInt64(shift)) & 0xff))
        }
        data.append(payload)
        return data
    }

    private func makeManifest(identity: String = "identity", mode: String = "checkout",
                          build: String = "1.0") throws -> VXManifest {
        try VXManifest(titleID: "XBXF944C", build: build, identity: identity, mode: mode,
                   sourceRunToken: "run", keys: [String(repeating: "a", count: 32),
                                                 String(repeating: "b", count: 32)])
    }

    func testParserReadsOnlyRuntimeCountsAndRejectsAnIncompleteSummary() throws {
        let text = """
        prebuild-ledger v2
        selection    962 requested keys, 849 matched keys, 113 unmatched keys
        pipelines    28164 records, 6.8 s: 27140 excluded, 0 duplicates, 1019 without a key; 0 already prebuilt, 0 loaded, 849 newly built, 0 refused
        """
        let parsed = try XCTUnwrap(try VXPrebuildParser.parse(text))
        XCTAssertEqual(parsed.ledgerVersion, 2)
        XCTAssertEqual(parsed.requested, 962)
        XCTAssertEqual(parsed.matched, 849)
        XCTAssertEqual(parsed.unmatched, 113)
        XCTAssertEqual(parsed.alreadyPrebuilt, 0)
        XCTAssertEqual(parsed.newlyBuilt, 849)
        XCTAssertEqual(parsed.refused, 0)
        XCTAssertEqual(parsed.durationSeconds ?? 0, 6.8, accuracy: 0.001)
        XCTAssertNil(try VXPrebuildParser.parse("""
        selection 1 requested keys, 1 matched keys, 0 unmatched keys
        pipelines 1 records, 1.0 s: 0 excluded, 0 duplicates, 0 without a key; 0 already prebuilt, 0 loaded, 1 newly built, 0 refused
        """)?.ledgerVersion)
        XCTAssertNil(try VXPrebuildParser.parse("selection 1 requested keys, 1 matched keys, 0 unmatched keys"))
        XCTAssertNil(try VXPrebuildParser.parse("pipelines 1 records, 1.0 s: 0 excluded"))
    }

    func testParserStreamsFilesWithCRLFAndNoFinalNewline() throws {
        let folder = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: folder) }
        let log = folder.appendingPathComponent("prebuild.log")
        let text = "noise\r\nprebuild-ledger v2\r\nselection    2 requested keys, 1 matched keys, 1 unmatched keys\r\n"
            + "pipelines    4 records, 1.5 s: 2 excluded, 0 duplicates, 0 without a key; 0 already prebuilt, 0 loaded, 1 newly built, 0 refused"
        try Data(text.utf8).write(to: log)

        let streamed = try XCTUnwrap(try VXPrebuildParser.parse(file: log))
        let inMemory = try XCTUnwrap(try VXPrebuildParser.parse(text))
        XCTAssertEqual(streamed.ledgerVersion, inMemory.ledgerVersion)
        XCTAssertEqual(streamed.requested, inMemory.requested)
        XCTAssertEqual(streamed.matched, inMemory.matched)
        XCTAssertEqual(streamed.unmatched, inMemory.unmatched)
        XCTAssertEqual(streamed.records, inMemory.records)
        XCTAssertEqual(streamed.durationSeconds, inMemory.durationSeconds)
        XCTAssertEqual(streamed.newlyBuilt, inMemory.newlyBuilt)
        XCTAssertEqual(streamed.refused, inMemory.refused)
        let invalid = folder.appendingPathComponent("invalid.log")
        try (Data([0xFF, 0x0A]) + Data(text.utf8)).write(to: invalid)
        XCTAssertNil(try VXPrebuildParser.parse(file: invalid))
    }

    func testArgumentsAlwaysUseTheSelectionAndOnePackRoot() {
        let arguments = VXPrebuildRunner.arguments(
            manifestURL: URL(fileURLWithPath: "/tmp/manifest.txt"),
            packRoot: URL(fileURLWithPath: "/tmp/shaders.rpf"), jobs: 99)
        XCTAssertEqual(arguments.first, "translate")
        XCTAssertTrue(arguments.contains("--cache"))
        XCTAssertTrue(arguments.contains("--pipeline-selection"))
        XCTAssertFalse(arguments.contains("--pack-root"))
        XCTAssertFalse(arguments.contains("--pipelines"))
        XCTAssertEqual(arguments.last, "Z:\\tmp\\shaders.rpf")
        XCTAssertTrue(arguments.contains("Z:\\tmp\\manifest.txt"))
    }

    func testValidationRequiresTheExactManifestAndARealBoundedPack() throws {
        let folder = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: folder) }
        let source = folder.appendingPathComponent("game.exe")
        let pack = folder.appendingPathComponent("shaders.rpf")
        try Data("exe".utf8).write(to: source)
        try Data("PS\0\u{09}".utf8).write(to: pack)
        let manifest = try makeManifest()
        let manifestURL = folder.appendingPathComponent("manifest.txt")
        try Data(manifest.text.utf8).write(to: manifestURL)
        let identity = identity()
        let cache = VXCacheState(identity: identity,
                                 layout: VXCacheLayout(home: folder, titleID: "XBXF944C",
                                                       identity: identity))

        XCTAssertEqual(try VXPrebuildPolicy.validate(packRoot: pack, source: source,
                                                     manifest: manifest, manifestURL: manifestURL,
                                                     cache: cache, mode: "checkout"), 4)
        let gameFolder = folder.appendingPathComponent("Game", isDirectory: true)
        try FileManager.default.createDirectory(at: gameFolder, withIntermediateDirectories: true)
        let gamePack = gameFolder.appendingPathComponent("shaders.rpf")
        try Data("PS\0\u{09}".utf8).write(to: gamePack)
        XCTAssertEqual(try VXPrebuildPolicy.validate(packRoot: gamePack, source: source,
                                                     manifest: manifest, manifestURL: manifestURL,
                                                     cache: cache, mode: "checkout"), 4)
        XCTAssertThrowsError(try VXPrebuildPolicy.validate(packRoot: folder, source: source,
                                                           manifest: manifest, manifestURL: manifestURL,
                                                           cache: cache, mode: "checkout"))
        XCTAssertThrowsError(try VXPrebuildPolicy.validate(packRoot: pack, source: source,
                                                           manifest: try makeManifest(identity: "other"),
                                                           manifestURL: manifestURL,
                                                           cache: cache, mode: "checkout"))
        XCTAssertThrowsError(try VXPrebuildPolicy.validate(packRoot: pack, source: source,
                                                           manifest: try makeManifest(mode: "optimised"),
                                                           manifestURL: manifestURL,
                                                           cache: cache, mode: "checkout"))
        let truncated = try VXManifest(titleID: "XBXF944C", build: "1.0", identity: "identity",
                                   mode: "checkout", sourceRunToken: "run",
                                   keys: [String(repeating: "a", count: 32),
                                          String(repeating: "b", count: 32),
                                          String(repeating: "c", count: 32)], limit: 2)
        XCTAssertThrowsError(try VXPrebuildPolicy.validate(packRoot: pack, source: source,
                                                           manifest: truncated,
                                                           manifestURL: manifestURL,
                                                           cache: cache, mode: "checkout")) { error in
            XCTAssertEqual(error as? VXPrebuildError, .manifestTruncated)
        }
        let future = try VXManifest(version: 99, titleID: "XBXF944C", build: "1.0", identity: "identity",
                                mode: "checkout", sourceRunToken: "run",
                                keys: [String(repeating: "a", count: 32),
                                       String(repeating: "b", count: 32)])
        XCTAssertThrowsError(try VXPrebuildPolicy.validate(packRoot: pack, source: source,
                                                           manifest: future,
                                                           manifestURL: manifestURL,
                                                           cache: cache, mode: "checkout")) { error in
            XCTAssertEqual(error as? VXPrebuildError, .manifestVersionUnsupported(99))
        }
    }

    func testValidationMapsTheStructuredRustErrors() throws {
        let folder = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: folder) }
        let source = folder.appendingPathComponent("game.exe")
        let pack = folder.appendingPathComponent("shaders.rpf")
        let manifestURL = folder.appendingPathComponent("manifest.txt")
        try Data("exe".utf8).write(to: source)
        try Data("PS\0\u{09}".utf8).write(to: pack)
        let identity = identity()
        let cache = VXCacheState(identity: identity,
                                 layout: VXCacheLayout(home: folder, titleID: "XBXF944C",
                                                       identity: identity))
        let manifest = try makeManifest()
        try Data(manifest.text.utf8).write(to: manifestURL)

        try Data("different\n".utf8).write(to: manifestURL)
        XCTAssertThrowsError(try VXPrebuildPolicy.validate(packRoot: pack, source: source,
                                                           manifest: manifest, manifestURL: manifestURL,
                                                           cache: cache, mode: "checkout")) {
            XCTAssertEqual($0 as? VXManifestError, .textMismatch)
        }
        try Data(manifest.text.utf8).write(to: manifestURL)

        let empty = try VXManifest(titleID: "XBXF944C", build: "1.0", identity: "identity",
                                   mode: "checkout", sourceRunToken: "run", keys: [])
        let emptyURL = folder.appendingPathComponent("empty.txt")
        try Data().write(to: emptyURL)
        XCTAssertThrowsError(try VXPrebuildPolicy.validate(packRoot: pack, source: source,
                                                           manifest: empty, manifestURL: emptyURL,
                                                           cache: cache, mode: "checkout")) {
            XCTAssertEqual($0 as? VXManifestError, .empty)
        }
        let wrongBuild = try makeManifest(build: "2")
        try Data(wrongBuild.text.utf8).write(to: manifestURL)
        XCTAssertThrowsError(try VXPrebuildPolicy.validate(packRoot: pack, source: source,
                                                           manifest: wrongBuild, manifestURL: manifestURL,
                                                           cache: cache, mode: "checkout")) {
            XCTAssertEqual($0 as? VXPrebuildError, .manifestBuildMismatch("2", "1.0"))
        }
        try Data(manifest.text.utf8).write(to: manifestURL)

        let emptyPack = folder.appendingPathComponent("empty.rpf")
        try Data().write(to: emptyPack)
        XCTAssertThrowsError(try VXPrebuildPolicy.validate(packRoot: emptyPack, source: source,
                                                           manifest: manifest, manifestURL: manifestURL,
                                                           cache: cache, mode: "checkout")) {
            XCTAssertEqual($0 as? VXPrebuildError, .packEmpty(emptyPack.path))
        }
        let hugePack = folder.appendingPathComponent("huge.rpf")
        FileManager.default.createFile(atPath: hugePack.path, contents: nil)
        let handle = try FileHandle(forWritingTo: hugePack)
        try handle.truncate(atOffset: UInt64(1 << 30) + 1)
        try handle.close()
        XCTAssertThrowsError(try VXPrebuildPolicy.validate(packRoot: hugePack, source: source,
                                                           manifest: manifest, manifestURL: manifestURL,
                                                           cache: cache, mode: "checkout")) {
            guard case VXPrebuildError.packTooLarge(let bytes, let cap) = $0 else {
                return XCTFail("wrong error: \($0)")
            }
            XCTAssertEqual(bytes, Int64(1 << 30) + 1)
            XCTAssertEqual(cap, Int64(1 << 30))
        }
        let outside = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: outside) }
        let outsidePack = outside.appendingPathComponent("shaders.rpf")
        try Data("PS\0\u{09}".utf8).write(to: outsidePack)
        XCTAssertThrowsError(try VXPrebuildPolicy.validate(packRoot: outsidePack, source: source,
                                                           manifest: manifest, manifestURL: manifestURL,
                                                           cache: cache, mode: "checkout")) {
            XCTAssertEqual($0 as? VXPrebuildError, .packOutsideSource(outsidePack.path))
        }
        let link = folder.appendingPathComponent("link.rpf")
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: pack)
        XCTAssertThrowsError(try VXPrebuildPolicy.validate(packRoot: link, source: source,
                                                           manifest: manifest, manifestURL: manifestURL,
                                                           cache: cache, mode: "checkout")) {
            XCTAssertEqual($0 as? VXPrebuildError, .packNotRegular(link.path))
        }
        let sourceLink = folder.appendingPathComponent("source-link.exe")
        try FileManager.default.createSymbolicLink(at: sourceLink, withDestinationURL: source)
        XCTAssertThrowsError(try VXPrebuildPolicy.validate(packRoot: pack, source: sourceLink,
                                                           manifest: manifest, manifestURL: manifestURL,
                                                           cache: cache, mode: "checkout")) {
            XCTAssertEqual($0 as? VXPrebuildError, .packSymlinkDirectory(pack.path))
        }
    }

    func testPackRootPrefersARealGameArchiveAndSkipsAStageSymlink() throws {
        let folder = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: folder) }
        let source = folder.appendingPathComponent("game_scarlett_master.exe")
        try Data("exe".utf8).write(to: source)
        let game = folder.appendingPathComponent("Game", isDirectory: true)
        try FileManager.default.createDirectory(at: game, withIntermediateDirectories: true)
        let real = game.appendingPathComponent("shaders.rpf")
        try Data("PS\0\u{09}".utf8).write(to: real)
        let stage = folder.appendingPathComponent("shaders.rpf")
        try FileManager.default.createSymbolicLink(at: stage, withDestinationURL: real)
        XCTAssertEqual(try VXPrebuildPolicy.packRoot(source: source), real)
        try FileManager.default.removeItem(at: stage)
        try Data("PS\0\u{09}".utf8).write(to: stage)
        XCTAssertEqual(try VXPrebuildPolicy.packRoot(source: source), stage)
        try FileManager.default.removeItem(at: stage)

        // A symlinked Game directory is a stage, not the original dump, even when the archive
        // itself is a regular file behind that link.
        let outside = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: outside) }
        let outsidePack = outside.appendingPathComponent("shaders.rpf")
        try Data("PS\0\u{09}".utf8).write(to: outsidePack)
        try FileManager.default.removeItem(at: game)
        try FileManager.default.createSymbolicLink(at: game, withDestinationURL: outside)
        XCTAssertNil(try VXPrebuildPolicy.packRoot(source: source))

        // A symlinked Game/shaders.rpf is rejected as well.
        try FileManager.default.removeItem(at: game)
        try FileManager.default.createDirectory(at: game, withIntermediateDirectories: true)
        try FileManager.default.createSymbolicLink(at: game.appendingPathComponent("shaders.rpf"),
                                                   withDestinationURL: outsidePack)
        XCTAssertNil(try VXPrebuildPolicy.packRoot(source: source))
    }

    func testPendingLibrarySealAndChecksumAreVerifiedBeforePromotion() throws {
        let folder = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: folder) }
        let url = folder.appendingPathComponent("host-pipelines.next")
        let data = sealedLibrary(Data("a small library".utf8))
        try data.write(to: url)
        XCTAssertTrue(VXPrebuildLibrary.verify(url))
        var damaged = data
        damaged[damaged.count - 1] ^= 0xff
        try damaged.write(to: url)
        XCTAssertFalse(VXPrebuildLibrary.verify(url))
    }

    func testPrebuildStopsOnlyAtItsBudgetOrCriticalPressure() {
        var warning = VXMemorySampler(budgetMB: 4_096)
        warning.observe(VXMemorySnapshot(residentMB: 200, footprintMB: 300, cpuPercent: 20,
                                        processCount: 2, swapUsedMB: 100, pressureLevel: 2))
        XCTAssertNil(VXPrebuildPolicy.stopReason(warning, pressureLevel: 2))
        var critical = warning
        critical.observe(VXMemorySnapshot(residentMB: 250, footprintMB: 350, cpuPercent: 20,
                                          processCount: 2, swapUsedMB: 100, pressureLevel: 4))
        XCTAssertNotNil(VXPrebuildPolicy.stopReason(critical, pressureLevel: 4))
        var over = warning
        over.observe(VXMemorySnapshot(residentMB: 5_000, footprintMB: 5_000, cpuPercent: 20,
                                      processCount: 2, swapUsedMB: 100, pressureLevel: 1))
        XCTAssertNotNil(VXPrebuildPolicy.stopReason(over, pressureLevel: 1))
    }

    func testSuccessfulKeysComeFromTheRuntimeIndexNotACount() throws {
        let folder = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: folder) }
        let index = folder.appendingPathComponent("prebuilt-pipelines.txt")
        let first = String(repeating: "a", count: 32)
        let second = String(repeating: "b", count: 32)
        try Data(([String(repeating: "f", count: 64), first, second, "not-a-key"].joined(separator: "\n") + "\n").utf8)
            .write(to: index)
        XCTAssertEqual(VXPrebuildIndex.keys(at: index), [first, second])
        XCTAssertTrue(VXPrebuildIndex.hasVerifiedKey(at: index))
        XCTAssertEqual(VXPrebuildIndex.keys(at: index, matching: [second]), [second])
        XCTAssertEqual(VXPrebuildIndex.keys(at: index, matching: [String(repeating: "c", count: 32)]), [])
        let tagOnly = folder.appendingPathComponent("tag-only.txt")
        try "tag\n".write(to: tagOnly, atomically: true, encoding: .utf8)
        XCTAssertFalse(VXPrebuildIndex.hasVerifiedKey(at: tagOnly))
        XCTAssertEqual(VXPrebuildIndex.keys(at: tagOnly), [])
        let leadingBlank = folder.appendingPathComponent("leading-blank.txt")
        try "\ntag\n\(first)\n".write(to: leadingBlank, atomically: true, encoding: .utf8)
        XCTAssertTrue(VXPrebuildIndex.hasVerifiedKey(at: leadingBlank))
        XCTAssertEqual(VXPrebuildIndex.keys(at: leadingBlank), [first])
        let malformed = folder.appendingPathComponent("malformed.txt")
        try (Data("tag\n\(first)\n".utf8) + Data([0xFF])).write(to: malformed)
        XCTAssertFalse(VXPrebuildIndex.hasVerifiedKey(at: malformed))
        XCTAssertEqual(VXPrebuildIndex.keys(at: malformed), [])
        XCTAssertEqual(VXPrebuildIndex.keys(at: malformed, matching: [first]), [])
        let complete = VXPrebuildResult(manifestFingerprint: "m", mode: "checkout", titleID: "t",
                                        cacheIdentity: "c", packRoot: "/p", packBytes: 1,
                                        selectedKeys: 2, matchedKeys: 2, successfulKeys: 2,
                                        logPath: "/l", succeeded: true)
        XCTAssertFalse(complete.partial)
        let partial = VXPrebuildResult(manifestFingerprint: "m", mode: "checkout", titleID: "t",
                                       cacheIdentity: "c", packRoot: "/p", packBytes: 1,
                                       selectedKeys: 2, matchedKeys: 2, refused: 1,
                                       successfulKeys: 1, logPath: "/l")
        XCTAssertTrue(partial.partial)
        let short = VXPrebuildResult(manifestFingerprint: "m", mode: "checkout", titleID: "t",
                                     cacheIdentity: "c", packRoot: "/p", packBytes: 1,
                                     selectedKeys: 2, matchedKeys: 2, refused: 0,
                                     successfulKeys: 1, successfulKeyList: [first], logPath: "/l")
        XCTAssertTrue(short.partial)
        XCTAssertFalse(short.succeeded)
    }

    func testPendingSettlementPromotesVerifiedAndRejectsDamagedLibrary() throws {
        let folder = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: folder) }
        let cache = folder.appendingPathComponent("cache", isDirectory: true)
        let pipelines = cache.appendingPathComponent("pipelines", isDirectory: true)
        let backup = folder.appendingPathComponent("backup", isDirectory: true)
        try FileManager.default.createDirectory(at: pipelines, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: backup, withIntermediateDirectories: true)
        let host = pipelines.appendingPathComponent("host-pipelines.bin")
        let pending = pipelines.appendingPathComponent("host-pipelines.next")
        try Data("old".utf8).write(to: host)

        let replacement = sealedLibrary(Data("new".utf8))
        try replacement.write(to: pending)
        XCTAssertTrue(try VXPrebuildPendingLibrary.settle(cache: cache, backupFolder: backup))
        XCTAssertEqual(try Data(contentsOf: host), replacement)
        XCTAssertFalse(FileManager.default.fileExists(atPath: pending.path))

        try Data("old".utf8).write(to: host)
        try Data("damaged".utf8).write(to: pending)
        XCTAssertThrowsError(try VXPrebuildPendingLibrary.settle(cache: cache, backupFolder: backup)) { error in
            XCTAssertEqual(error as? VXPrebuildError, .pendingLibraryInvalid(pending.path))
        }
        XCTAssertEqual(try Data(contentsOf: host), Data("old".utf8))
        XCTAssertFalse(FileManager.default.fileExists(atPath: pending.path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: backup.appendingPathComponent("host-pipelines.next.rejected").path))
    }

    func testBackupCopiesBothHostFilesAndNeverDeletesTheOriginals() throws {
        let folder = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: folder) }
        let cache = folder.appendingPathComponent("cache", isDirectory: true)
        let pipelines = cache.appendingPathComponent("pipelines", isDirectory: true)
        try FileManager.default.createDirectory(at: pipelines, withIntermediateDirectories: true)
        try Data("host-library".utf8).write(to: pipelines.appendingPathComponent("host-pipelines.bin"))
        try Data("index".utf8).write(to: pipelines.appendingPathComponent("prebuilt-pipelines.txt"))
        try Data("pending".utf8).write(to: pipelines.appendingPathComponent("host-pipelines.next"))
        try Data("early-selection".utf8).write(to: pipelines.appendingPathComponent("early-pipelines.txt"))
        let manifest = try makeManifest()
        let backup = try VXPrebuildBackupStore.make(cache: cache, manifest: manifest)
        XCTAssertEqual(backup.hostLibraryBytes, 12)
        XCTAssertEqual(backup.prebuiltIndexBytes, 5)
        XCTAssertEqual(backup.pendingNextBytes, 7)
        XCTAssertEqual(backup.earlyPipelinesBytes, 15)
        XCTAssertNotNil(backup.pendingNext)
        XCTAssertNotNil(backup.earlyPipelines)
        XCTAssertTrue(FileManager.default.fileExists(atPath: backup.hostLibrary ?? ""))
        XCTAssertTrue(FileManager.default.fileExists(atPath: backup.prebuiltIndex ?? ""))
        XCTAssertTrue(FileManager.default.fileExists(atPath: pipelines.appendingPathComponent("host-pipelines.bin").path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: pipelines.appendingPathComponent("prebuilt-pipelines.txt").path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: pipelines.appendingPathComponent("early-pipelines.txt").path))
    }

    func testPrebuildIndexRejectsASymlink() throws {
        let folder = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: folder) }
        let real = folder.appendingPathComponent("real-index.txt")
        let link = folder.appendingPathComponent("prebuilt-pipelines.txt")
        let key = String(repeating: "a", count: 32)
        try "tag\n\(key)\n".write(to: real, atomically: true, encoding: .utf8)
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: real)
        XCTAssertFalse(VXPrebuildIndex.hasVerifiedKey(at: link))
        XCTAssertEqual(VXPrebuildIndex.keys(at: link), [])
    }

    func testBackupRefusesAnEmptyHostLibraryThroughTheRustBackend() throws {
        let folder = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: folder) }
        let cache = folder.appendingPathComponent("cache", isDirectory: true)
        let pipelines = cache.appendingPathComponent("pipelines", isDirectory: true)
        try FileManager.default.createDirectory(at: pipelines, withIntermediateDirectories: true)
        try Data().write(to: pipelines.appendingPathComponent("host-pipelines.bin"))
        let manifest = try makeManifest()
        XCTAssertThrowsError(try VXPrebuildBackupStore.make(cache: cache, manifest: manifest)) { error in
            guard case .backupFailed(let reason) = error as? VXPrebuildError else {
                XCTFail("expected backupFailed, got \(error)")
                return
            }
            XCTAssertTrue(reason.contains("host-pipelines.bin"))
        }
    }

    func testPersistedEvidenceKeepsAFullCountFailedPrebuildIncomplete() throws {
        let folder = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: folder) }
        let manifest = try makeManifest()
        let result = VXPrebuildResult(
            manifestFingerprint: manifest.fingerprint, mode: manifest.mode,
            titleID: manifest.titleID, cacheIdentity: manifest.identity,
            packRoot: "/game/shaders.rpf", packBytes: 1_024,
            selectedKeys: manifest.keys.count, requestedKeys: manifest.keys.count,
            matchedKeys: manifest.keys.count, successfulKeys: manifest.keys.count,
            successfulKeyList: manifest.keys, logPath: "/tmp/prebuild.log",
            succeeded: false, completed: true,
            failure: "The prebuild status marker could not be updated.", status: .failed)
        let store = VXPrebuildStore(folder: folder)
        try store.record(result)

        let data = try Data(contentsOf: store.file)
        let root = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        let records = try XCTUnwrap(root["results"] as? [String: Any])
        let record = try XCTUnwrap(records[manifest.fingerprint] as? [String: Any])
        XCTAssertEqual(record["status"] as? String, "failed")

        let loaded = try XCTUnwrap(store.result(for: manifest))
        XCTAssertEqual(loaded.status, .failed)
        XCTAssertEqual(loaded.effectiveStatus, .failed)
        XCTAssertFalse(loaded.isComplete)
    }

    func testLegacyPrebuildWithoutStatusFallsBackConservatively() throws {
        let folder = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: folder) }
        let manifest = try makeManifest()
        let legacy = VXPrebuildResult(
            manifestFingerprint: manifest.fingerprint, mode: manifest.mode,
            titleID: manifest.titleID, cacheIdentity: manifest.identity,
            packRoot: "/game/shaders.rpf", packBytes: 1_024,
            selectedKeys: manifest.keys.count, requestedKeys: manifest.keys.count,
            matchedKeys: manifest.keys.count, successfulKeys: manifest.keys.count,
            successfulKeyList: manifest.keys, logPath: "/tmp/prebuild.log",
            succeeded: false, completed: true)
        XCTAssertNil(legacy.status)
        XCTAssertEqual(legacy.effectiveStatus, .failed)
        XCTAssertFalse(legacy.isComplete)

        let store = VXPrebuildStore(folder: folder)
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .secondsSince1970
        encoder.outputFormatting = [.sortedKeys, .prettyPrinted]
        try encoder.encode(VXPrebuildRecords(results: [manifest.fingerprint: legacy]))
            .write(to: store.file, options: .atomic)
        let loaded = try XCTUnwrap(store.result(for: manifest))
        XCTAssertNil(loaded.status)
        XCTAssertEqual(loaded.effectiveStatus, .failed)
        XCTAssertFalse(loaded.isComplete)
    }

    func testStoreNormalizesALegacyPartialResultBeforeWriting() throws {
        let folder = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: folder) }
        let manifest = try makeManifest()
        let partial = VXPrebuildResult(
            manifestFingerprint: manifest.fingerprint, mode: manifest.mode,
            titleID: manifest.titleID, cacheIdentity: manifest.identity,
            packRoot: "/game/shaders.rpf", packBytes: 1_024,
            selectedKeys: manifest.keys.count, requestedKeys: manifest.keys.count,
            matchedKeys: manifest.keys.count, refused: 1,
            successfulKeys: manifest.keys.count - 1,
            logPath: "/tmp/prebuild.log", completed: true)
        let store = VXPrebuildStore(folder: folder)
        try store.record(partial)

        let loaded = try XCTUnwrap(store.result(for: manifest))
        XCTAssertEqual(loaded.status, .partial)
        XCTAssertEqual(loaded.effectiveStatus, .partial)
        XCTAssertFalse(loaded.isComplete)
    }

    func testAContradictoryStoredSuccessNeverReportsComplete() {
        let result = VXPrebuildResult(
            manifestFingerprint: "m", mode: "checkout", titleID: "t",
            cacheIdentity: "c", packRoot: "/p", packBytes: 1,
            selectedKeys: 2, matchedKeys: 2, successfulKeys: 2,
            logPath: "/l", succeeded: false, completed: true, status: .succeeded)
        XCTAssertEqual(result.effectiveStatus, .failed)
        XCTAssertFalse(result.isComplete)
    }

    func testSuccessNeedsCompletionAndCompleteCoverage() {
        let incomplete = VXPrebuildResult(
            manifestFingerprint: "m", mode: "checkout", titleID: "t",
            cacheIdentity: "c", packRoot: "/p", packBytes: 1,
            selectedKeys: 2, matchedKeys: 2, successfulKeys: 2,
            logPath: "/l", succeeded: true, completed: false, status: .succeeded)
        XCTAssertEqual(incomplete.effectiveStatus, .failed)
        XCTAssertFalse(incomplete.isComplete)

        let legacyPartial = VXPrebuildResult(
            manifestFingerprint: "m", mode: "checkout", titleID: "t",
            cacheIdentity: "c", packRoot: "/p", packBytes: 1,
            selectedKeys: 2, matchedKeys: 2, refused: 1, successfulKeys: 1,
            logPath: "/l", succeeded: true, completed: true)
        XCTAssertEqual(legacyPartial.effectiveStatus, .partial)
        XCTAssertFalse(legacyPartial.isComplete)
    }
}
