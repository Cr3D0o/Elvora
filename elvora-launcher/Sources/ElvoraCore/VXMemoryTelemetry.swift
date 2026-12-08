import Darwin
import Foundation

/// A bounded, read-only memory observation of one launched process tree. The VORTEX title is a
/// separate Wine process tree, so this sums its descendants through `ps` and asks the kernel for
/// each process's physical footprint. It never patches the runtime and never writes into a cache.
public struct VXMemorySnapshot: Equatable, Sendable {
    public var residentMB: Double
    /// Sum of `ri_phys_footprint` for the tree, when the kernel reports it.
    public var footprintMB: Double?
    public var cpuPercent: Double
    public var processCount: Int
    public var swapUsedMB: Int?
    public var pressureLevel: Int
    /// The tree's process IDs, sorted. The in-game overlay uses them to identify the title's
    /// window without claiming a window owned by another application.
    public var processIdentifiers: [pid_t]

    public init(residentMB: Double, footprintMB: Double?, cpuPercent: Double,
                processCount: Int, swapUsedMB: Int?, pressureLevel: Int,
                processIdentifiers: [pid_t] = []) {
        self.residentMB = max(0, residentMB)
        self.footprintMB = footprintMB.map { max(0, $0) }
        self.cpuPercent = max(0, cpuPercent)
        self.processCount = max(0, processCount)
        self.swapUsedMB = swapUsedMB.map { max(0, $0) }
        self.pressureLevel = max(0, pressureLevel)
        self.processIdentifiers = processIdentifiers.sorted()
    }

    /// The larger of RSS and physical footprint, so a budget cannot be hidden by RSS alone.
    public var budgetMB: Double {
        max(residentMB, footprintMB ?? 0)
    }

    public var summary: String {
        var parts = [String(format: "RSS %.0f MB", residentMB)]
        if let footprintMB { parts.append(String(format: "footprint %.0f MB", footprintMB)) }
        if let swapUsedMB { parts.append("swap \(swapUsedMB) MB") }
        parts.append("pressure \(pressureLevel)")
        return parts.joined(separator: " · ")
    }
}

public enum VXMemoryTelemetry {
    public static let defaultPressureEventLevel = 2

    /// macOS memory-pressure level: 1 normal, 2 warning, 4 critical. A missing sysctl is reported
    /// as 0 (unknown), never as pressure.
    public static func pressureLevel() -> Int {
        var value: Int32 = 0
        var size = MemoryLayout<Int32>.size
        guard sysctlbyname("kern.memorystatus_vm_pressure_level", &value, &size, nil, 0) == 0 else {
            return 0
        }
        return Int(value)
    }

    /// System-wide swap used, in MiB. The value is evidence for a run, not a per-process charge.
    public static func systemSwapUsedMB() -> Int? {
        var usage = xsw_usage()
        var size = MemoryLayout<xsw_usage>.size
        guard sysctlbyname("vm.swapusage", &usage, &size, nil, 0) == 0 else { return nil }
        return Int(usage.xsu_used / (1 << 20))
    }

    /// Physical footprint for one process. `proc_pid_rusage` is read-only and does not suspend the
    /// target. A process that exits during the walk simply contributes no footprint.
    public static func footprintMB(pid: pid_t) -> Double? {
        guard pid > 0 else { return nil }
        var info = rusage_info_v4()
        let result = withUnsafeMutablePointer(to: &info) { pointer in
            pointer.withMemoryRebound(to: rusage_info_t?.self, capacity: 1) { rebound in
                proc_pid_rusage(pid, RUSAGE_INFO_V4, rebound)
            }
        }
        guard result == 0 else { return nil }
        return Double(info.ri_phys_footprint) / 1_048_576.0
    }

    /// Sums the process tree rooted at `rootPID`. The `ps` output is parsed separately so the
    /// shape and the budget decision are testable without launching Wine.
    public static func sample(rootPID: pid_t) -> VXMemorySnapshot? {
        guard rootPID > 0 else { return nil }
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/ps")
        process.arguments = ["-axo", "pid=,ppid=,pcpu=,rss="]
        let pipe = Pipe()
        process.standardOutput = pipe
        process.standardError = FileHandle.nullDevice
        do {
            try process.run()
            let data = pipe.fileHandleForReading.readDataToEndOfFile()
            process.waitUntilExit()
            guard process.terminationStatus == 0,
                  let text = String(data: data, encoding: .utf8) else { return nil }
            return parse(text, rootPID: rootPID, footprints: { footprintMB(pid: $0) })
        } catch {
            return nil
        }
    }

