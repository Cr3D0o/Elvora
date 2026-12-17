import AppKit
import ElvoraCore
import SwiftUI

/// The texts of the in-game performance overlay and the pipeline preparation bar.
enum TVX {
    static func text(_ key: Key) -> String { T.string(key.rawValue) }

    static func format(_ key: Key, _ arguments: CVarArg...) -> String {
        String(format: text(key), arguments: arguments)
    }

    enum Key: String, CaseIterable {
        case overlayTitle, overlayBasis, overlayFPS, overlayFrame
        case overlayOnePercentLow, overlayLongest, overlayGPU, overlayCPU, overlayRAM
        case overlayDraws, overlayPreparing, overlayWindows, overlayShaders, overlayPipelines
        case overlayPreparation, overlayNoSelection, overlayRecording, overlayWarming
        case overlayPrebuilding, overlayNeedsWarm, overlayNeedsPrebuild, overlayReady
        case overlayRemainingShaders, overlayRemainingPipelines, overlayUnavailable
        case overlaySkippedShaders, overlayStaleWarm, overlayStalePrebuild, overlayTruncated
    }
}

private func vxStageTitle(_ stage: VXPreparationProgress.Stage) -> String {
    switch stage {
    case .noSelection: return TVX.text(.overlayNoSelection)
    case .recording: return TVX.text(.overlayRecording)
    case .warming: return TVX.text(.overlayWarming)
    case .prebuilding: return TVX.text(.overlayPrebuilding)
    case .needsWarm: return TVX.text(.overlayNeedsWarm)
    case .needsPrebuild: return TVX.text(.overlayNeedsPrebuild)
    case .ready: return TVX.text(.overlayReady)
    }
}

private func vxPercent(_ fraction: Double?) -> String {
    fraction.map { "\(Int(($0 * 100).rounded()))%" } ?? "—"
}

/// The overlay's minimum sizes and the margins that keep it inside a display. Both styles are
/// measured against their rendered content: a fixed height can cut off the detailed preparation
/// section, and a fixed width can clip a minimal row's longer measured counts.
enum VXPerformanceOverlayMetrics {
    static let minimalWidth: CGFloat = 700
    static let minimalHeight: CGFloat = 38
    static let detailedWidth: CGFloat = 372
    static let screenInset: CGFloat = 12
    static let cornerMargin: CGFloat = 18
}

/// The values the overlay panel observes. It lives beside the SwiftUI view rather than on
/// `AppModel`, so a two-second frame report does not redraw the launcher's whole home screen.
@MainActor
final class VXPerformanceOverlayModel: ObservableObject {
    @Published var stats: VXLiveStats
    @Published var progress: VXPreparationProgress?
    let gameName: String

    init(gameName: String, stats: VXLiveStats, progress: VXPreparationProgress?) {
        self.gameName = gameName
        self.stats = stats
        self.progress = progress
    }
}

/// A click-through panel above the title, drawn only once the runtime has reported a measured
/// frame window. It never takes the keyboard, the mouse or the front from the game. The panel
/// follows the title's window when macOS reports one, and otherwise uses the title's screen; every
/// figure it draws came from the runtime log or the launcher's read-only process sample.
@MainActor
final class VXPerformanceOverlayPanel {
    private let style: GameSettings.OverlayStyle
    private let corner: GameSettings.Overlay
    private let accent: Color
    private let pid: pid_t
    private var processPIDs: [pid_t]
    private let model: VXPerformanceOverlayModel
    private var panel: NSPanel?
    private var hosting: NSHostingView<VXPerformanceOverlayView>?

    init(gameName: String, stats: VXLiveStats, progress: VXPreparationProgress?,
         style: GameSettings.OverlayStyle, corner: GameSettings.Overlay,
         accent: Color, pid: pid_t, processPIDs: [pid_t]) {
        self.style = style
        self.corner = corner
        self.accent = accent
        self.pid = pid
        self.processPIDs = processPIDs
        self.model = VXPerformanceOverlayModel(gameName: gameName, stats: stats, progress: progress)
    }

