import ElvoraCore
import Foundation

/// What the detached VORTEX launch came back with.
private enum XboxVXOutcome: Sendable {
    case started(VXPlay.Session)
    case failed(String)
}

/// Xbox Play through the launcher's VORTEX runtime: the bundled victory-4gb runtime (or an
/// explicit/user checkout), run as its own GPL process under Wine. One session at a time; the account picker gets Enter
/// after the title asks for its user; Stop writes the quit file so the runtime exits cleanly.
extension AppModel {
    /// Starts an Xbox title on VORTEX. Returns false when the launch was refused before starting.
    @discardableResult
    func playViaVX(_ game: Game) -> Bool {
        guard let image = game.xbox else {
            xboxPlayFailure = T.text(.xboxVXNoExecutable)
            xboxPlayFailureGameID = game.id
            show(T.text(.xboxPlayFailed), symbol: "exclamationmark.triangle.fill")
            openXboxReport(game)
            return false
        }
        if let active = running?.game ?? starting {
            show(T.format(.gameCloseFirst, active.name), symbol: "xmark.app")
            return false
        }
        if xboxNative?.isLive == true {
            show(T.text(.xboxPlayNativeAlreadyRunning), symbol: "exclamationmark.triangle.fill")
            return false
        }
        if xboxArcane?.isInspecting == true {
            show(T.text(.xboxVXDiagnosticRunning), symbol: "exclamationmark.triangle.fill")
            return false
        }
        if let current = xboxVX, current.isLive {
            if current.gameID == game.id { openXboxRuntime(game) }
            else { show(T.text(.xboxVXAlreadyRunning), symbol: "exclamationmark.triangle.fill") }
            return false
        }
        guard xboxVXSession == nil, xboxVXStopTask == nil else {
            show(T.text(.xboxVXStillStopping), symbol: "exclamationmark.triangle.fill")
            return false
        }

        let id = game.id
        let executable = image.path
        // GTA VI's first screen is its account picker, and VORTEX exposes one offline local user.
        let accountKeys = VXPlay.selectsOnlyPlayer(titleID: game.titleID)
            ? FileManager.default.temporaryDirectory
                .appendingPathComponent("Elvora", isDirectory: true)
                .appendingPathComponent("vx-account-\(UUID().uuidString).keys")
            : nil
        // One heavy title job at a time: a report scan must not compete with the runtime's CPU.
        xboxReportTask?.cancel()
        xboxReportRun?.cancel()
        xboxReportTask = nil
        xboxReportRun = nil
        xboxVXTask?.cancel()
        xboxVXStatusTask?.cancel()
        xboxPlayFailure = nil
        xboxPlayFailureGameID = nil
        // Give the launcher's own cached artwork and empty allocator pages back to the Mac
        // before the title starts, so that memory is free for the game.
        MemoryRelief.giveBack()
        xboxVX = XboxVXState(gameID: id, phase: .starting,
                             status: T.text(.xboxPlayStarting), output: nil,
                             performance: nil, log: nil)
        xboxVXTask = Task { [weak self] in
            let outcome = await Task.detached(priority: .userInitiated) { () -> XboxVXOutcome in
                do {
                    let tuning = VXTuningStore().load()
                    let plan = try VXPlay.preparePlay(executable: executable,
                                                      tuning: tuning,
                                                      titleID: game.titleID,
                                                      build: game.version,
                                                      scene: tuning.scene ?? .unknown,
                                                      accountKeys: accountKeys)
                    return .started(try VXPlay.start(plan))
                } catch {
                    return .failed((error as? VXPlay.Failure)?.message ?? error.localizedDescription)
                }
            }.value
            guard let self else {
                if case .started(let session) = outcome {
                    await Task.detached(priority: .userInitiated) {
                        _ = VXPlay.stop(session, timeout: 2)
                    }.value
                }
                return
            }
            guard !Task.isCancelled, self.xboxVX?.gameID == id else {
                if case .started(let session) = outcome {
                    let stopped = await Task.detached(priority: .userInitiated) {
                        VXPlay.stop(session, timeout: 2)
                    }.value
                    // If the forced stop could not reap the process, keep the handle so Stop can
                    // try again instead of dropping the only reference to a live Wine tree.
                    if !stopped.exited, self.xboxVX?.gameID == id {
                        self.xboxVXSession = session
                        self.xboxVX?.phase = .running
                        self.xboxVX?.status = T.text(.xboxVXStillStopping)
                    }
                }
                return
            }
            self.xboxVXTask = nil
            switch outcome {
            case .started(let session):
                self.xboxVXSession = session
                self.vxTail = VXLogTail()
                self.vxUserRequestedAt = nil
                self.vxPlayerConfirmed = false
                self.xboxVX = XboxVXState(gameID: id, phase: .running,
                                          status: T.text(.xboxPlayRunning), output: nil,
                                          performance: session.plan.performance.summary,
                                          log: session.plan.log)
                self.pollVX(id: id, session: session)
            case .failed(let message):
                self.xboxVX = XboxVXState(gameID: id, phase: .failed, status: message,
                                          output: nil, performance: nil, log: nil)
                self.xboxPlayFailure = message
                self.xboxPlayFailureGameID = id
                self.show(T.text(.xboxPlayFailed), symbol: "exclamationmark.triangle.fill")
                self.openXboxReport(game)
            }
        }
        return true
    }

