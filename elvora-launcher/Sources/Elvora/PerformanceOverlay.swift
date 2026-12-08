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
        let hosting = NSHostingView(rootView: VXPerformanceOverlayView(model: model, style: style, accent: accent))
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
        let width: CGFloat = style == .minimal ? 700 : 372
        hosting.frame = NSRect(x: 0, y: 0, width: width, height: 0)
        hosting.layoutSubtreeIfNeeded()
        // The rendered detailed panel is about 372 pt tall. A zero fitting size before the
        // hosting view has a window must not clip its lower preparation section on first show.
        let height = max(style == .minimal ? 38 : 372, hosting.fittingSize.height)
        let size = NSSize(width: width, height: height)
        panel.setContentSize(size)
        guard let frame = Self.placement(size: size, corner: corner, window: window) else {
            panel.orderOut(nil)
            return
        }
        panel.setFrame(frame, display: true)
        if !panel.isVisible { panel.orderFrontRegardless() }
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

    /// Places the panel inside the title window's corner when there is a window, and inside the
    /// screen's corner while the title's window is not yet named. Window-server bounds use the
    /// main screen's top-left origin; AppKit uses its bottom-left origin.
    private static func placement(size: NSSize, corner: GameSettings.Overlay,
                                  window: CGRect?) -> CGRect? {
        let screens = NSScreen.screens
        guard let primary = screens.first else { return nil }
        let screen: NSScreen
        let anchor: CGRect
        if let window {
            let index = StartCoverPlace.screen(of: window, screens: screens.map(\.frame),
                                               primaryHeight: primary.frame.height)
            screen = index.map { screens[$0] } ?? (NSScreen.main ?? primary)
            anchor = CGRect(x: window.minX, y: primary.frame.height - window.maxY,
                            width: window.width, height: window.height)
        } else {
            screen = NSScreen.main ?? primary
            anchor = screen.frame
        }
        let bounds = screen.visibleFrame.insetBy(dx: 12, dy: 12)
        let margin: CGFloat = 18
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

    var body: some View {
        Group {
            if style == .minimal { minimal } else { detailed }
        }
        .environment(\.colorScheme, .dark)
        .accessibilityElement(children: .contain)
    }

    private var minimal: some View {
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
        .padding(.horizontal, 14)
        .padding(.vertical, 9)
        .frame(width: 700, height: 38, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 10, style: .continuous)
            .fill(Color.black.opacity(0.82)))
        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous)
            .strokeBorder(Color.white.opacity(0.16), lineWidth: 1))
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
                        Spacer(minLength: 4)
                        Text(row.value)
                            .font(.system(size: 10.5, weight: .semibold, design: .monospaced))
                            .foregroundStyle(.white.opacity(0.92))
                            .lineLimit(1)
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
        .frame(width: 372, alignment: .leading)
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
