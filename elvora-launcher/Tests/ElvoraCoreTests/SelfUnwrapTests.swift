import XCTest
@testable import ElvoraCore

/// The Swift SELF boundary: magic detection, alias refusal and the Rust backend round-trip.
/// Container bytes are built here by hand (no game bytes).
final class SelfUnwrapTests: XCTestCase {
    struct Segment {
        var type: UInt32 = 1
        var vaddr: UInt64
        var size: UInt64
        var memory: UInt64? = nil
        var align: UInt64 = 0x10
        /// Where its bytes sit in the container, with a record pointing there; nil for none.
        var at: UInt64?
    }

    static func put16(_ data: inout [UInt8], _ at: Int, _ value: UInt16) {
        for byte in 0..<2 { data[at + byte] = UInt8(truncatingIfNeeded: value >> (8 * UInt16(byte))) }
    }

    static func put32(_ data: inout [UInt8], _ at: Int, _ value: UInt32) {
        for byte in 0..<4 { data[at + byte] = UInt8(truncatingIfNeeded: value >> (8 * UInt32(byte))) }
    }

    static func put64(_ data: inout [UInt8], _ at: Int, _ value: UInt64) {
        for byte in 0..<8 { data[at + byte] = UInt8(truncatingIfNeeded: value >> (8 * UInt64(byte))) }
    }

    static func u16(_ data: [UInt8], _ at: Int) -> UInt16 {
        UInt16(data[at]) | UInt16(data[at + 1]) << 8
    }

    static func u32(_ data: [UInt8], _ at: Int) -> UInt32 {
        var value: UInt32 = 0
        for byte in 0..<4 { value |= UInt32(data[at + byte]) << (8 * UInt32(byte)) }
        return value
    }

    static func u64(_ data: [UInt8], _ at: Int) -> UInt64 {
        var value: UInt64 = 0
        for byte in 0..<8 { value |= UInt64(data[at + byte]) << (8 * UInt64(byte)) }
        return value
    }

    /// A SELF: magic, a record per segment with bytes (flag 0x800, its index in bits 20 and up),
    /// the inner ELF at 0x100 with its program headers, and low-entropy bytes from 0x400 on.
    static func container(_ segments: [Segment], elfClass: UInt8 = 2, programOffset: UInt64 = 0x40) -> [UInt8] {
        let end = segments.compactMap { segment in segment.at.map { Int($0 + segment.size) } }.max() ?? 0x400
        var data = [UInt8](repeating: 0, count: max(end, 0x400))
        for index in 0x400 ..< data.count { data[index] = UInt8(index % 32) }
        put32(&data, 0, 0x1D3D_154F)
        var record = 0x40
        for (index, segment) in segments.enumerated() {
            guard let at = segment.at else { continue }
            put64(&data, record, 0x800 | UInt64(index) << 20)
            put64(&data, record + 8, at)
            put64(&data, record + 16, segment.size)
            put64(&data, record + 24, segment.size)
            record += 0x20
        }
        let inner = 0x100
        for (index, segment) in segments.enumerated() {
            let at = inner + Int(programOffset) + index * 56
            guard at + 56 <= 0x400 else { break }
            put32(&data, at, segment.type)
            put32(&data, at + 4, 4)
            put64(&data, at + 8, segment.at ?? 0)
            put64(&data, at + 16, segment.vaddr)
            put64(&data, at + 32, segment.size)
            put64(&data, at + 40, segment.memory ?? segment.size)
            put64(&data, at + 48, segment.align)
        }
        // The ELF header last: a table said to overlap it must not overwrite it.
        data.replaceSubrange(inner ..< inner + 4, with: [0x7F, 0x45, 0x4C, 0x46])
        data[inner + 4] = elfClass
        data[inner + 5] = 1
        data[inner + 6] = 1
        put16(&data, inner + 0x12, 62)
        put32(&data, inner + 0x14, 1)
        put16(&data, inner + 0x34, 64)
        put64(&data, inner + 0x20, programOffset)
        put16(&data, inner + 0x36, 56)
        put16(&data, inner + 0x38, UInt16(segments.count))
        return data
    }

    private var folder: URL!