    func show() {
        guard panel == nil else { return }
        let panel = NSPanel(contentRect: .zero,
                            styleMask: [.borderless, .nonactivatingPanel],
                            backing: .buffered, defer: false)
        panel.level = .screenSaver
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary, .ignoresCycle]
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.ignoresMouseEvents = true
        panel.hidesOnDeactivate = false
        panel.isReleasedWhenClosed = false
        panel.animationBehavior = .none
        let hosting = NSHostingView(rootView: Self.view(model: model, style: style,
                                                        accent: accent, width: nil))
        hosting.autoresizingMask = [.width, .height]
        panel.contentView = hosting
        self.panel = panel
        self.hosting = hosting
    }

    func update(stats: VXLiveStats, progress: VXPreparationProgress?,
                processPIDs: [pid_t]) {
        guard panel != nil else { return }
        model.stats = stats
        self.processPIDs = processPIDs
        if model.progress != progress { model.progress = progress }
        reposition()
    }

    func close() {
        panel?.orderOut(nil)
        panel?.contentView = nil
        panel = nil
        hosting = nil
    }

    private func reposition() {
        guard let panel, let hosting else { return }
        // A panel before the first frame report would sit over the launcher. The title is still
        // loading then; wait for measured evidence that it is drawing.
        let window = Self.gameWindow(pid: pid, gameName: model.gameName,
                                     processPIDs: processPIDs)
        guard window != nil || model.stats.sampleCount > 0 else {
            panel.orderOut(nil)
            return
        }
        guard let target = Self.target(window: window) else {
            panel.orderOut(nil)
            return
        }
        let available = target.screen.visibleFrame
            .insetBy(dx: VXPerformanceOverlayMetrics.screenInset,
                     dy: VXPerformanceOverlayMetrics.screenInset).size
        let size = Self.contentSize(style: style, model: model, accent: accent, available: available)
        resize(to: size)
        let frame = Self.placement(size: size, corner: corner, screen: target.screen,
                                   anchor: target.anchor)
        panel.setFrame(frame, display: true)
        if !panel.isVisible { panel.orderFrontRegardless() }
    }

    /// Applies a measured content size to the live host and panel. Separated from placement so the
    /// host frame and root width can be checked without putting a window on screen.
    func resize(to size: NSSize) {
        guard let panel, let hosting else { return }
        if hosting.rootView.width != size.width {
            hosting.rootView = Self.view(model: model, style: style, accent: accent,
                                         width: size.width)
        }
        panel.setContentSize(size)
        hosting.frame = NSRect(origin: .zero, size: size)
        // The first frame after replacing the root must use the new width, not the previous
        // layout pass, or the bottom of the overlay can be clipped for one display cycle.
        hosting.layoutSubtreeIfNeeded()
    }

#if DEBUG
    /// Test-only readback of the live hosting view; production has no reason to inspect it.
    var liveHostingFrame: NSRect? { hosting?.frame }
    var liveRootWidth: CGFloat? { hosting?.rootView.width }
