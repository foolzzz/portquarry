import Foundation

/// A dedicated worker thread owns the Rust ARMv7 interpreter/JIT and feeds it host input events.
final class RustGuest {
    enum Source {
        case home([URL], documents: URL, network: Bool)
        case executable(String, network: Bool)
        case systemApp(String, network: Bool, url: String?)
        case application(URL, network: Bool, autoplay: Bool, continuous: Bool)
    }

    private struct Shortcut {
        let identifier: String
        let network: Bool
        let url: String?
        let failed: (String) -> Void
    }

    enum ApplicationChange {
        case install(URL, documents: URL)
        case uninstall(URL)
    }

    private struct PendingChange {
        let change: ApplicationChange
        let failed: (String) -> Void
    }

    private let lock = NSCondition()
    private let exitSemaphore = DispatchSemaphore(value: 0)
    private var pendingChanges: [PendingChange] = []
    private var stopping = false
    private var returningHome = false
    private var releasingMemory = false
    private var pendingShortcut: Shortcut?
    private var pauseCompletion: (() -> Void)?
    private var active = true
    private var sound: Bool
    private let frame: (UnsafeRawPointer, Int, Int, UnsafeMutableRawPointer, Bool) -> Void

    init(sound: Bool, frame: @escaping (UnsafeRawPointer, Int, Int, UnsafeMutableRawPointer, Bool) -> Void) {
        self.sound = sound
        self.frame = frame
    }

    func start(firmware: URL, data: URL, legacyData: URL, source: Source,
               removalRequested: @escaping (URL) -> Void, finished: @escaping @MainActor (String?) -> Void) {
        let thread = Thread { [self] in
            let error = run(firmware: firmware, data: data, legacyData: legacyData, source: source,
                            removalRequested: removalRequested)
            exitSemaphore.signal()
            DispatchQueue.main.async { finished(error) }
        }
        thread.name = "PortQuarry Rust guest"
        thread.qualityOfService = .userInteractive
        thread.start()
    }

    func touch(_ phase: String, finger: UInt32, x: CGFloat, y: CGFloat, at time: TimeInterval) {
        let code: UInt32
        switch phase {
        case "down": code = 1
        case "move": code = 2
        case "up": code = 6
        case "cancel": code = 8
        default: return
        }
        let age = max(0, ProcessInfo.processInfo.systemUptime - time)
        pq_guest_touch(finger, code, Float(x), Float(y), UInt64(age * 1000))
    }

    func stop() {
        lock.lock()
        stopping = true
        lock.signal()
        lock.unlock()
    }

    /// Requests shutdown and waits briefly so guest preferences flush cleanly before macOS terminates the process.
    func stopAndWait(timeout: TimeInterval = 1.2) {
        stop()
        _ = exitSemaphore.wait(timeout: .now() + timeout)
    }

    func releaseMemory() {
        lock.lock()
        releasingMemory = true
        lock.signal()
        lock.unlock()
    }

    func returnHome() {
        lock.lock()
        returningHome = true
        pendingShortcut = nil
        lock.unlock()
    }

    func openShortcut(_ identifier: String, network: Bool, url: String?, failed: @escaping (String) -> Void) {
        lock.lock()
        pendingShortcut = Shortcut(identifier: identifier, network: network, url: url, failed: failed)
        lock.unlock()
    }

    func changeApplication(_ change: ApplicationChange, failed: @escaping (String) -> Void) {
        lock.lock()
        pendingChanges.append(PendingChange(change: change, failed: failed))
        lock.unlock()
    }

    func setActive(_ active: Bool, onPause: (() -> Void)? = nil) {
        lock.lock()
        self.active = active
        if let onPause { pauseCompletion = onPause }
        lock.signal()
        lock.unlock()
    }

    var playsSound: Bool {
        lock.lock()
        defer { lock.unlock() }
        return sound
    }

    func setSound(_ sound: Bool) {
        lock.lock()
        self.sound = sound
        lock.unlock()
    }

