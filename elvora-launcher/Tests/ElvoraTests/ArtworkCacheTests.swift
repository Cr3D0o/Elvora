@testable import Elvora
import AppKit
import XCTest

/// The artwork cache prices entries by decoded pixel bytes. Keep that calculation pinned: an
/// accidental switch back to `image.size` would count points, not retina pixels, and understate
/// the cache cost by the display scale.
@MainActor
final class ArtworkCacheTests: XCTestCase {
    func testDecodedCostCountsRGBAOfTheLargestRepresentation() throws {
        let rep = try XCTUnwrap(NSBitmapImageRep(bitmapDataPlanes: nil,
                                                 pixelsWide: 2,
                                                 pixelsHigh: 3,
                                                 bitsPerSample: 8,
                                                 samplesPerPixel: 4,
                                                 hasAlpha: true,
                                                 isPlanar: false,
                                                 colorSpaceName: .deviceRGB,
                                                 bytesPerRow: 0,
                                                 bitsPerPixel: 0))
        let image = NSImage(size: NSSize(width: 2, height: 3))
        image.addRepresentation(rep)
        XCTAssertEqual(Artwork.decodedCost(of: image), 2 * 3 * 4)
    }

    func testDecodedCostHasANonZeroFallback() {
        XCTAssertEqual(Artwork.decodedCost(of: NSImage(size: NSSize(width: 100, height: 100))), 4)
    }

    func testCacheEvictsWhenDecodedCostLimitIsExceeded() throws {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("Elvora-artwork-cache-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let first = root.appendingPathComponent("first.png")
        let second = root.appendingPathComponent("second.png")
        try writePNG(to: first)
        try writePNG(to: second)

        // Price the fixture from its actual decoded representation. The limit holds one image
        // but not two, while the count limit is high, so eviction must come from decoded bytes.
        let decoded = try XCTUnwrap(Artwork.decode(first, maxPixels: 8), "the fixture PNG must decode")
        let cost = Artwork.decodedCost(of: decoded)
        XCTAssertGreaterThan(cost, 0)
        let artwork = Artwork(cacheCostLimit: cost + max(1, cost / 2), cacheCountLimit: 10)
        artwork.prepare(first, maxPixels: 8)
        XCTAssertEqual(artwork.cachedCount, 1, "the first decoded image should be cached")
        artwork.prepare(second, maxPixels: 8)
        XCTAssertLessThanOrEqual(artwork.cachedCount, 1, "the decoded-byte limit must evict before the count limit")
    }

    private func writePNG(to url: URL) throws {
        let rep = try XCTUnwrap(NSBitmapImageRep(bitmapDataPlanes: nil,
                                                 pixelsWide: 4,
                                                 pixelsHigh: 4,
                                                 bitsPerSample: 8,
                                                 samplesPerPixel: 4,
                                                 hasAlpha: true,
                                                 isPlanar: false,
                                                 colorSpaceName: .deviceRGB,
                                                 bytesPerRow: 0,
                                                 bitsPerPixel: 0))
        let data = try XCTUnwrap(rep.representation(using: .png, properties: [:]))
        try data.write(to: url)
    }
}
