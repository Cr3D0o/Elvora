import ElvoraCore
import Foundation
import os

/// The GUI's side of the local control channel. Every read is made from the live AppModel; every
/// action calls the same method the interface calls. The server only accepts the closed actions in
/// `AppControlAction` and only one user can connect (socket mode 0600).
extension AppModel {
    func startControlServer() {
        guard appControl == nil else { return }
        let server = AppControlServer { [weak self] request in
            guard let self else { return AppControlReply(success: false, error: "Elvora is shutting down.") }
            return DispatchQueue.main.sync {
                MainActor.assumeIsolated { self.controlReply(request) }
            }
        }
        do {
            try server.start()
            appControl = server
        } catch {
            // The GUI works without the channel; a stale socket must not stop the launcher.
            NSLog("[elvora-launcher] local control channel unavailable: \(error.localizedDescription)")
        }
    }

    func controlSnapshot() -> AppControlSnapshot {
        let games = games.map { game -> AppControlGame in
            let state = state(of: game)
            var stateName = "unknown"
            var installed = false
            var outdated = false
            if game.isDecoy {
                // The GUI shows a decoy as previewable, but it has no executable and is not an
                // installed game. The CLI's on-disk model reports `decoy`; keep the snapshot equal.
                stateName = "decoy"
            } else {
                switch state {
                case .unreadable: stateName = "unreadable"
                case .locked: stateName = "locked"
                case .queued: stateName = "queued"
                case .installing: stateName = "installing"
                case .failed: stateName = "failed"
                case .installed(let stale): stateName = "installed"; installed = true; outdated = stale
                case .xbox: stateName = "xbox"
                case .starting: stateName = "starting"; installed = game.executable != .xbox
                case .running: stateName = "running"; installed = game.executable != .xbox
                case .stopping: stateName = "stopping"; installed = game.executable != .xbox
                }
            }
            let executable: String
            switch game.executable {
            case .elf: executable = "elf"
            case .container: executable = "self"
            case .unreadable: executable = "unreadable"
            case .xbox: executable = "xbox"
            case .native: executable = "native"
            }
            return AppControlGame(id: game.id, titleID: game.titleID, name: game.name, version: game.version,
                                  folder: game.folder.path, executable: executable, state: stateName, installed: installed,
                                  outdated: outdated, decoy: game.isDecoy, update: game.update?.version, addons: game.addons.count,
                                  xbox: game.executable == .xbox)
        }
        let runningSnapshot: AppControlRunning? = {
            if let running {
                return AppControlRunning(gameID: running.game.id, titleID: running.game.titleID,
                                         name: running.game.name, pid: running.app.processIdentifier,
                                         stopping: stopping)
            }
            if let vx = xboxVX, vx.isLive,
               let game = games.first(where: { $0.id == vx.gameID }) {
                return AppControlRunning(gameID: game.id, titleID: game.titleID, name: game.name,
                                         pid: xboxVXSession?.process.processIdentifier ?? 0,
                                         stopping: stopping || vx.phase == .stopping)
            }
            guard let native = xboxNative, native.isLive,
                  let game = games.first(where: { $0.id == native.gameID }) else { return nil }
            return AppControlRunning(gameID: game.id, titleID: game.titleID, name: game.name,
                                     pid: xboxNativeProcessIdentifier ?? 0,
                                     stopping: stopping || native.phase == .stopping)
        }()
        let progress = progress.map { id, value in
            AppControlProgress(gameID: id, step: value.0.label, fraction: value.1, queued: queue.contains(id))
        }.sorted { $0.gameID < $1.gameID }
        let pads = Controllers.shared.roster.pads.map { pad in
            AppControlController(id: pad.id, name: pad.name, kind: pad.kind.rawValue, connection: pad.connection.rawValue,
                                 batteryPercent: pad.battery?.percent, charging: pad.battery?.charging, driver: pad.driver,
                                 playerOne: Controllers.shared.roster.playerOne == pad.id)
        }
        let startingGameID = starting?.id
            ?? (xboxVX?.phase == .starting ? xboxVX?.gameID : nil)
            ?? (xboxNative?.phase == .starting ? xboxNative?.gameID : nil)
        let startingPID = starting != nil ? startingProcessPID
            : (xboxVX?.phase == .starting ? xboxVXSession?.process.processIdentifier : nil)
            ?? (xboxNative?.phase == .starting ? xboxNativeProcessIdentifier : nil)
        let xboxStopping = xboxNative?.phase == .stopping || xboxVX?.phase == .stopping
        return AppControlSnapshot(appVersion: AppModel.runningVersion, pid: getpid(), active: active, onboarded: preferences.onboarded,
                                  scanning: scanning, selectedGameID: selectedGame?.id, libraryFolders: preferences.libraryFolders,
                                  games: games, running: runningSnapshot, startingGameID: startingGameID,
                                  stopping: stopping || xboxStopping, progress: progress,
                                  controllers: pads, engineVersion: ArcaneEngine.version, toolkitVersion: Toolkit.locate()?.version,
                                  startingPID: startingPID)
    }