    private func run(firmware: URL, data: URL, legacyData: URL, source: Source,
                     removalRequested: @escaping (URL) -> Void) -> String? {
        var error = [CChar](repeating: 0, count: 512)
        let bitmapAcceleration = ProcessInfo.processInfo.environment["PQ_BITMAP_ACCEL"]
            .map { $0 != "0" }
            ?? (UserDefaults.standard.object(forKey: "bitmapAcceleration") as? Bool ?? true)
        pq_guest_set_bitmap_acceleration(bitmapAcceleration)
        pq_guest_set_uikit_window_server(UserDefaults.standard.object(forKey: "uikitWindowServer") as? Bool ?? true)

        let files = FileManager.default
        if !files.fileExists(atPath: data.path), files.fileExists(atPath: legacyData.path) {
            guard pq_guest_migrate_data(firmware.path, data.path, legacyData.path, &error, error.count) else {
                return String(cString: error)
            }
        }

        let opened: Bool
        let continuous: Bool
        switch source {
        case .home(let applications, let documents, let network):
            guard let list = try? PropertyListSerialization.data(
                fromPropertyList: applications.map(\.path), format: .binary, options: 0
            ) else {
                return "无法构建已安装应用列表。"
            }
            opened = list.withUnsafeBytes { bytes in
                pq_guest_open_home(
                    firmware.path, data.path, NSTemporaryDirectory(), documents.path,
                    bytes.bindMemory(to: UInt8.self).baseAddress, bytes.count, network, &error, error.count
                )
            }
            continuous = false
        case .executable(let executable, let network):
            opened = pq_guest_open(firmware.path, executable, data.path, network, &error, error.count)
            continuous = false
        case .systemApp(let identifier, let network, let url):
            opened = pq_guest_open_system_app(firmware.path, data.path, identifier, network, url, &error, error.count)
            continuous = false
        case .application(let application, let network, let autoplay, let drawsContinuously):
            opened = pq_guest_open_application(
                firmware.path, application.path, NSTemporaryDirectory(), data.path, network, autoplay, &error, error.count
            )
            continuous = drawsContinuously
        }
        guard opened else { return String(cString: error) }

        defer { pq_guest_close() }

        let context = Unmanaged.passUnretained(self).toOpaque()
        let draw: pq_frame_handler = { context, pixels, width, height, owner, jitActive in
            guard let context, let pixels, let owner else {
                pq_guest_release_frame(owner)
                return
            }
            Unmanaged<RustGuest>.fromOpaque(context).takeUnretainedValue()
                .frame(pixels, Int(width), Int(height), owner, jitActive)
        }

        var firstFrame = true
        var firstFrameTimeRemaining = 45.0
        let frameInterval = 1.0 / 60.0
        var frameDeadline = TimeInterval.zero
        var playingSound: Bool?
        var wasActive = true
        var removalPath = [CChar](repeating: 0, count: Int(PATH_MAX))

        while true {
            lock.lock()
            let stop = stopping
            let home = returningHome
            let releaseMemory = releasingMemory
            releasingMemory = false
            let active = self.active
            let pauseCompletion = self.pauseCompletion
            self.pauseCompletion = nil
            let save = stop || (!active && wasActive) || pauseCompletion != nil
            let resume = active && (!wasActive || save) && !stop
            wasActive = active
            let playSound = sound && active
            let shortcut = active ? pendingShortcut : nil
            let changes = active ? pendingChanges : []
            if active {
                pendingChanges.removeAll()
                returningHome = false
                pendingShortcut = nil
            }
            lock.unlock()

            if save { pq_guest_set_foreground(false) }
            if let pauseCompletion { DispatchQueue.main.async { pauseCompletion() } }
            if stop { return nil }
            if releaseMemory { pq_guest_release_suspended() }
            if resume { pq_guest_set_foreground(true) }

            if playingSound != playSound {
                pq_guest_set_sound(playSound)
                playingSound = playSound
            }

            for pending in changes {
                let applied: Bool
                switch pending.change {
                case .install(let application, let documents):
                    applied = pq_guest_install_application(
                        application.path, NSTemporaryDirectory(), documents.path, &error, error.count
                    )
                case .uninstall(let application):
                    error[0] = 0
                    applied = pq_guest_uninstall_application(application.path)
                }
                if !applied {
                    let reason = String(cString: error)
                    DispatchQueue.main.async { pending.failed(reason) }
                }
            }

            if active {
                if home { _ = pq_guest_return_home() }
                if let shortcut,
                   !pq_guest_open_shortcut(shortcut.identifier, shortcut.network, shortcut.url, &error, error.count) {
                    let reason = String(cString: error)
                    DispatchQueue.main.async { shortcut.failed(reason) }
                }
            }

            if !active {
                frameDeadline = 0
                lock.lock()
                while !self.active && !stopping && !releasingMemory && self.pauseCompletion == nil {
                    lock.wait()
                }
                lock.unlock()
                continue
            }

            let started = ProcessInfo.processInfo.systemUptime
            let result = autoreleasepool { pq_guest_render(20, draw, context, &error, error.count) }
            if result < 0 { return String(cString: error) }

            if pq_guest_take_application_removal(&removalPath, removalPath.count) {
                let url = URL(fileURLWithPath: String(cString: removalPath))
                DispatchQueue.main.async { removalRequested(url) }
            }

            if firstFrame {
                firstFrame = result == 0
                firstFrameTimeRemaining -= ProcessInfo.processInfo.systemUptime - started
                if firstFrame && firstFrameTimeRemaining <= 0 {
                    return "等待 iOS 6 首帧画面超时"
                }
            }

            if !continuous && result > 0 {
                let now = ProcessInfo.processInfo.systemUptime
                frameDeadline = max(frameDeadline + frameInterval, now - 3 * frameInterval)
                let remaining = frameDeadline - now
                if remaining > 0 {
                    Thread.sleep(forTimeInterval: remaining)
                }
            }
        }
    }
}
