import AppKit
import ElvoraCore
import SwiftUI

/// The GPU Memory dashboard: real measurements from the Rust `gpu-spill` backend (ARCANE's
/// external spill layer on the Samsung T7). Four separate groups are always shown apart:
/// physical unified memory, active Metal resources in it, resources evicted to the T7, and the
/// transfer measurements. There is deliberately no summed "VRAM" figure: the T7 is disk backing
/// storage, not memory the GPU can address.
///
/// Opened from Settings → Engine → GPU Memory, or with `elvora gpu-memory status`.

// MARK: - Backend shapes

struct GPUSpillStatus: Decodable {
    struct Device: Decodable {
        let name: String
        let unifiedMemory: Bool
        let physicalMemoryBytes: UInt64
        let recommendedWorkingSetBytes: UInt64
    }

    struct Physical: Decodable {
        let totalBytes: UInt64
        let availableBytes: UInt64
        let usedBytes: UInt64
        let pressure: String
    }

    struct Managed: Decodable {
        let activeBytes: UInt64
        let activeResources: Int
        let evictedBytes: UInt64
        let evictedResources: Int
        let capacityBytes: UInt64
        let reserveBytes: UInt64
    }

    struct Store: Decodable {
        let path: String
        let connected: Bool
        let writable: Bool
        let availableBytes: UInt64
        let totalBytes: UInt64
        let maxBytes: UInt64
        let usedBytes: UInt64
        let fileBytes: UInt64
        let resources: Int
        let valid: Bool
    }

    struct Throughput: Decodable {
        let readBytesPerSecond: Double
        let writeBytesPerSecond: Double
    }

    struct Latency: Decodable {
        let lastRestoreMs: Double
        let averageRestoreMs: Double
        let maxRestoreMs: Double
    }

    struct Counters: Decodable {
        let evictions: UInt64
        let restores: UInt64
        let prefetches: UInt64
        let spillFailures: UInt64
        let restoreFailures: UInt64
        let integrityFailures: UInt64
        let hits: UInt64
        let misses: UInt64
        let hitRate: Double
        let bytesSpilled: UInt64
        let bytesRestored: UInt64
    }

    let enabled: Bool
    let device: Device
    let physical: Physical
    let managed: Managed
    let store: Store
    let throughput: Throughput
    let latency: Latency
    let counters: Counters
    let liveSession: Bool
    let sessionUpdatedAt: String?
}

struct GPUSpillSelfTest: Decodable {
    let passed: Bool
    let checks: [String]
    let storePath: String
    let resources: Int
    let bytes: UInt64
    let writeMiBPerSecond: Double
    let readMiBPerSecond: Double
    let restoreMs: [Double]
}

// MARK: - Model

@MainActor
final class GPUMemoryModel: ObservableObject {
    @Published var status: GPUSpillStatus?
    @Published var errorText: String?
    @Published var selfTest: GPUSpillSelfTest?
    @Published var selfTestError: String?
    @Published var runningSelfTest = false
    @Published var lastRefresh: Date?

    private var polling = false

    /// Polls the backend every two seconds while the dashboard is on screen.
    func runPolling() async {
        if polling { return }
        polling = true
        defer { polling = false }
        while !Task.isCancelled {
            await refresh()
            try? await Task.sleep(nanoseconds: 2_000_000_000)
        }
    }

    func refresh() async {
        let result = await Task.detached(priority: .utility) { () -> Result<[String: Any], Error> in
            do { return .success(try RustBackend.gpuSpill("status")) } catch { return .failure(error) }
        }.value
        switch result {
        case .success(let object):
            do {
                status = try Self.decode(GPUSpillStatus.self, from: object)
                errorText = nil
                lastRefresh = Date()
            } catch {
                errorText = "The GPU spill status could not be read: \(error.localizedDescription)"
            }
        case .failure(let error):
            errorText = Self.message(for: error)
        }
    }

    func runSelfTest() async {
        guard !runningSelfTest else { return }
        runningSelfTest = true
        selfTestError = nil
        defer { runningSelfTest = false }
        let result = await Task.detached(priority: .userInitiated) { () -> Result<[String: Any], Error> in
            do { return .success(try RustBackend.gpuSpill("self-test")) } catch { return .failure(error) }
        }.value
        switch result {
        case .success(let object):
            do {
                selfTest = try Self.decode(GPUSpillSelfTest.self, from: object)
            } catch {
                selfTestError = "The self-test result could not be read: \(error.localizedDescription)"
            }
            await refresh()
        case .failure(let error):
            selfTestError = Self.message(for: error)
        }
    }

