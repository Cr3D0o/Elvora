@testable import Elvora
@testable import ElvoraCore
import AppKit
import SwiftUI
import XCTest

/// The running overlay draws over a click-through panel, so a fixed panel height hides content
/// without any scroll view to reveal it. These cases pin the panel to the rendered SwiftUI size.
@MainActor
final class VXPerformanceOverlayLayoutTests: XCTestCase {
    private func stats(giant: Bool = false) -> VXLiveStats {
        var stats = VXLiveStats(startedAt: Date(timeIntervalSince1970: 0))
        stats.append(["30.0 fps, 33.3 ms/frame (0.8 preparing: 1; 7.7 on the GPU), 11 draws/frame"])
        if giant {
            stats.updateHost(cpuPercent: 999_999_999, residentMB: 999_999_999_999,
                             footprintMB: nil)
        }
        return stats
    }

    private func progress() throws -> VXPreparationProgress {
        let manifest = try VXManifest(titleID: "PPSA00001", build: "01.000", identity: "cache",
                                  mode: "checkout", sourceRunToken: "run-1",
                                  keys: [String(repeating: "a", count: 32)])
        return VXPreparationProgress.make(manifest: manifest, warm: nil, prebuild: nil,
                                          activity: .warming)
    }

    /// A selection with very large counts, to prove the minimal row expands rather than being
    /// clipped at its old fixed 700 pt width.
    private func giantProgress() -> VXPreparationProgress {
        VXPreparationProgress(stage: .ready, selectedShaders: Int.max,
                              warmTotal: Int.max, warmReady: 0, warmRemaining: Int.max,
                              warmKnown: Int.max, warmSkipped: 0, warmState: nil,
                              hostTotal: Int.max, hostReady: 0, hostRemaining: Int.max,
                              hostUnavailable: 0, hostRefused: 0, hasSelection: true,
                              fraction: 0, warmIsStale: false, prebuildIsStale: false,
                              manifestTruncated: false)
    }

    private func model(stats: VXLiveStats, progress: VXPreparationProgress?) -> VXPerformanceOverlayModel {
        VXPerformanceOverlayModel(gameName: "GTA VI", stats: stats, progress: progress)
    }

    private func makeHost(style: GameSettings.OverlayStyle, model: VXPerformanceOverlayModel,
                          width: CGFloat?, frameWidth: CGFloat, height: CGFloat = 800)
        -> NSHostingView<VXPerformanceOverlayView> {
        let host = NSHostingView(rootView: VXPerformanceOverlayView(
            model: model, style: style, accent: .blue, width: width))
        host.frame = NSRect(x: 0, y: 0, width: frameWidth, height: height)
        host.layoutSubtreeIfNeeded()
        return host
    }

    private func fittedSize(style: GameSettings.OverlayStyle,
                            model: VXPerformanceOverlayModel) -> NSSize {
        let width = style == .minimal ? VXPerformanceOverlayMetrics.minimalWidth
            : VXPerformanceOverlayMetrics.detailedWidth
        return makeHost(style: style, model: model, width: nil, frameWidth: width).fittingSize
    }

    private func contentSize(style: GameSettings.OverlayStyle,
                             model: VXPerformanceOverlayModel,
                             available: CGSize = CGSize(width: 1200, height: 800)) -> NSSize {
        VXPerformanceOverlayPanel.contentSize(style: style, model: model, accent: .blue,
                                              available: available)
    }

    /// The root as the panel renders it: handed a final width instead of being allowed to keep
    /// its natural or minimum width.
    private func renderedSize(style: GameSettings.OverlayStyle,
                              model: VXPerformanceOverlayModel, width: CGFloat) -> NSSize {
        makeHost(style: style, model: model, width: width, frameWidth: width).fittingSize
    }

    func testDetailedPanelIsTallEnoughForPreparationRows() throws {
        let withoutPreparation = contentSize(style: .detailed, model: model(stats: stats(),
                                                                            progress: nil))
        let withPreparation = contentSize(style: .detailed,
                                          model: model(stats: stats(), progress: try progress()))
        print("detailed overlay: without preparation \(withoutPreparation), with \(withPreparation)")
        XCTAssertGreaterThan(withPreparation.height, withoutPreparation.height,
                             "the preparation section must add visible height, not clip")
        XCTAssertGreaterThanOrEqual(withPreparation.height, 1)
    }