#endif

    /// Measures the SwiftUI root at its final width in a temporary, non-zero-height hosting view.
    /// A fixed height hid the detailed preparation section, and a fixed minimal width hid longer
    /// counts. The root is re-measured at the final width so a display cap cannot leave it wider
    /// than the panel, and the result is capped only by the display's visible frame.
    static func contentSize(style: GameSettings.OverlayStyle, model: VXPerformanceOverlayModel,
                            accent: Color, available: CGSize) -> NSSize {
        let minimumWidth = style == .minimal
            ? VXPerformanceOverlayMetrics.minimalWidth
            : VXPerformanceOverlayMetrics.detailedWidth
        let minimumHeight = style == .minimal ? VXPerformanceOverlayMetrics.minimalHeight : 1
        let probeWidth = min(minimumWidth, max(1, available.width))
        let probeHeight = max(1, available.height)
        // Measure without a rendered width first: the minimal row uses this to report its natural
        // width, while the detailed view uses its 372 pt layout width.
        let host = NSHostingView(rootView: Self.view(model: model, style: style,
                                                     accent: accent, width: nil))
        host.frame = NSRect(x: 0, y: 0, width: probeWidth, height: probeHeight)
        host.layoutSubtreeIfNeeded()
        let natural = host.fittingSize
        let measuredWidth = natural.width.isFinite && natural.width > 0
            ? natural.width : minimumWidth
        let width = min(max(measuredWidth, minimumWidth), max(1, available.width))

        // Measure again with exactly the width the panel will give the view. This keeps a long
        // minimal row or a narrowed detailed grid from rendering outside its own window.
        host.rootView = Self.view(model: model, style: style, accent: accent, width: width)
        host.frame = NSRect(x: 0, y: 0, width: width, height: probeHeight)
        host.layoutSubtreeIfNeeded()
        let final = host.fittingSize
        // A hosting view before its window exists can report no size. Use the display's available
        // height rather than restoring a fixed floor that could clip the detailed section.
        let fallbackHeight = style == .minimal ? VXPerformanceOverlayMetrics.minimalHeight
            : max(1, available.height)
        let measuredHeight = final.height.isFinite && final.height > 0
            ? final.height : fallbackHeight
        let height = min(max(measuredHeight, minimumHeight), max(1, available.height))
        return NSSize(width: ceil(width), height: ceil(height))
    }

    /// One view factory for both the live panel and its sizing probe, so environment, style and
    /// width cannot drift between what is measured and what is drawn.
    private static func view(model: VXPerformanceOverlayModel, style: GameSettings.OverlayStyle,
                             accent: Color, width: CGFloat?) -> VXPerformanceOverlayView {
        VXPerformanceOverlayView(model: model, style: style, accent: accent, width: width)
    }

    /// The title's largest normal-layer window, from the launcher process when macOS names it,
    /// else a VORTEX-owned window or one whose title carries the game's name. The runtime's game
    /// window belongs to a child process, not to the shell `VXPlay.start` returned, so the fallback
    /// is needed. A generic Wine window is never claimed: if the title's window cannot be named,
    /// the panel uses the title's screen after measured frames begin instead.
    private static func gameWindow(pid: pid_t, gameName: String,
                                   processPIDs: [pid_t]) -> CGRect? {
        if let direct = AppModel.windowFrame(of: pid) { return direct }
        guard let windows = CGWindowListCopyWindowInfo([.optionAll, .excludeDesktopElements],
                                                        kCGNullWindowID) as? [[CFString: Any]] else { return nil }
        let wanted = gameName.lowercased()
        let tree = Set(processPIDs)
        return windows.compactMap { window -> CGRect? in
            guard (window[kCGWindowLayer] as? Int) == 0,
                  let bounds = window[kCGWindowBounds] as? [String: CGFloat] else { return nil }
            let owner = (window[kCGWindowOwnerName] as? String)?.lowercased() ?? ""
            let title = (window[kCGWindowName] as? String)?.lowercased() ?? ""
            let ownerPID = window[kCGWindowOwnerPID] as? pid_t
            let belongs = ownerPID.map(tree.contains) == true
                || owner.contains("victory") || owner.contains("vortex")
                || (!wanted.isEmpty && title.contains(wanted))
            guard belongs else { return nil }
            let frame = CGRect(x: bounds["X"] ?? 0, y: bounds["Y"] ?? 0,
                               width: bounds["Width"] ?? 0, height: bounds["Height"] ?? 0)
            return frame.width > 200 && frame.height > 150 ? frame : nil
        }.max { $0.width * $0.height < $1.width * $1.height }
    }

    /// The display and anchor for the panel: the title window when macOS names one, and the active
    /// screen until it does. Window-server bounds use the main screen's top-left origin; AppKit
    /// uses its bottom-left origin.
    private static func target(window: CGRect?) -> (screen: NSScreen, anchor: CGRect)? {
        let screens = NSScreen.screens
        guard let primary = screens.first else { return nil }
        if let window {
            let index = StartCoverPlace.screen(of: window, screens: screens.map(\.frame),
                                               primaryHeight: primary.frame.height)
            let screen = index.map { screens[$0] } ?? (NSScreen.main ?? primary)
            return (screen, CGRect(x: window.minX, y: primary.frame.height - window.maxY,
                                   width: window.width, height: window.height))
        }
        let screen = NSScreen.main ?? primary
        return (screen, screen.frame)
    }

    /// Places the panel inside the title window's corner, clamped to the active display's visible
    /// frame. The panel is already sized to fit that frame before this runs.
    private static func placement(size: NSSize, corner: GameSettings.Overlay,
                                  screen: NSScreen, anchor: CGRect) -> CGRect {
        let bounds = screen.visibleFrame.insetBy(dx: VXPerformanceOverlayMetrics.screenInset,
                                                 dy: VXPerformanceOverlayMetrics.screenInset)
        let margin = VXPerformanceOverlayMetrics.cornerMargin
        var x: CGFloat
        var y: CGFloat
        switch corner {
        case .topLeft, .off:
            x = anchor.minX + margin
            y = anchor.maxY - size.height - margin
        case .topRight:
            x = anchor.maxX - size.width - margin
            y = anchor.maxY - size.height - margin
        case .bottomLeft:
            x = anchor.minX + margin
            y = anchor.minY + margin
        case .bottomRight:
            x = anchor.maxX - size.width - margin
            y = anchor.minY + margin
        }
        x = min(max(x, bounds.minX), max(bounds.minX, bounds.maxX - size.width))
        y = min(max(y, bounds.minY), max(bounds.minY, bounds.maxY - size.height))
        return CGRect(origin: CGPoint(x: x, y: y), size: size)
    }
}

