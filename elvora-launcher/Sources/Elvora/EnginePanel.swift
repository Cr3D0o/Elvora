import ElvoraCore
import AppKit
import SwiftUI

/// Settings → Engine: ARCANE is the native Rust engine for PlayStation titles; VORTEX is the Xbox
/// orchestration identity that drives the separate GPL VIctory process. ARCANE's row reports the version
/// built into this copy of the launcher; VORTEX reports its external-runtime boundary; the toolkit row
/// reports the relinker the unlock path needs. There is no engine picker or download.
extension AppModel {
    // MARK: Choosing

    /// The unlock engine is ARCANE; an install unlocked with another engine keeps resolving to it,
    /// so its rebuilds and saves still find the engine that made them. VORTEX is not an unlock engine:
    /// it is the Xbox orchestration path around the separate runtime.
    func engineChoice(for game: Game) -> EngineChoice {
        EngineChoice.resolve(game: settings(for: game).engine, default: preferences.engine)
    }

    /// The toolkit the launcher will use by default, including one an older launcher saved.
    var defaultToolkit: Toolkit? {
        EngineChoice(stored: preferences.engine).toolkit(builtIn: builtInToolkit, custom: customToolkit, installed: installedToolkits)
            ?? customToolkit ?? builtInToolkit ?? installedToolkits.first?.toolkit
    }

    /// No toolkit at hand: games can be listed, but not unlocked.
    var needsToolkit: Bool { defaultToolkit == nil }

    /// The toolkit that unlocks the game now.
    func toolkit(for game: Game) -> Toolkit? {
        engineChoice(for: game).toolkit(builtIn: builtInToolkit, custom: customToolkit, installed: installedToolkits)
    }

    /// The version of that toolkit, without touching the disk for a downloaded one.
    func engineVersion(for game: Game) -> String? {
        engineVersion(of: engineChoice(for: game))
    }

    func engineVersion(of choice: EngineChoice) -> String? {
        switch choice {
        case .builtIn: return builtInToolkit?.version ?? installedToolkits.first?.version
        case .custom: return (customToolkit ?? builtInToolkit ?? installedToolkits.first?.toolkit)?.version
        case .downloaded(let version): return installedToolkits.first { $0.version == version }?.version ?? builtInToolkit?.version ?? installedToolkits.first?.version
        }
    }

    // MARK: Loading

    /// The toolkits already on this Mac and the custom folder an older launcher saved, from disk.
    func loadEngines() {
        installedToolkits = toolkitStore.installed()
        loadCustomToolkit()
    }

    /// A folder without version.txt is named by hashing it, so it is read off the main thread.
    func loadCustomToolkit() {
        guard let path = preferences.customToolkit else { customToolkit = nil; return }
        Task.detached(priority: .utility) {
            let root = URL(fileURLWithPath: path)
            let toolkit = Toolkit.layoutProblem(at: root) == nil ? Toolkit(root: root) : nil
            await MainActor.run { if self.preferences.customToolkit == path { self.customToolkit = toolkit } }
        }
    }

    // MARK: Rows

    /// Settings → Engine: ARCANE owns PlayStation and the native Rust Xbox session launcher. The
    /// toolkit row reports the relinker the PlayStation path needs; legacy VORTEX data is evidence only.
    func engineRows() -> [PanelRow] {
        var rows = [
            PanelRow(id: "engineArcane", title: ConsoleEngine.arcane.name, detail: TE.text(.engineArcaneDetail),
                     symbol: "gearshape.2", kind: .info(ArcaneEngine.version ?? "—")),
            PanelRow(id: "engineVX", title: "ARCANE · Xbox", detail: TE.text(.engineVXDetail),
                     symbol: "xbox.logo", kind: .info("Native Rust session"), wraps: true),
        ]
        if let graphics = arcaneGraphics {
            var detail: String
            if graphics.available {
                let memory = graphics.maxBufferLength.map { "\($0 / 1_073_741_824) GiB max buffer" } ?? "unknown buffer limit"
                detail = "\(graphics.backend.capitalized) · unified memory \(graphics.unifiedMemory == true ? "yes" : "no") · \(memory)"
                if graphics.presenter == true { detail += " · Metal presenter built" }
            } else {
                detail = graphics.error ?? "Metal is unavailable"
            }
            rows.append(PanelRow(id: "engineMetal", title: "Metal GPU", detail: detail,
                                 symbol: graphics.available ? "cpu" : "exclamationmark.triangle",
                                 kind: .info(graphics.available ? (graphics.device ?? "Metal") : "Unavailable"),
                                 wraps: !graphics.available))
        }
        let toolkit = defaultToolkit
        rows.append(PanelRow(id: "engineToolkit", title: T.text(.toolkitVersion),
                             detail: toolkit == nil ? T.text(.noToolkit) : nil,
                             symbol: toolkit == nil ? "exclamationmark.triangle" : "wrench.and.screwdriver",
                             kind: .info(toolkit.map { Toolkit.shortVersion($0.version) } ?? "—"),
                             wraps: toolkit == nil))
        rows.append(PanelRow(id: "engineGpuMemory", title: "GPU Memory",
                             detail: "Unified memory, active Metal resources, the external spill store on the Samsung T7 and the spill self-test.",
                             symbol: "memorychip",
                             kind: .action(destructive: false) { Task { @MainActor in GPUMemoryPanel.show() } }))
        return rows
    }

    /// Fills the custom toolkit for tests and previews, without the disk.
    func previewEngines(custom: Toolkit? = nil) {
        customToolkit = custom
    }
}
