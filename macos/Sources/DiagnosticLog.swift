import AppKit
import Darwin
import Foundation

/// Opt-in diagnostic logging scoped to ~/.portquarry/Diagnostics (avoids macOS TCC prompts).
enum DiagnosticLog {
    static let enabledKey = "diagnosticLog"

    private static let lock = NSLock()
    private static var active = false

    static var storageRoot: URL {
        if let custom = ProcessInfo.processInfo.environment["PQ_DATA_HOME"], !custom.isEmpty {
            return URL(fileURLWithPath: custom, isDirectory: true)
        }
        return FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent(".portquarry", isDirectory: true)
    }

    static var directory: URL {
        storageRoot.appendingPathComponent("Diagnostics", isDirectory: true)
    }

    static var logFile: URL {
        directory.appendingPathComponent("diagnostic.log")
    }

    static func startIfEnabled(firmwareInstalled: Bool) {
        guard UserDefaults.standard.bool(forKey: enabledKey) else { return }
        start(firmwareInstalled: firmwareInstalled)
    }

    static func start(firmwareInstalled: Bool) {
        lock.lock()
        let alreadyActive = active
        lock.unlock()
        if alreadyActive { return }
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        if pq_diagnostics_start(logFile.path) {
            lock.lock()
            active = true
            lock.unlock()
            let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "dev"
            let os = ProcessInfo.processInfo.operatingSystemVersionString
            write("session started: PortQuarry macOS \(version), macOS \(os), firmware=\(firmwareInstalled), mem=\(footprintMegabytes())MB")
        }
    }

    static func stop() {
        lock.lock()
        let wasActive = active
        active = false
        lock.unlock()
        if wasActive {
            write("diagnostic logging stopped")
            pq_diagnostics_stop()
        }
    }

    static func write(_ message: String) {
        let timestamp = ISO8601DateFormatter().string(from: Date())
        let line = "[\(timestamp)] PortQuarry: \(message)\n"
        lock.lock()
        let isActive = active
        lock.unlock()
        guard isActive else { return }
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        if let data = line.data(using: .utf8) {
            if let handle = try? FileHandle(forWritingTo: logFile) {
                _ = try? handle.seekToEnd()
                try? handle.write(contentsOf: data)
                try? handle.close()
            } else {
                try? data.write(to: logFile, options: .atomic)
            }
        }
    }

    static func footprintMegabytes() -> Int {
        var memory = task_vm_info_data_t()
        var count = mach_msg_type_number_t(MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<integer_t>.size)
        let result = withUnsafeMutablePointer(to: &memory) {
            $0.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
                task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), $0, &count)
            }
        }
        return result == KERN_SUCCESS ? Int(memory.phys_footprint >> 20) : 0
    }

    @MainActor
    static func revealLogInFinder() -> Bool {
        guard FileManager.default.fileExists(atPath: logFile.path) else { return false }
        NSWorkspace.shared.activateFileViewerSelecting([logFile])
        return true
    }
}