/// Settings › Performance Overlay draws this over a live VORTEX title.
struct VXPerformanceOverlayView: View {
    @ObservedObject var model: VXPerformanceOverlayModel
    let style: GameSettings.OverlayStyle
    let accent: Color
    /// The panel's final width. Measurement leaves this nil so a minimal row can report its
    /// natural width; the live panel sets it so the view never overflows its own window.
    var width: CGFloat? = nil

    var body: some View {
        Group {
            if style == .minimal { minimal } else { detailed }
        }
        .environment(\.colorScheme, .dark)
        .accessibilityElement(children: .contain)
    }

    private var minimal: some View {
        Group {
            if let width {
                minimalRow.frame(width: width, alignment: .leading)
                    .frame(minHeight: VXPerformanceOverlayMetrics.minimalHeight,
                           alignment: .leading)
            } else {
                // No rendered width: report the row's natural width instead of compressing it
                // into the old fixed 700 pt frame. The panel measures this, then gives the view
                // its final width so long counts expand up to the display without overflowing.
                minimalRow.frame(minWidth: VXPerformanceOverlayMetrics.minimalWidth,
                                 minHeight: VXPerformanceOverlayMetrics.minimalHeight,
                                 alignment: .leading)
                    .fixedSize(horizontal: true, vertical: false)
            }
        }
        .background(RoundedRectangle(cornerRadius: 10, style: .continuous)
            .fill(Color.black.opacity(0.82)))
        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous)
            .strokeBorder(Color.white.opacity(0.16), lineWidth: 1))
    }

    private var minimalRow: some View {
        HStack(spacing: 10) {
            Text(number(model.stats.latestFPS, format: "%.0f"))
                .font(.system(size: 17, weight: .bold, design: .monospaced))
                .foregroundStyle(.white)
            Text(TVX.text(.overlayFPS))
                .font(.system(size: 10, weight: .medium, design: .monospaced))
                .foregroundStyle(accent)
            metric("", number(model.stats.currentFrameMS, format: "%.1f") + " ms")
            metric("GPU", number(model.stats.latestGPUMS, format: "%.1f") + " ms")
            metric("CPU", number(model.stats.hostCPUPercent, format: "%.0f") + "%")
            metric("RAM", memory(model.stats.residentMB))
            if let progress = model.progress, progress.hasSelection {
                metric("shaders", "\(progress.warmReady)/\(progress.warmTotal)")
                metric("pipelines", "\(progress.hostReady)/\(progress.hostTotal)")
            }
        }
        .lineLimit(1)
        .minimumScaleFactor(0.75)
        .padding(.horizontal, 14)
        .padding(.vertical, 9)
    }

    private func metric(_ label: String, _ value: String) -> Text {
        let prefix = label.isEmpty ? "" : label + " "
        return Text(prefix)
            .font(.system(size: 9, weight: .medium, design: .monospaced))
            .foregroundColor(.white.opacity(0.48))
            + Text(value)
            .font(.system(size: 11, weight: .semibold, design: .monospaced))
            .foregroundColor(.white.opacity(0.92))
    }

    private var detailed: some View {
        VStack(alignment: .leading, spacing: 9) {
            header
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text(number(model.stats.latestFPS, format: "%.0f"))
                    .font(.system(size: 38, weight: .semibold, design: .monospaced))
                    .foregroundStyle(.white)
                    .minimumScaleFactor(0.7)
                Text(TVX.text(.overlayFPS))
                    .font(.system(size: 10, weight: .semibold, design: .monospaced))
                    .foregroundStyle(accent)
                Spacer(minLength: 8)
                VStack(alignment: .trailing, spacing: 1) {
                    Text(number(model.stats.currentFrameMS, format: "%.1f") + " ms")
                        .font(.system(size: 17, weight: .medium, design: .monospaced))
                        .foregroundStyle(.white.opacity(0.92))
                    Text(TVX.text(.overlayFrame))
                        .font(.system(size: 9, weight: .medium, design: .monospaced))
                        .foregroundStyle(.white.opacity(0.42))
                }
            }
            VXOverlayGraph(values: model.stats.graphFrameTimes, accent: accent)
                .frame(height: 40)
            Rectangle().fill(Color.white.opacity(0.12)).frame(height: 1)
            LazyVGrid(columns: [GridItem(.flexible(), alignment: .leading),
                                GridItem(.flexible(), alignment: .leading)],
                      alignment: .leading, spacing: 5) {
                ForEach(metrics) { row in
                    HStack(spacing: 6) {
                        Text(row.label)
                            .font(.system(size: 9.5, weight: .medium, design: .monospaced))
                            .foregroundStyle(.white.opacity(0.45))
                            .lineLimit(1)
                            .minimumScaleFactor(0.75)
                        Spacer(minLength: 4)
                        Text(row.value)
                            .font(.system(size: 10.5, weight: .semibold, design: .monospaced))
                            .foregroundStyle(.white.opacity(0.92))
                            .lineLimit(1)
                            .minimumScaleFactor(0.75)
                    }
                }
            }
            if let progress = model.progress {
                Rectangle().fill(Color.white.opacity(0.12)).frame(height: 1)
                preparation(progress)
            }
            Text(TVX.text(.overlayBasis))
                .font(.system(size: 8, weight: .regular, design: .monospaced))
                .foregroundStyle(.white.opacity(0.32))
                .lineLimit(1)
        }
        .padding(14)
        .frame(width: width ?? VXPerformanceOverlayMetrics.detailedWidth, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 12, style: .continuous)
            .fill(Color.black.opacity(0.84)))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous)
            .strokeBorder(Color.white.opacity(0.16), lineWidth: 1))
    }

    private var header: some View {
        HStack(alignment: .center, spacing: 8) {
            RoundedRectangle(cornerRadius: 2, style: .continuous)
                .fill(accent)
                .frame(width: 3, height: 22)
            VStack(alignment: .leading, spacing: 1) {
                Text(TVX.text(.overlayTitle))
                    .font(.system(size: 11, weight: .bold, design: .monospaced))
                    .tracking(0.9)
                    .foregroundStyle(.white)
                Text(model.gameName)
                    .font(.system(size: 9, weight: .medium, design: .monospaced))
                    .foregroundStyle(.white.opacity(0.5))
                    .lineLimit(1)
                    .truncationMode(.tail)
            }
            Spacer(minLength: 8)
            TimelineView(.periodic(from: model.stats.startedAt, by: 1)) { context in
                Text(elapsed(context.date))
                    .font(.system(size: 10, weight: .medium, design: .monospaced))
                    .foregroundStyle(.white.opacity(0.55))
                    .monospacedDigit()
            }
        }
    }

    private var metrics: [OverlayMetricRow] {
        var rows = [
            OverlayMetricRow(label: TVX.text(.overlayOnePercentLow),
                             value: number(model.stats.onePercentLowFPS, format: "%.0f") + " fps"),
            OverlayMetricRow(label: TVX.text(.overlayLongest),
                             value: number(model.stats.longestFrameMS, format: "%.1f") + " ms"),
            OverlayMetricRow(label: TVX.text(.overlayGPU),
                             value: number(model.stats.latestGPUMS, format: "%.1f") + " ms"),
            OverlayMetricRow(label: TVX.text(.overlayCPU),
                             value: number(model.stats.hostCPUPercent, format: "%.0f") + "%"),
            OverlayMetricRow(label: TVX.text(.overlayRAM),
                             value: memory(model.stats.residentMB)),
            OverlayMetricRow(label: TVX.text(.overlayDraws),
                             value: model.stats.latestDrawsPerFrame.map { $0.formatted() } ?? "—"),
            OverlayMetricRow(label: TVX.text(.overlayPreparing),
                             value: number(model.stats.latestPreparingMS, format: "%.1f") + " ms"),
            OverlayMetricRow(label: TVX.text(.overlayWindows),
                             value: "\(model.stats.sampleCount)"),
        ]
        if let progress = model.progress, progress.hasSelection {
            rows.append(OverlayMetricRow(label: TVX.text(.overlayShaders),
                                         value: "\(progress.warmReady)/\(progress.warmTotal)"))
            rows.append(OverlayMetricRow(label: TVX.text(.overlayPipelines),
                                         value: "\(progress.hostReady)/\(progress.hostTotal)"))
        }
        return rows
    }

    private func preparation(_ progress: VXPreparationProgress) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack(spacing: 6) {
                Text(vxStageTitle(progress.stage))
                    .font(.system(size: 10, weight: .semibold, design: .monospaced))
                    .foregroundStyle(.white.opacity(0.75))
                    .lineLimit(1)
                Spacer(minLength: 4)
                Text(vxPercent(progress.fraction))
                    .font(.system(size: 10, weight: .semibold, design: .monospaced))
                    .foregroundStyle(accent)
            }
            if progress.stage == .warming || progress.stage == .prebuilding {
                IndeterminateLine(color: accent, height: 4)
            } else {
                ProgressLine(fraction: progress.fraction ?? 0, color: accent, height: 4)
            }
            if progress.hasSelection {
                HStack(spacing: 10) {
                    Text(TVX.format(.overlayRemainingShaders, progress.warmRemaining))
                    Spacer(minLength: 2)
                    Text(TVX.format(.overlayRemainingPipelines, progress.hostRemaining))
                }
                .font(.system(size: 8.5, weight: .medium, design: .monospaced))
                .foregroundStyle(.white.opacity(0.42))
                .lineLimit(1)
                .minimumScaleFactor(0.75)
            }
            if progress.hostUnavailable > 0 {
                Text(TVX.format(.overlayUnavailable, progress.hostUnavailable))
                    .font(.system(size: 8.5, weight: .regular, design: .monospaced))
                    .foregroundStyle(.white.opacity(0.32))
                    .lineLimit(1)
            } else if progress.warmSkipped > 0 {
                Text(TVX.format(.overlaySkippedShaders, progress.warmSkipped))
                    .font(.system(size: 8.5, weight: .regular, design: .monospaced))
                    .foregroundStyle(.white.opacity(0.32))
                    .lineLimit(1)
            }
        }
    }

    private func number(_ value: Double?, format: String) -> String {
        value.map { String(format: format, $0) } ?? "—"
    }

    private func memory(_ megabytes: Double?) -> String {
        guard let megabytes else { return "—" }
        return ByteCountFormatter.string(fromByteCount: Int64(megabytes * 1_048_576),
                                         countStyle: .memory)
    }

    private func elapsed(_ now: Date) -> String {
        let total = Int(model.stats.sessionSeconds(now: now))
        return String(format: "%d:%02d", total / 60, total % 60)
    }
}