    public static func parse(_ output: String, rootPID: pid_t,
                             footprints: (pid_t) -> Double? = { _ in nil }) -> VXMemorySnapshot? {
        struct Row { let pid: pid_t; let parent: pid_t; let cpu: Double; let rssKB: Double }
        var rows: [pid_t: Row] = [:]
        for line in output.split(whereSeparator: \.isNewline) {
            let fields = line.split(whereSeparator: { $0 == " " || $0 == "\t" }).compactMap { Double($0) }
            guard fields.count >= 4, let pid = pid_t(exactly: fields[0]),
                  let parent = pid_t(exactly: fields[1]) else { continue }
            rows[pid] = Row(pid: pid, parent: parent, cpu: fields[2], rssKB: fields[3])
        }
        guard rows[rootPID] != nil else { return nil }
        var descendants: Set<pid_t> = [rootPID]
        var changed = true
        while changed {
            changed = false
            for row in rows.values where descendants.contains(row.parent) && !descendants.contains(row.pid) {
                descendants.insert(row.pid)
                changed = true
            }
        }
        let selected = descendants.compactMap { rows[$0] }
        guard !selected.isEmpty else { return nil }
        let footprints = selected.compactMap { footprints($0.pid) }
        let footprint = footprints.isEmpty ? nil : footprints.reduce(0, +)
        return VXMemorySnapshot(residentMB: selected.reduce(0) { $0 + $1.rssKB } / 1_024,
                                footprintMB: footprint,
                                cpuPercent: selected.reduce(0) { $0 + $1.cpu },
                                processCount: selected.count,
                                swapUsedMB: systemSwapUsedMB(),
                                pressureLevel: pressureLevel(),
                                processIdentifiers: descendants.sorted())
    }
}

/// Tracks only the maxima needed for one warm or launch. Samples are intentionally not retained:
/// a long warm cannot grow this state, and the final result keeps the evidence that matters.
public struct VXMemorySampler: Equatable, Sendable {
    public let budgetMB: Int
    public private(set) var sampleCount = 0
    public private(set) var peakResidentMB: Double = 0
    public private(set) var peakFootprintMB: Double = 0
    /// Count of samples that actually carried a kernel physical-footprint value. A zero peak is
    /// not evidence when this is zero.
    public private(set) var footprintSamples = 0
    /// System-wide swap, not a per-process charge.
    public private(set) var peakSystemSwapUsedMB: Int = 0
    public private(set) var pressureEvents = 0
    public private(set) var highestPressureLevel = 0
    private var wasUnderPressure = false

    public init(budgetMB: Int) {
        self.budgetMB = max(1, budgetMB)
    }

    public mutating func observe(_ snapshot: VXMemorySnapshot) {
        sampleCount += 1
        peakResidentMB = max(peakResidentMB, snapshot.residentMB)
        if let footprint = snapshot.footprintMB {
            footprintSamples += 1
            peakFootprintMB = max(peakFootprintMB, footprint)
        }
        peakSystemSwapUsedMB = max(peakSystemSwapUsedMB, snapshot.swapUsedMB ?? 0)
        highestPressureLevel = max(highestPressureLevel, snapshot.pressureLevel)
        let underPressure = snapshot.pressureLevel >= VXMemoryTelemetry.defaultPressureEventLevel
        if underPressure, !wasUnderPressure { pressureEvents += 1 }
        wasUnderPressure = underPressure
    }

    public var overBudget: Bool {
        max(peakResidentMB, peakFootprintMB) > Double(budgetMB)
    }

    public var summary: String {
        var parts = [String(format: "peak RSS %.0f MB", peakResidentMB),
                     String(format: "peak footprint %.0f MB", peakFootprintMB)]
        if peakSystemSwapUsedMB > 0 { parts.append("peak system swap \(peakSystemSwapUsedMB) MB") }
        if pressureEvents > 0 { parts.append("\(pressureEvents) pressure event(s)") }
        return parts.joined(separator: " · ")
    }
}

public enum VXMemoryControl {
    /// One worker whenever the OS already says memory is scarce; two only when it is normal.
    public static func warmWorkers(pressureLevel: Int) -> Int {
        VXWarmPolicy.workers(memoryPressure: pressureLevel >= VXMemoryTelemetry.defaultPressureEventLevel)
    }

    /// A warm stops at the first sample that crosses its explicit budget. The caller must keep the
    /// lock if the process tree cannot be reaped.
    public static func shouldStop(_ sampler: VXMemorySampler,
                                  pressureLevel: Int,
                                  initialPressureLevel: Int) -> String? {
        if sampler.overBudget {
            return "The warm exceeded its \(sampler.budgetMB) MB memory budget (\(sampler.summary))."
        }
        // Starting at warning pressure is handled by launching one worker. Any later increase
        // (including warning to critical) or a first warning after a normal start stops the warm.
        let startedNormal = initialPressureLevel < VXMemoryTelemetry.defaultPressureEventLevel
        let escalated = pressureLevel > initialPressureLevel
        if pressureLevel >= VXMemoryTelemetry.defaultPressureEventLevel,
           sampler.sampleCount > 0, startedNormal || escalated {
            return "The warm crossed macOS memory-pressure level \(pressureLevel); it was stopped to protect the title."
        }
        return nil
    }
}