    private static func decode<T: Decodable>(_ type: T.Type, from object: [String: Any]) throws -> T {
        let data = try JSONSerialization.data(withJSONObject: object, options: [])
        return try JSONDecoder().decode(type, from: data)
    }

    private static func message(for error: Error) -> String {
        if let failure = error as? RustBackend.Failure { return failure.message }
        return error.localizedDescription
    }
}

// MARK: - Formatting

private func gpuBytes(_ bytes: UInt64) -> String {
    let value = Double(bytes)
    if value >= 1_073_741_824 { return String(format: "%.2f GiB", value / 1_073_741_824) }
    if value >= 1_048_576 { return String(format: "%.1f MiB", value / 1_048_576) }
    if value >= 1024 { return String(format: "%.0f KiB", value / 1024) }
    return "\(bytes) B"
}

private func gpuRate(_ bytesPerSecond: Double) -> String {
    String(format: "%.1f MiB/s", bytesPerSecond / 1_048_576)
}

private func gpuLatency(_ milliseconds: Double) -> String {
    String(format: "%.1f ms", milliseconds)
}

// MARK: - View

struct GPUMemoryDashboardView: View {
    @StateObject private var model = GPUMemoryModel()

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                header
                if let status = model.status {
                    connectionBanner(status)
                    physicalCard(status)
                    activeCard(status)
                    evictedCard(status)
                    performanceCard(status)
                } else if let error = model.errorText {
                    unavailableCard(error)
                } else {
                    ProgressView("Reading GPU memory…").padding(.vertical, 24)
                }
                selfTestCard
                if model.status != nil, let error = model.errorText {
                    Text(error).font(.caption).foregroundStyle(.orange)
                }
                footnote
            }
            .padding(18)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .frame(minWidth: 640, minHeight: 560)
        .background(Color(nsColor: .windowBackgroundColor))
        .task { await model.runPolling() }
        .accessibilityIdentifier("gpuMemoryDashboard")
    }

    private var header: some View {
        HStack(alignment: .firstTextBaseline) {
            VStack(alignment: .leading, spacing: 3) {
                Text("GPU Memory").font(.title2.weight(.semibold))
                Text("Unified memory, active Metal resources and the external spill store on the Samsung T7.")
                    .font(.callout).foregroundStyle(.secondary)
            }
            Spacer()
            if let refreshed = model.lastRefresh {
                Text("Updated \(refreshed.formatted(date: .omitted, time: .standard))")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
    }

    private func connectionBanner(_ status: GPUSpillStatus) -> some View {
        let store = status.store
        let tone: Color = !status.enabled ? .secondary : (store.connected && store.writable ? .green : .orange)
        let title: String
        let detail: String
        if !status.enabled {
            title = "External spill is off"
            detail = "ELVORA_GPU_SPILL=0 is set. Resources stay in unified memory."
        } else if store.connected && store.writable {
            title = "Samsung T7: connected and writable"
            detail = store.path
        } else if store.connected {
            title = "Samsung T7: read-only"
            detail = "Fallback: resources stay in unified memory. \(store.path)"
        } else {
            title = "Samsung T7: not connected"
            detail = "Fallback: resources stay in unified memory. Expected at \(store.path)"
        }
        return HStack(alignment: .top, spacing: 10) {
            Circle().fill(tone).frame(width: 10, height: 10).padding(.top, 5)
            VStack(alignment: .leading, spacing: 2) {
                Text(title).font(.callout.weight(.semibold))
                Text(detail).font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
            }
            Spacer()
        }
        .padding(12)
        .background(RoundedRectangle(cornerRadius: 10).fill(tone.opacity(0.12)))
        .overlay(RoundedRectangle(cornerRadius: 10).stroke(tone.opacity(0.35), lineWidth: 1))
        .accessibilityIdentifier("gpuMemoryT7Status")
    }

    private func physicalCard(_ status: GPUSpillStatus) -> some View {
        let p = status.physical
        return GPUMemoryCard(title: "1 · Physical unified memory", symbol: "memorychip",
                             subtitle: "This Mac's RAM, shared by the CPU and the GPU. Not a separate VRAM pool.") {
            GPUMemoryRow(label: "Total", value: gpuBytes(p.totalBytes))
            GPUMemoryRow(label: "Available", value: gpuBytes(p.availableBytes))
            GPUMemoryRow(label: "Used", value: gpuBytes(p.usedBytes))
            GPUMemoryRow(label: "Memory pressure", value: p.pressure, tone: pressureTone(p.pressure))
            GPUMemoryRow(label: "Metal device", value: status.device.name.isEmpty ? "—" : status.device.name)
            GPUMemoryRow(label: "Recommended working set", value: gpuBytes(status.device.recommendedWorkingSetBytes))
        }
    }

    private func activeCard(_ status: GPUSpillStatus) -> some View {
        let m = status.managed
        return GPUMemoryCard(title: "2 · Active Metal resources", symbol: "square.stack.3d.up",
                             subtitle: "Resources Elvora's spill layer currently keeps in unified memory.") {
            GPUMemoryRow(label: "Active resources", value: "\(m.activeResources) · \(gpuBytes(m.activeBytes))")
            GPUMemoryRow(label: "Evictable capacity", value: gpuBytes(m.capacityBytes))
            GPUMemoryRow(label: "Reserve kept in RAM", value: gpuBytes(m.reserveBytes))
            GPUMemoryRow(label: "Evicted resources", value: "\(m.evictedResources) · \(gpuBytes(m.evictedBytes))", tone: .blue)
        }
    }

    private func evictedCard(_ status: GPUSpillStatus) -> some View {
        let s = status.store
        return GPUMemoryCard(title: "3 · Evicted on the Samsung T7 (disk-backed)", symbol: "externaldrive",
                             subtitle: "Stored in the backing-store file. The GPU cannot read these until they are restored into unified memory.") {
            GPUMemoryRow(label: "Evicted resources on disk", value: "\(s.resources) · \(gpuBytes(s.usedBytes))")
            GPUMemoryRow(label: "Store file", value: s.valid ? "valid" : "not created yet", tone: s.valid ? .primary : .secondary)
            GPUMemoryRow(label: "Store limit", value: gpuBytes(s.maxBytes))
            GPUMemoryRow(label: "Store file size", value: gpuBytes(s.fileBytes))
            GPUMemoryRow(label: "T7 volume free", value: gpuBytes(s.availableBytes))
            GPUMemoryRow(label: "T7 volume total", value: gpuBytes(s.totalBytes))
            GPUMemoryRow(label: "Backing file", value: s.path, monospaced: true)
        }
    }

    private func performanceCard(_ status: GPUSpillStatus) -> some View {
        let c = status.counters
        let l = status.latency
        return GPUMemoryCard(title: "4 · Spill performance", symbol: "speedometer",
                             subtitle: "Measured transfers between unified memory and the T7 backing store.") {
            GPUMemoryRow(label: "SSD read throughput", value: gpuRate(status.throughput.readBytesPerSecond))
            GPUMemoryRow(label: "SSD write throughput", value: gpuRate(status.throughput.writeBytesPerSecond))
            GPUMemoryRow(label: "Restore latency (last)", value: gpuLatency(l.lastRestoreMs))
            GPUMemoryRow(label: "Restore latency (average)", value: gpuLatency(l.averageRestoreMs))
            GPUMemoryRow(label: "Restore latency (max)", value: gpuLatency(l.maxRestoreMs))
            GPUMemoryRow(label: "Evictions", value: "\(c.evictions) · \(gpuBytes(c.bytesSpilled)) written")
            GPUMemoryRow(label: "Restores", value: "\(c.restores) · \(gpuBytes(c.bytesRestored)) read")
            GPUMemoryRow(label: "Prefetches", value: "\(c.prefetches)")
            GPUMemoryRow(label: "Cache hit rate", value: String(format: "%.1f %% (%llu hits, %llu misses)", c.hitRate * 100, c.hits, c.misses))
            GPUMemoryRow(label: "Spill failures", value: "\(c.spillFailures)", tone: c.spillFailures > 0 ? .orange : .primary)
            GPUMemoryRow(label: "Restore failures", value: "\(c.restoreFailures)", tone: c.restoreFailures > 0 ? .orange : .primary)
            GPUMemoryRow(label: "Integrity failures", value: "\(c.integrityFailures)", tone: c.integrityFailures > 0 ? .red : .primary)
        }
    }

    private func unavailableCard(_ error: String) -> some View {
        GPUMemoryCard(title: "GPU spill layer unavailable", symbol: "exclamationmark.triangle", subtitle: nil) {
            Text(error).font(.callout).foregroundStyle(.orange).textSelection(.enabled)
            Text("The elvora-backend gpu-spill command must be present in this build.").font(.caption).foregroundStyle(.secondary)
        }
    }

    private var selfTestCard: some View {
        GPUMemoryCard(title: "Self-test on this Mac", symbol: "checkmark.shield",
                      subtitle: "Creates real Metal buffers, writes them to the T7 backing store, drops them, restores them and compares every byte.") {
            HStack(spacing: 10) {
                Button(model.runningSelfTest ? "Running…" : "Run self-test") {
                    Task { await model.runSelfTest() }
                }
                .disabled(model.runningSelfTest)
                .accessibilityIdentifier("gpuMemorySelfTest")
                if let result = model.selfTest {
                    Text(result.passed ? "Passed" : "Failed")
                        .font(.callout.weight(.semibold))
                        .foregroundStyle(result.passed ? .green : .red)
                        .accessibilityIdentifier("gpuMemorySelfTestResult")
                }
            }
            if let error = model.selfTestError {
                Text(error).font(.caption).foregroundStyle(.orange).textSelection(.enabled)
            }
            if let result = model.selfTest {
                Text(String(format: "%d resources · %@ · write %.1f MiB/s · read %.1f MiB/s · restore %@",
                            result.resources, gpuBytes(result.bytes), result.writeMiBPerSecond, result.readMiBPerSecond,
                            result.restoreMs.map { String(format: "%.1f ms", $0) }.joined(separator: ", ")))
                    .font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
                ForEach(Array(result.checks.enumerated()), id: \.offset) { _, check in
                    Text("• \(check)").font(.caption).textSelection(.enabled)
                }
                Text(result.storePath).font(.caption2.monospaced()).foregroundStyle(.secondary).textSelection(.enabled)
            }
        }
    }

    private var footnote: some View {
        Text("The T7 is disk backing storage, not physical RAM and not Metal memory. Evicted bytes are counted apart from unified memory and are never reported as VRAM.")
            .font(.caption).foregroundStyle(.secondary)
    }

    private func pressureTone(_ pressure: String) -> Color {
        switch pressure {
        case "critical": return .red
        case "warn": return .orange
        default: return .primary
        }
    }
}

// MARK: - Building blocks

private struct GPUMemoryCard<Content: View>: View {
    let title: String
    let symbol: String
    let subtitle: String?
    @ViewBuilder let content: () -> Content

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                Image(systemName: symbol).foregroundStyle(.secondary)
                Text(title).font(.headline)
            }
            if let subtitle {
                Text(subtitle).font(.caption).foregroundStyle(.secondary)
            }
            Divider()
            content()
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 12).fill(Color(nsColor: .controlBackgroundColor)))
        .overlay(RoundedRectangle(cornerRadius: 12).stroke(Color.primary.opacity(0.08), lineWidth: 1))
    }
}