private struct OverlayMetricRow: Identifiable {
    var id: String { label }
    let label: String
    let value: String
}

/// The newest frame rates as slim columns. A taller column is a higher frame rate; the newest
/// report is full strength. The runtime emits one average per five-second report window.
private struct VXOverlayGraph: View {
    let values: [Double]
    let accent: Color

    var body: some View {
        Canvas { context, size in
            let rates = values.filter { $0 > 0 }.map { 1_000 / $0 }
            guard !rates.isEmpty else { return }
            let maximum = max(rates.max() ?? 1, 1)
            let slot = size.width / CGFloat(rates.count)
            let width = max(1, slot * 0.68)
            for (index, rate) in rates.enumerated() {
                let height = max(1.5, size.height * CGFloat(rate / maximum))
                let rect = CGRect(x: CGFloat(index) * slot + (slot - width) / 2,
                                  y: size.height - height, width: width, height: height)
                let opacity = index == rates.count - 1 ? 1.0 : 0.52
                context.fill(Path(roundedRect: rect, cornerRadius: 0.6),
                             with: .color(accent.opacity(opacity)))
            }
            let baseline = CGRect(x: 0, y: size.height - 0.5, width: size.width, height: 0.5)
            context.fill(Path(baseline), with: .color(.white.opacity(0.14)))
        }
        .accessibilityLabel(TVX.text(.overlayFPS))
        .accessibilityValue(values.isEmpty ? "—" : number(values.last))
    }