    func controlReply(_ request: AppControlRequest) -> AppControlReply {
        switch request.action {
        case .status, .games:
            return AppControlReply(success: true, snapshot: controlSnapshot())
        case .rescan:
            rescan()
            return AppControlReply(success: true, snapshot: controlSnapshot())
        case .select:
            guard let id = request.gameID, let index = games.firstIndex(where: { $0.id == id || $0.titleID == id }) else {
                return AppControlReply(success: false, error: "game not found")
            }
            selected = index
            return AppControlReply(success: true, snapshot: controlSnapshot())
        case .launch:
            guard let id = request.gameID, let game = games.first(where: { $0.id == id || $0.titleID == id }) else {
                return AppControlReply(success: false, error: "GAME_NOT_FOUND")
            }
            // Busy state comes first: a running game is installed, and saying otherwise is false.
            guard running == nil, starting == nil, xboxNative?.isLive != true, xboxVX?.isLive != true else {
                return AppControlReply(success: false, error: "Another game is already running or starting.")
            }
            guard !game.isDecoy else {
                return AppControlReply(success: false, error: "This is a decoy build and cannot be launched.")
            }
            // Xbox titles use the bundled (or installed) victory-4gb VORTEX runtime. A title without an Xbox
            // image falls back to the native ARCANE launch when that is allowed.
            if game.executable == .xbox {
                if game.xbox != nil {
                    guard playViaVX(game) else {
                        return AppControlReply(success: false,
                                               error: xboxPlayFailure ?? "The Xbox session could not start.")
                    }
                    return AppControlReply(success: true, snapshot: controlSnapshot())
                }
                if ArcanePlay.allowsNativeLaunchWithoutFullCompatibility {
                    guard playViaArcane(game) else {
                        return AppControlReply(success: false,
                                               error: xboxPlayFailure ?? "The Xbox session could not start.")
                    }
                    return AppControlReply(success: true, snapshot: controlSnapshot())
                }
            }
            guard case .installed = state(of: game) else {
                return AppControlReply(success: false, error: "The game is not installed; unlock it first.")
            }
            play(game)
            return AppControlReply(success: true, snapshot: controlSnapshot())
        case .stop:
            if let vx = xboxVX, vx.isLive, let game = games.first(where: { $0.id == vx.gameID }) {
                stopVX(game)
                return AppControlReply(success: true, snapshot: controlSnapshot())
            }
            if let native = xboxNative, native.isLive, let game = games.first(where: { $0.id == native.gameID }) {
                stopArcanePlay(game)
                return AppControlReply(success: true, snapshot: controlSnapshot())
            }
            guard running != nil || starting != nil else {
                return AppControlReply(success: false, error: "No game is running or starting.")
            }
            if starting != nil { cancelStart() }
            stopRunningGame()
            return AppControlReply(success: true, snapshot: controlSnapshot())
        }
    }
}

private extension Installer.Step {
    var label: String {
        switch self {
        case .unwrap: return "unwrap"
        case .relink: return "relink"
        case .copy: return "copy"
        case .bundle: return "bundle"
        case .finish: return "finish"
        }
    }
}