private struct GPUMemoryRow: View {
    let label: String
    let value: String
    var tone: Color = .primary
    var monospaced = false

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 12) {
            Text(label).font(.callout).foregroundStyle(.secondary)
            Spacer(minLength: 12)
            Text(value)
                .font(monospaced ? .caption.monospaced() : .callout.weight(.medium))
                .foregroundStyle(tone)
                .multilineTextAlignment(.trailing)
                .textSelection(.enabled)
        }
    }
}

// MARK: - Window

@MainActor
private final class GPUMemoryWindowPresenter: NSObject {
    static let shared = GPUMemoryWindowPresenter()
    private var window: NSWindow?

    func show() {
        if let window {
            window.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
            return
        }
        let hosting = NSHostingController(rootView: GPUMemoryDashboardView())
        let window = NSWindow(contentViewController: hosting)
        window.title = "Elvora GPU Memory"
        window.styleMask = [.titled, .closable, .miniaturizable, .resizable]
        window.isReleasedWhenClosed = false
        window.setContentSize(NSSize(width: 760, height: 820))
        window.center()
        self.window = window
        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }
}

/// The Settings → Engine "GPU Memory…" entry point.
enum GPUMemoryPanel {
    @MainActor
    static func show() {
        GPUMemoryWindowPresenter.shared.show()
    }
}