    private func number(_ value: Double?) -> String {
        guard let value, value > 0 else { return "—" }
        return String(format: "%.0f", 1_000 / value)
    }
}

/// The pipeline preparation bar under the selected Xbox title's Play button: how many selected
/// shaders still need their driver-cache warm and how many selected host pipelines still need the
/// exact-manifest prebuild. It never shows a stale or partial result as finished.
struct VXPreparationCard: View {
    let progress: VXPreparationProgress
    let accent: Color
    @Environment(\.scale) private var scale

    var body: some View {
        VStack(alignment: .leading, spacing: 7 * scale) {
            HStack(spacing: 8 * scale) {
                Image(systemName: "square.stack.3d.up.fill")
                    .font(.system(size: 12 * scale, weight: .semibold))
                    .foregroundStyle(accent)
                Text(TVX.text(.overlayPreparation))
                    .font(.display(13 * scale, .semibold))
                    .foregroundStyle(.white.opacity(0.82))
                Spacer(minLength: 8)
                Text(vxPercent(progress.fraction))
                    .font(.display(13 * scale, .semibold))
                    .monospacedDigit()
                    .foregroundStyle(accent)
            }
            if progress.stage == .warming || progress.stage == .prebuilding {
                IndeterminateLine(color: accent, height: 4 * scale)
            } else {
                ProgressLine(fraction: progress.fraction ?? 0, color: accent, height: 4 * scale)
            }
            HStack(spacing: 12 * scale) {
                Text(vxStageTitle(progress.stage))
                    .lineLimit(1)
                Spacer(minLength: 4)
                if progress.hasSelection {
                    Text(TVX.format(.overlayRemainingShaders, progress.warmRemaining))
                    Text(TVX.format(.overlayRemainingPipelines, progress.hostRemaining))
                }
            }
            .font(.display(11 * scale, .medium))
            .foregroundStyle(.white.opacity(0.52))
            if let note {
                Text(note)
                    .font(.display(10.5 * scale))
                    .foregroundStyle(.white.opacity(0.36))
                    .lineLimit(1)
            }
        }
        .padding(.horizontal, 14 * scale)
        .padding(.vertical, 11 * scale)
        .frame(width: 620 * scale, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 13 * scale, style: .continuous)
            .fill(Color.white.opacity(0.055)))
        .overlay(RoundedRectangle(cornerRadius: 13 * scale, style: .continuous)
            .strokeBorder(Color.white.opacity(0.1), lineWidth: 1))
        .legible(10)
        .accessibilityElement(children: .combine)
    }

    private var note: String? {
        if progress.warmIsStale { return TVX.text(.overlayStaleWarm) }
        if progress.prebuildIsStale { return TVX.text(.overlayStalePrebuild) }
        if progress.hostUnavailable > 0 {
            return TVX.format(.overlayUnavailable, progress.hostUnavailable)
        }
        if progress.warmSkipped > 0 {
            return TVX.format(.overlaySkippedShaders, progress.warmSkipped)
        }
        if progress.manifestTruncated { return TVX.text(.overlayTruncated) }
        return nil
    }
}

