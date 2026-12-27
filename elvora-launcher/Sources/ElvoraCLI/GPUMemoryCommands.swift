import ElvoraCore
import Foundation

/// `elvora gpu-memory …`: the external GPU memory spill layer on the Samsung T7 (ARCANE's
/// `arcane-platform::spill` through the Rust `gpu-spill` backend command). Every value printed
/// here is read from the backend; physical unified memory, active Metal resources and resources
/// evicted to the T7 are separate groups and are never added into one "VRAM" figure.

private func gpuSpillBackend(_ action: String) throws -> [String: Any] {
    do {
        return try RustBackend.gpuSpill(action)
    } catch {
        throw CLIError("GPU_SPILL_BACKEND_FAILED", "The gpu-spill backend command failed: \(error.localizedDescription)", exit: 9)
    }
}

private func gpuDict(_ value: Any?) -> [String: Any] {
    value as? [String: Any] ?? [:]
}

private func gpuNumber(_ value: Any?) -> Double {
    if let number = value as? NSNumber { return number.doubleValue }
    if let number = value as? Double { return number }
    if let number = value as? Int { return Double(number) }
    return 0
}

private func gpuText(_ value: Any?, _ fallback: String = "—") -> String {
    if let text = value as? String { return text }
    if let flag = value as? Bool { return flag ? "yes" : "no" }
    if let number = value as? NSNumber { return number.stringValue }
    return fallback
}

private func gpuBytes(_ bytes: Double) -> String {
    if bytes >= 1_073_741_824 { return String(format: "%.2f GiB", bytes / 1_073_741_824) }
    if bytes >= 1_048_576 { return String(format: "%.1f MiB", bytes / 1_048_576) }
    if bytes >= 1024 { return String(format: "%.0f KiB", bytes / 1024) }
    return String(format: "%.0f B", bytes)
}

func gpuMemoryHuman(_ status: [String: Any]) -> String {
    let device = gpuDict(status["device"])
    let physical = gpuDict(status["physical"])
    let managed = gpuDict(status["managed"])
    let store = gpuDict(status["store"])
    let throughput = gpuDict(status["throughput"])
    let latency = gpuDict(status["latency"])
    let counters = gpuDict(status["counters"])

    var lines: [String] = []
    lines.append("Elvora GPU memory")
    lines.append("Device: \(gpuText(device["name"])) · unified memory \(gpuText(device["unifiedMemory"])) · recommended working set \(gpuBytes(gpuNumber(device["recommendedWorkingSetBytes"])))")
    lines.append("Spill enabled: \(gpuText(status["enabled"]))")
    lines.append("")
    lines.append("Physical unified memory (this Mac's RAM, shared by CPU and GPU):")
    lines.append("  total \(gpuBytes(gpuNumber(physical["totalBytes"]))) · available \(gpuBytes(gpuNumber(physical["availableBytes"]))) · used \(gpuBytes(gpuNumber(physical["usedBytes"]))) · pressure \(gpuText(physical["pressure"]))")
    lines.append("")
    lines.append("Active Metal resources (kept in unified memory):")
    lines.append("  \(gpuText(managed["activeResources"])) resources · \(gpuBytes(gpuNumber(managed["activeBytes"]))) · evictable capacity \(gpuBytes(gpuNumber(managed["capacityBytes"]))) · reserve \(gpuBytes(gpuNumber(managed["reserveBytes"])))")
    lines.append("")
    let connected = store["connected"] as? Bool ?? false
    let writable = store["writable"] as? Bool ?? false
    lines.append("Evicted on the Samsung T7 (disk-backed, not GPU memory):")
    lines.append("  T7 connected: \(connected ? "yes" : "no") · writable: \(writable ? "yes" : "no") · store valid: \(gpuText(store["valid"]))")
    if !(connected && writable) {
        lines.append("  fallback: resources stay in unified memory until the store is available")
    }
    lines.append("  store: \(gpuText(store["path"]))")
    lines.append("  evicted \(gpuText(store["resources"])) resources · \(gpuBytes(gpuNumber(store["usedBytes"]))) used · limit \(gpuBytes(gpuNumber(store["maxBytes"]))) · file \(gpuBytes(gpuNumber(store["fileBytes"])))")
    lines.append("  T7 volume: \(gpuBytes(gpuNumber(store["availableBytes"]))) free of \(gpuBytes(gpuNumber(store["totalBytes"])))")
    lines.append("")
    lines.append("Spill performance:")
    lines.append(String(format: "  SSD read %.1f MiB/s · SSD write %.1f MiB/s", gpuNumber(throughput["readBytesPerSecond"]) / 1_048_576, gpuNumber(throughput["writeBytesPerSecond"]) / 1_048_576))
    lines.append(String(format: "  restore latency last %.1f ms · average %.1f ms · max %.1f ms", gpuNumber(latency["lastRestoreMs"]), gpuNumber(latency["averageRestoreMs"]), gpuNumber(latency["maxRestoreMs"])))
    lines.append(String(format: "  evictions %@ (%@ written) · restores %@ (%@ read) · prefetches %@",
                        gpuText(counters["evictions"]), gpuBytes(gpuNumber(counters["bytesSpilled"])),
                        gpuText(counters["restores"]), gpuBytes(gpuNumber(counters["bytesRestored"])),
                        gpuText(counters["prefetches"])))
    lines.append(String(format: "  cache hit rate %.1f%% (%@ hits, %@ misses) · spill failures %@ · restore failures %@ · integrity failures %@",
                        gpuNumber(counters["hitRate"]) * 100, gpuText(counters["hits"]), gpuText(counters["misses"]),
                        gpuText(counters["spillFailures"]), gpuText(counters["restoreFailures"]), gpuText(counters["integrityFailures"])))
    let updated = (status["sessionUpdatedAt"] as? String).map { " (updated \($0))" } ?? ""
    lines.append("  live engine session: \(gpuText(status["liveSession"]))" + updated)
    return lines.joined(separator: "\n")
}