    /// Reads the runtime's log while the title is live and settles the panel when the script ends.
    private func pollVX(id: String, session: VXPlay.Session) {
        xboxVXStatusTask?.cancel()
        xboxVXStatusTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(2))
                guard let self, self.xboxVXSession?.plan.runToken == session.plan.runToken else { return }
                _ = self.vxTail?.poll(session.plan.log)
                let status: VXPlay.Status?
                do {
                    status = try VXPlay.status(head: self.vxTail?.head ?? "",
                                               tail: self.vxTail?.tail ?? [])
                } catch {
                    status = try? VXPlay.status(for: session)
                }
                if let status {
                    self.xboxVX?.status = status.summary
                    self.xboxVX?.output = status.tail.suffix(12).joined(separator: "\n")
                }
                // What the launcher frees while the game runs goes straight back to the Mac.
                MemoryRelief.trimAllocator()
                if !session.process.isRunning {
                    let final = status ?? (try? VXPlay.status(for: session)) ?? VXPlay.Status()
                    self.finishVX(id: id, status: final, session: session)
                    return
                }
                // The account picker is the title's first screen. VORTEX returns one offline
                // local user, so the picker has exactly one choice; press Enter once it has had
                // the measured time to become interactive.
                if session.plan.accountKeys != nil, self.vxTail?.sawUserRequest == true,
                   self.vxUserRequestedAt == nil {
                    self.vxUserRequestedAt = Date()
                }
                if let requested = self.vxUserRequestedAt, !self.vxPlayerConfirmed,
                   Date().timeIntervalSince(requested) >= VXPlay.accountPickerConfirmDelay,
                   VXPlay.confirmDefaultPlayer(session.plan) {
                    self.vxPlayerConfirmed = true
                }
            }
        }
    }

    /// Removes the live session but keeps its last report visible.
    private func finishVX(id: String, status: VXPlay.Status, session: VXPlay.Session) {
        guard xboxVX?.gameID == id else { return }
        xboxVXStatusTask?.cancel()
        xboxVXStatusTask = nil
        xboxVXTask = nil
        xboxVXSession = nil
        vxTail = nil
        vxUserRequestedAt = nil
        vxPlayerConfirmed = false
        if let keys = session.plan.accountKeys { try? FileManager.default.removeItem(at: keys) }
        xboxVX?.phase = .stopped
        if let failure = status.gpuFailure {
            let message: String
            switch failure {
            case .outOfMemory:
                message = T.format(.xboxVXGPUFailed, session.plan.performance.memoryGB)
            case .stoppedQueue:
                message = T.text(.xboxVXGPUStopped)
            }
            xboxVX?.status = message
            show(message, symbol: "exclamationmark.triangle.fill")
        } else {
            xboxVX?.status = status.titleExit.map { T.format(.xboxVXTitleExited, $0) }
                ?? T.text(.xboxPlayStopped)
        }
        let output = status.tail.suffix(12).joined(separator: "\n")
        if !output.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { xboxVX?.output = output }
        if overlay == .xboxReport, selectedGame?.id == id, let game = games.first(where: { $0.id == id }) {
            readXboxReport(game)
        }
    }

    /// Stops the live VORTEX session: cancels a start in progress, or writes the quit file and
    /// waits for the runtime to close its audio streams and exit.
    func stopVX(_ game: Game) {
        guard let state = xboxVX, state.gameID == game.id else { return }
        if state.phase == .starting {
            xboxVX?.phase = .stopping
            xboxVX?.status = T.text(.xboxPlayStopping)
            let id = game.id
            let task = xboxVXTask
            Task { [weak self] in
                _ = await task?.value
                guard let self, self.xboxVX?.gameID == id else { return }
                self.xboxVXTask = nil
                guard self.xboxVXSession == nil else { return }
                self.xboxVX?.phase = .stopped
                self.xboxVX?.status = T.text(.xboxPlayStopped)
                self.show(T.text(.xboxPlayStopped), symbol: "stop.circle")
            }
            return
        }
        guard let session = xboxVXSession, xboxVXStopTask == nil else { return }
        xboxVX?.phase = .stopping
        xboxVX?.status = T.text(.xboxPlayStopping)
        let id = game.id
        let token = session.plan.runToken
        xboxVXStopTask = Task { [weak self] in
            let outcome = await Task.detached(priority: .userInitiated) {
                VXPlay.stop(session, timeout: 20)
            }.value
            guard let self, self.xboxVX?.gameID == id else { return }
            self.xboxVXStopTask = nil
            guard self.xboxVXSession?.plan.runToken == token else { return }
            if outcome.exited {
                let status = (try? VXPlay.status(for: session)) ?? VXPlay.Status()
                self.finishVX(id: id, status: status, session: session)
                self.show(T.text(.xboxPlayStopped), symbol: "stop.circle")
            } else {
                self.xboxVX?.phase = .running
                self.xboxVX?.status = T.text(.xboxVXStillStopping)
            }
        }
    }

    /// Stops a live VORTEX session when the launcher quits.
    func stopVXOnQuit() -> Task<Void, Never>? {
        xboxVXStatusTask?.cancel()
        xboxVXStatusTask = nil
        vxTail = nil
        if let stopping = xboxVXStopTask {
            return Task { @MainActor in _ = await stopping.value }
        }
        if let session = xboxVXSession {
            xboxVXTask?.cancel()
            xboxVXTask = nil
            let token = session.plan.runToken
            return Task { @MainActor [weak self] in
                _ = await Task.detached(priority: .userInitiated) {
                    VXPlay.stop(session, timeout: 5)
                }.value
                if self?.xboxVXSession?.plan.runToken == token {
                    self?.xboxVXSession = nil
                    self?.xboxVX?.phase = .stopped
                    self?.xboxVX?.status = T.text(.xboxPlayStopped)
                }
            }
        }
        guard let task = xboxVXTask else { return nil }
        xboxVXTask = nil
        task.cancel()
        return Task { @MainActor in
            // The outer task waits for the detached start, then stops the session it made.
            _ = await task.value
        }
    }
}
