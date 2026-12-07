import Foundation
import XCTest
@testable import ElvoraCore

final class VXManifestTests: XCTestCase {
    private var root: URL!
    private let manager = FileManager.default

    override func setUpWithError() throws {
        root = manager.temporaryDirectory.appendingPathComponent("vx-manifest-\(UUID().uuidString)", isDirectory: true)
        try manager.createDirectory(at: root, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws {
        try? manager.removeItem(at: root)
    }

    private func key(_ character: Character) -> String {
        String(repeating: String(character), count: 32)
    }

    private func manifest(keys: [String], limit: Int = 2_000) -> VXManifest {
        VXManifest(titleID: "PPSA01234", build: "01.002.000", identity: "identity",
                   mode: "optimised", sourceRunToken: "run-token", recordedAt: Date(timeIntervalSince1970: 1_700_000_000.123456),
                   keys: keys, limit: limit)
    }

    func testNormalizationPreservesOrderAndDropsInvalidAndDuplicateKeys() throws {
        let first = key("a")
        let second = key("b")
        let early = root.appendingPathComponent("early-pipelines.txt")
        try """
        \(first)
        \(second.uppercased())
        not-a-key
        \(first)

        \(key("c"))
        """.write(to: early, atomically: true, encoding: .utf8)

        let value = try XCTUnwrap(VXManifest(earlyPipelines: early, titleID: "PPSA01234",
                                             build: "01.002.000", identity: "identity",
                                             mode: "optimised", sourceRunToken: "run-token"))
        XCTAssertEqual(value.keys, [first, second, key("c")])
        XCTAssertEqual(value.text, first + "\n" + second + "\n" + key("c") + "\n")
        XCTAssertFalse(value.truncated)
    }

    func testTheFirstPassCapMarksTheManifestTruncatedWithoutReordering() {
        let keys = [key("a"), key("b"), key("c")]
        let value = manifest(keys: keys, limit: 2)
        XCTAssertEqual(value.keys, Array(keys.prefix(2)))
        XCTAssertTrue(value.truncated)
        XCTAssertNotEqual(value.fingerprint, manifest(keys: Array(keys.prefix(2))).fingerprint)
    }

    func testFingerprintCoversMetadataAndKeyOrder() {
        let first = key("a")
        let second = key("b")
        let one = manifest(keys: [first, second])
        let reordered = manifest(keys: [second, first])
        let renamed = VXManifest(titleID: "OTHER", build: "01.002.000", identity: "identity",
                                 mode: "optimised", sourceRunToken: "run-token",
                                 recordedAt: Date(timeIntervalSince1970: 1_700_000_000),
                                 keys: [first, second])
        XCTAssertNotEqual(one.fingerprint, reordered.fingerprint)
        XCTAssertNotEqual(one.fingerprint, renamed.fingerprint)
        XCTAssertEqual(one.fingerprint, manifest(keys: [first, second]).fingerprint)
        XCTAssertEqual(one.fingerprint.count, 64)
    }

    func testStoreWritesJsonAndSelectionAndValidatesTheFingerprintOnLoad() throws {
        let value = manifest(keys: [key("a"), key("b")])
        let store = VXManifestStore(root: root, fileManager: manager)
        try store.save(value)
        let json = store.jsonURL(titleID: value.titleID, identity: value.identity, mode: value.mode)
        let text = store.textURL(titleID: value.titleID, identity: value.identity, mode: value.mode)
        XCTAssertTrue(manager.fileExists(atPath: json.path))
        XCTAssertTrue(manager.fileExists(atPath: text.path))
        XCTAssertEqual(try store.load(titleID: value.titleID, identity: value.identity, mode: value.mode), value)

        let data = try Data(contentsOf: json)
        let altered = String(decoding: data, as: UTF8.self)
            .replacingOccurrences(of: value.fingerprint, with: String(repeating: "0", count: 64))
        try Data(altered.utf8).write(to: json)
        XCTAssertThrowsError(try store.load(titleID: value.titleID, identity: value.identity, mode: value.mode)) {
            XCTAssertEqual($0 as? VXManifestError, .fingerprintMismatch)
        }

        try store.save(value)
        try Data("not the manifest\n".utf8).write(to: text)
        let recovered = try XCTUnwrap(try store.loadDetailed(titleID: value.titleID,
                                                              identity: value.identity,
                                                              mode: value.mode))
        XCTAssertTrue(recovered.repairedText)
        XCTAssertEqual(recovered.manifest, value)
        XCTAssertEqual(try String(contentsOf: text, encoding: .utf8), value.text)
    }

    func testArchiveRequiresACleanRunAndArchivesTheSourceOrder() throws {
        let early = root.appendingPathComponent("early-pipelines.txt")
        let first = key("a")
        let second = key("b")
        try "\(first)\n\(second)\n".write(to: early, atomically: true, encoding: .utf8)
        let store = VXManifestStore(root: root, fileManager: manager)

        XCTAssertNil(try store.archive(earlyPipelines: early, titleID: "TITLE", build: "1",
                                       identity: "id", mode: "checkout", sourceRunToken: "run",
                                       clean: false))
        let archived = try XCTUnwrap(try store.archive(earlyPipelines: early, titleID: "TITLE", build: "1",
                                                       identity: "id", mode: "checkout", sourceRunToken: "run",
                                                       clean: true))
        XCTAssertEqual(archived.keys, [first, second])
        XCTAssertEqual(try store.load(titleID: "TITLE", identity: "id", mode: "checkout"), archived)
    }
}