func gpuMemoryStatus() throws -> CLIOutcome {
    let status = try gpuSpillBackend("status")
    return CLIOutcome(data: status, human: gpuMemoryHuman(status))
}

func gpuMemorySelfTest() throws -> CLIOutcome {
    let result = try gpuSpillBackend("self-test")
    let passed = result["passed"] as? Bool ?? false
    let checks = result["checks"] as? [String] ?? []
    let restore = (result["restoreMs"] as? [Any])?.map { String(format: "%.1f ms", gpuNumber($0)) }.joined(separator: ", ") ?? "—"
    var lines = [
        "GPU spill self-test (real Metal buffers through the T7 backing store): \(passed ? "PASSED" : "FAILED")",
        "  store: \(gpuText(result["storePath"]))",
        "  resources: \(gpuText(result["resources"])) · bytes: \(gpuBytes(gpuNumber(result["bytes"])))",
        String(format: "  write %.1f MiB/s · read %.1f MiB/s · restore latency %@", gpuNumber(result["writeMiBPerSecond"]), gpuNumber(result["readMiBPerSecond"]), restore),
    ]
    lines += checks.map { "  • \($0)" }
    return CLIOutcome(data: result, human: lines.joined(separator: "\n"), exit: passed ? 0 : 1)
}

func gpuMemoryBenchmark() throws -> CLIOutcome {
    let result = try gpuSpillBackend("benchmark")
    let noSpill = gpuDict(result["noSpill"])
    let withSpill = gpuDict(result["withSpill"])
    let bytes = gpuBytes(gpuNumber(noSpill["bytes"]))
    var lines = ["GPU spill benchmark (one Metal workload in memory, then the same workload spilled through the T7):"]
    lines.append(String(format: "  without spill: %@ in %.1f ms (%.1f MiB/s)", bytes, gpuNumber(noSpill["milliseconds"]), gpuNumber(noSpill["mebibytesPerSecond"])))
    lines.append(String(format: "  with spill: spill %.1f ms · restore %.1f ms (write %.1f MiB/s, read %.1f MiB/s)", gpuNumber(withSpill["spillMilliseconds"]), gpuNumber(withSpill["restoreMilliseconds"]), gpuNumber(withSpill["writeMiBPerSecond"]), gpuNumber(withSpill["readMiBPerSecond"])))
    lines.append("  store: \(gpuText(result["storePath"]))")
    return CLIOutcome(data: result, human: lines.joined(separator: "\n"))
}