    override func setUpWithError() throws {
        folder = FileManager.default.temporaryDirectory.appendingPathComponent("elvora-self-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(at: folder)
    }

    private func write(_ bytes: [UInt8], _ name: String) throws -> URL {
        let url = folder.appendingPathComponent(name)
        try Data(bytes).write(to: url)
        return url
    }

    func testIsContainerReadsTheSelfMagic() throws {
        var magic = [UInt8](repeating: 0, count: 4)
        SelfUnwrapTests.put32(&magic, 0, 0x1D3D_154F)
        var kernel = [UInt8](repeating: 0, count: 4)
        SelfUnwrapTests.put32(&kernel, 0, 0xEEF5_1454)
        XCTAssertTrue(SelfUnwrap.isContainer(try write(magic, "app.self")))
        XCTAssertTrue(SelfUnwrap.isContainer(try write(kernel, "kernel.self")))
        XCTAssertFalse(SelfUnwrap.isContainer(try write([0x7F, 0x45, 0x4C, 0x46], "eboot.bin")))
        XCTAssertFalse(SelfUnwrap.isContainer(try write([0x4F, 0x15], "short")))
        XCTAssertFalse(SelfUnwrap.isContainer(folder.appendingPathComponent("missing")))
    }

    func testOutputAliasingInputIsRefused() throws {
        let input = try write([0x01, 0x02, 0x03, 0x04], "in.self")
        XCTAssertThrowsError(try SelfUnwrap.unwrap(input, to: input)) { error in
            XCTAssertTrue(error is SelfUnwrap.Refused)
            XCTAssertTrue(error.localizedDescription.contains("aliases the input container"))
        }
    }

    func testTheRustBackendUnwrapsAContainer() throws {
        guard RustBackend.locate() != nil else {
            throw XCTSkip("the Rust backend is not built: run scripts/build-rust.sh")
        }
        let container = SelfUnwrapTests.container([
            Segment(vaddr: 0, size: 0x100, align: 0x10, at: 0x400),
            Segment(vaddr: 0x1000, size: 0x80, align: 0x1000, at: 0x600),
        ])
        let input = try write(container, "in.self")
        let output = folder.appendingPathComponent("out.elf")
        let size = try SelfUnwrap.unwrap(input, to: output)
        let elf = [UInt8](try Data(contentsOf: output))
        XCTAssertEqual(size, elf.count)
        XCTAssertEqual(elf.count, 0x1080)
        XCTAssertEqual(Array(elf[0..<4]), [0x7F, 0x45, 0x4C, 0x46])
        XCTAssertEqual(SelfUnwrapTests.u64(elf, 0x20), 0x40)
        XCTAssertEqual(SelfUnwrapTests.u16(elf, 0x38), 2)
        XCTAssertEqual(SelfUnwrapTests.u64(elf, 0x40 + 8), 0x400)
        XCTAssertEqual(SelfUnwrapTests.u64(elf, 0x40 + 32), 0x100)
        XCTAssertEqual(SelfUnwrapTests.u64(elf, 0x40 + 56 + 8), 0x1000)
        XCTAssertEqual(SelfUnwrapTests.u64(elf, 0x40 + 56 + 32), 0x80)
        XCTAssertEqual(Array(elf[0x400..<0x500]), Array(container[0x400..<0x500]))
        XCTAssertEqual(Array(elf[0x1000..<0x1080]), Array(container[0x600..<0x680]))
    }

    func testTheRustBackendRefusesBadContainers() throws {
        guard RustBackend.locate() != nil else {
            throw XCTSkip("the Rust backend is not built: run scripts/build-rust.sh")
        }
        func refuses(_ bytes: [UInt8], _ name: String, containing message: String? = nil) throws {
            let input = try write(bytes, name)
            let output = folder.appendingPathComponent("\(name).elf")
            XCTAssertThrowsError(try SelfUnwrap.unwrap(input, to: output)) { error in
                if let message { XCTAssertTrue(error.localizedDescription.contains(message), error.localizedDescription) }
                XCTAssertFalse(FileManager.default.fileExists(atPath: output.path), "a refusal left an output file")
            }
        }
        try refuses(SelfUnwrapTests.container([Segment(vaddr: 0, size: 0x50, at: 0x400)], programOffset: 0x20), "overlap.self", containing: "overlaps the ELF header")
        try refuses(SelfUnwrapTests.container([Segment(vaddr: 0, size: 0x50, at: 0x400)], elfClass: 1), "narrow.self", containing: "64-bit")
        try refuses(SelfUnwrapTests.container([Segment(vaddr: 0x7FF_F000, size: 0x40, align: 0x800_0000, at: 0x400)]), "padded.self", containing: "padding")
        try refuses([0x7F, 0x45, 0x4C, 0x46, 2, 1, 1], "plain.elf")
    }
}