extension AppModel {
    /// Starts the per-run overlay from the game's existing Performance Overlay setting. No new
    /// setting is introduced; off means no panel, and the game's chosen corner and style drive it.
    func startVXPerformanceOverlay(game: Game, session: VXPlay.Session) {
        stopVXPerformanceOverlay()
        let settings = settings(for: game)
        guard settings.overlay != .off else { return }
        refreshVXPreparationProgress(for: game)
        let panel = VXPerformanceOverlayPanel(
            gameName: game.name,
            stats: vxLiveStats,
            progress: vxPreparationProgress(for: game.id),
            style: settings.style,
            corner: settings.overlay,
            accent: accent,
            pid: session.process.processIdentifier,
            processPIDs: vxProcessIdentifiers)
        panel.show()
        vxPerformanceOverlay = panel
        updateVXPerformanceOverlay()
    }

    /// The panel follows the latest report window and host sample. Its view observes its own
    /// small model, so this does not publish a change on `AppModel`.
    func updateVXPerformanceOverlay() {
        guard let panel = vxPerformanceOverlay, let gameID = xboxVX?.gameID else { return }
        panel.update(stats: vxLiveStats, progress: vxPreparationProgress(for: gameID),
                     processPIDs: vxProcessIdentifiers)
    }

    func stopVXPerformanceOverlay() {
        vxPerformanceOverlay?.close()
        vxPerformanceOverlay = nil
    }
}
