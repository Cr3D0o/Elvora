import ElvoraCore
import Foundation

/// The only Elvora-owned performance capture in this build. VORTEX runs a shell, Wine and the title,
/// so the launcher can measure that process tree's CPU and resident memory without patching the
/// GPL runtime. It deliberately records `realOther` and `frameMetricsAvailable: false`: host work
/// is evidence, but it is not a real GTA VI frame or an FPS claim.
extension AppModel {
    func startVXCapture(game: Game, session: VXPlay.Session) {
        let engine = PerformanceEngine.vx
        let profile = session.plan.performance.mode == .checkout
            ? "checkout-default" : session.plan.profile
        let fingerprint = PerformanceFingerprint(
            engine: engine,
            titleID: game.titleID,
            gameBuild: game.version,
            scene: "live-launch",
            input: "launcher",
            machine: ProcessInfo.processInfo.hostName,
            os: ProcessInfo.processInfo.operatingSystemVersionString)
        let provenance = PerformanceProvenance(
            captureID: session.plan.runToken,
            engine: engine,
            method: "vx-process-tree-ps",
            launcherVersion: Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String,
            sampleIntervalSeconds: 6,
            frameMetricsAvailable: false)
        try? PerformanceLaunchLedger().record(captureID: session.plan.runToken, engine: engine)
        vxCapture = PerformanceCapture(fingerprint: fingerprint, profile: profile,
                                       source: .realOther, provenance: provenance)
        vxCaptureStarted = Date()
        vxCaptureSampling = false
        vxCapturePeakResidentMB = nil
        vxCapturePeakSwapMB = nil
        vxCapturePressureEvents = 0
        vxCaptureWasUnderPressure = false
    }

    func sampleVXCapture(processIdentifier: Int32) {
        guard vxCapture != nil, !vxCaptureSampling else { return }
        vxCaptureSampling = true
        Task { [weak self] in
            let sample = await Task.detached(priority: .utility) {
                VXMemoryTelemetry.sample(rootPID: processIdentifier)
            }.value
            guard let self else { return }
            self.vxCaptureSampling = false
            guard let sample, var capture = self.vxCapture, let start = self.vxCaptureStarted else { return }
            capture.record(atSeconds: Date().timeIntervalSince(start),
                           cpuPercent: sample.cpuPercent, residentMB: sample.residentMB,
                           swapMB: Double(sample.swapUsedMB ?? 0))
            self.vxCapture = capture
            self.vxCapturePeakResidentMB = max(self.vxCapturePeakResidentMB ?? 0, sample.residentMB)
            if let swap = sample.swapUsedMB {
                self.vxCapturePeakSwapMB = max(self.vxCapturePeakSwapMB ?? 0, swap)
            }
            let underPressure = sample.pressureLevel >= VXMemoryTelemetry.defaultPressureEventLevel
            if underPressure, !self.vxCaptureWasUnderPressure {
                self.vxCapturePressureEvents += 1
            }
            self.vxCaptureWasUnderPressure = underPressure
        }
    }

    func finishVXCapture() {
        guard let capture = vxCapture else { return }
        let peakResident = capture.samples.map(\.residentMB).max()
        let peakSwap = capture.samples.map(\.swapMB).max().map { Int($0) }
        if let peakResident { vxCapturePeakResidentMB = max(vxCapturePeakResidentMB ?? 0, peakResident) }
        if let peakSwap { vxCapturePeakSwapMB = max(vxCapturePeakSwapMB ?? 0, peakSwap) }
        vxCapture = nil
        vxCaptureStarted = nil
        vxCaptureSampling = false
        guard !capture.samples.isEmpty else { return }
        let run = capture.makeRun(warmupSeconds: 5,
                                  notes: "VORTEX host-process capture; no frame metrics; not a GTA VI FPS claim.")
        try? PerformanceStore().save(run)
    }
}