    func testDetailedPanelMatchesItsRenderedHeight() throws {
        let model = model(stats: stats(), progress: try progress())
        let fitted = fittedSize(style: .detailed, model: model)
        let sized = contentSize(style: .detailed, model: model)
        print("detailed overlay: fitted \(fitted), panel \(sized)")
        XCTAssertEqual(sized.height, ceil(fitted.height), accuracy: 1,
                       "the panel height must follow all rendered rows")
        XCTAssertLessThanOrEqual(sized.height, 800, "the panel is capped to the display")
    }

    func testMinimalPanelFitsItsLineAndExpandsForLongCounts() throws {
        let normal = model(stats: stats(), progress: try progress())
        let fitted = fittedSize(style: .minimal, model: normal)
        let sized = contentSize(style: .minimal, model: normal)
        print("minimal overlay: fitted \(fitted), panel \(sized)")
        XCTAssertGreaterThanOrEqual(sized.height, 38)
        XCTAssertGreaterThanOrEqual(sized.height, fitted.height,
                                    "the panel must not impose a shorter height than the rendered row")

        let wide = model(stats: stats(giant: true), progress: giantProgress())
        let wideSize = contentSize(style: .minimal, model: wide)
        print("minimal overlay with large counts: \(wideSize)")
        XCTAssertGreaterThan(wideSize.width, 700,
                             "long counts must widen the row instead of being clipped")
        XCTAssertLessThanOrEqual(wideSize.width, 1200, "the panel is capped to the display")

        // On a narrow display the panel is capped, and the rendered root must stop at that same
        // width rather than keeping its natural width and drawing outside the panel.
        let narrow = contentSize(style: .minimal, model: wide,
                                 available: CGSize(width: 720, height: 600))
        let rendered = renderedSize(style: .minimal, model: wide, width: narrow.width)
        print("minimal overlay on a 720 pt display: panel \(narrow), root \(rendered)")
        XCTAssertLessThanOrEqual(narrow.width, 720)
        XCTAssertLessThanOrEqual(rendered.width, narrow.width + 1)
        XCTAssertLessThanOrEqual(rendered.height, narrow.height + 1)
    }

    func testRenderedDetailedViewFitsTheMeasuredPanelAtNarrowWidths() throws {
        let model = model(stats: stats(), progress: try progress())
        let sized = contentSize(style: .detailed, model: model,
                                available: CGSize(width: 320, height: 600))
        let rendered = renderedSize(style: .detailed, model: model, width: sized.width)
        print("narrow detailed overlay: panel \(sized), root \(rendered)")
        XCTAssertEqual(sized.width, 320)
        XCTAssertLessThanOrEqual(rendered.width, sized.width + 1)
        XCTAssertLessThanOrEqual(rendered.height, sized.height + 1,
                                 "the rendered root must fit the panel's measured height")
    }

    func testPanelContentViewTakesTheMeasuredSize() throws {
        let model = model(stats: stats(), progress: try progress())
        let size = contentSize(style: .detailed, model: model)
        let panel = NSPanel(contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel],
                            backing: .buffered, defer: false)
        let host = makeHost(style: .detailed, model: model, width: size.width,
                            frameWidth: size.width, height: size.height)
        panel.contentView = host
        panel.setContentSize(size)
        host.layoutSubtreeIfNeeded()
        XCTAssertEqual(panel.contentView?.frame.width ?? 0, size.width, accuracy: 0.5)
        XCTAssertEqual(panel.contentView?.frame.height ?? 0, size.height, accuracy: 0.5)
    }

    func testLivePanelHostUsesTheMeasuredSize() throws {
        let model = model(stats: stats(), progress: try progress())
        let size = contentSize(style: .detailed, model: model)
        let panel = VXPerformanceOverlayPanel(
            gameName: "GTA VI", stats: stats(), progress: try progress(), style: .detailed,
            corner: .topLeft, accent: .blue, pid: 0, processPIDs: [])
        panel.show()
        defer { panel.close() }
        panel.resize(to: size)
        XCTAssertEqual(panel.liveHostingFrame?.width ?? 0, size.width, accuracy: 0.5)
        XCTAssertEqual(panel.liveHostingFrame?.height ?? 0, size.height, accuracy: 0.5)
        XCTAssertEqual(panel.liveRootWidth ?? 0, size.width, accuracy: 0.5)
    }
}
