import AppKit
import CoreGraphics
import Foundation
import ImageIO
import QuartzCore
import UniformTypeIdentifiers

protocol GuestDisplay: AnyObject {
    func show(_ frame: CGImage?)
}

/// Owns the iOS 6 guest lifecycle, scoped macOS storage, display frames, and app management.
final class GuestSession: ObservableObject {
    static let shared = GuestSession()

    enum Phase: Equatable {
        case starting
        case idle
        case importing(Double)
        case installing(String, Double)
        case running(String)
        case failed(String)

        var description: String {
            switch self {
            case .starting: return "starting"
            case .idle: return "idle"
            case .importing: return "importing firmware"
            case .installing(let label, _): return "installing \(label)"
            case .running(let title): return "running \(title)"
            case .failed(let message): return "failed: \(message)"
            }
        }
    }

    @Published private(set) var phase: Phase = .starting {
        didSet {
            if phase.description != oldValue.description {
                DiagnosticLog.write("phase: \(phase.description)")
            }
        }
    }

    private(set) var image: CGImage? {
        didSet {
            display?.show(image)
            if showsGuest != (image != nil) { showsGuest = image != nil }
        }
    }

    @Published private(set) var showsGuest = false
    weak var display: GuestDisplay? {
        didSet { display?.show(image) }
    }

    static let presentsDirectly = ProcessInfo.processInfo.environment["PQ_DIRECT_PRESENT"] != "0"

    var directLayer: CALayer? {
        get { frameLock.lock(); defer { frameLock.unlock() }; return directLayerStorage }
        set { frameLock.lock(); directLayerStorage = newValue; frameLock.unlock() }
    }
    private var directLayerStorage: CALayer?

    static func present(_ frame: CGImage?, on layer: CALayer) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        layer.magnificationFilter = (frame?.width ?? 0) <= 320 ? .nearest : .linear
        layer.contents = frame
        CATransaction.commit()
        if !Thread.isMainThread {
            CATransaction.flush()
        }
    }

    @Published private(set) var framesPerSecond = 0
    @Published private(set) var jitActive = false
    @Published private(set) var firmware: URL?
    @Published var shortcutError: String?
    @Published var requestedRemoval: URL?
    @Published var removalError: String?
    @Published var toastMessage: String?
    @Published private(set) var firmwareError: String?

    private var started = false
    private var rustGuest: RustGuest?
    private let frameLock = NSLock()
    private let displayColorSpace = CGColorSpaceCreateDeviceRGB()
    private var pendingFrame: (image: CGImage, jitActive: Bool)?
    private var frameScheduled = false
    private var frameCount = 0
    private var frameWindow = Date()
    private var totalFrames = 0
    private var peakFramesPerSecond = 0
    private var captureTimer: Timer?
    private var completedScript = false
    private var scriptError: String?
    private var homeNetwork = false
    private var pendingStart: (() -> Void)?

    /// All app data lives inside ~/Library/Application Support/PortQuarry (never pollutes ~/Documents).
    let storageRoot: URL = DiagnosticLog.storageRoot
    var support: URL { storageRoot }
    var documents: URL { storageRoot.appendingPathComponent("Documents", isDirectory: true) }
    var diagnosticsDirectory: URL { DiagnosticLog.directory }

    var firmwareDirectory: URL { support.appendingPathComponent("Firmware/ios6", isDirectory: true) }
    private var firmwareImportBase: URL { firmwareDirectory.deletingLastPathComponent() }
    private var firmwareSelection: URL { firmwareImportBase.appendingPathComponent("current") }
    private var legacyDataDirectory: URL { support.appendingPathComponent("Devices/ios6", isDirectory: true) }
    private var rustDataDirectory: URL { support.appendingPathComponent("RustDevice-ios6", isDirectory: true) }
    private(set) var runsHome = false

    var hasPendingStart: Bool { pendingStart != nil }

    private func firmwareGeneration(_ identifier: UUID) -> URL {
        firmwareImportBase.appendingPathComponent("ios6-\(identifier.uuidString)", isDirectory: true)
    }

    private var importedFirmware: URL? {
        guard let value = try? String(contentsOf: firmwareSelection, encoding: .utf8),
              let identifier = UUID(uuidString: value.trimmingCharacters(in: .whitespacesAndNewlines)) else {
            return nil
        }
        return firmwareGeneration(identifier)
    }

    @MainActor func start() {
        guard !started else { return }
        started = true
        try? FileManager.default.createDirectory(at: support, withIntermediateDirectories: true)
        try? FileManager.default.createDirectory(at: documents.appendingPathComponent("Apps"), withIntermediateDirectories: true)
        try? FileManager.default.createDirectory(at: diagnosticsDirectory, withIntermediateDirectories: true)
        refreshFirmware()
        setenv("TMPDIR", NSTemporaryDirectory(), 1)

        NotificationCenter.default.addObserver(
            forName: NSApplication.willTerminateNotification, object: nil, queue: .main
        ) { _ in
            DiagnosticLog.write("PortQuarry terminating")
            GuestSession.shared.rustGuest?.stopAndWait(timeout: 1.5)
            MainActor.assumeIsolated {
                HostIntegration.shared.stopMotionAndBattery()
                HostIntegration.shared.setKeepAwake(false)
            }
        }

        let scratch = FileManager.default.temporaryDirectory
        let abandoned = (try? FileManager.default.contentsOfDirectory(at: scratch, includingPropertiesForKeys: nil)) ?? []
        DispatchQueue.global(qos: .utility).async {
            for item in abandoned where item.lastPathComponent.range(
                of: #"^portquarry-(app-[A-Za-z0-9]{6}|benchmark-[A-F0-9-]{36})$"#, options: .regularExpression
            ) != nil {
                try? FileManager.default.removeItem(at: item)
            }
        }

        if ProcessInfo.processInfo.environment["PQ_CAPTURE"] == "1" {
            startCapture()
        }
        DiagnosticLog.startIfEnabled(firmwareInstalled: firmware != nil)
        phase = .idle
    }

    private func startCapture() {
        let files = FileManager.default
        try? files.createDirectory(at: diagnosticsDirectory, withIntermediateDirectories: true)
        let items = (try? files.contentsOfDirectory(at: diagnosticsDirectory, includingPropertiesForKeys: nil)) ?? []
        for item in items where item.lastPathComponent.hasPrefix("step-") && item.pathExtension == "png" {
            try? files.removeItem(at: item)
        }
        setenv("PQ_GUEST_LOG", diagnosticsDirectory.appendingPathComponent("guest.log").path, 1)
        captureTimer = Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { [weak self] _ in
            self?.writeCaptureSnapshot()
        }
    }

    private func writeCaptureSnapshot() {
        let savedFrame = saveCapture("frame.png")
        let status: [String: Any] = [
            "phase": phase.description,
            "fps": framesPerSecond,
            "peak_fps": peakFramesPerSecond,
            "frames": totalFrames,
            "jit_active": jitActive,
            "memory_mb": DiagnosticLog.footprintMegabytes(),
            "firmware": firmware?.path ?? "",
            "rust": rustGuest != nil,
            "frame_saved": savedFrame,
            "script_done": completedScript,
            "script_error": scriptError ?? "",
            "time": Date().timeIntervalSince1970,
        ]
        if let data = try? JSONSerialization.data(withJSONObject: status, options: [.prettyPrinted, .sortedKeys]) {
            try? data.write(to: diagnosticsDirectory.appendingPathComponent("status.json"), options: .atomic)
        }
    }

    @discardableResult
    private func saveCapture(_ name: String) -> Bool {
        guard let image else { return false }
        let data = NSMutableData()
        guard let destination = CGImageDestinationCreateWithData(data, UTType.png.identifier as CFString, 1, nil) else {
            return false
        }
        CGImageDestinationAddImage(destination, image, nil)
        guard CGImageDestinationFinalize(destination) else { return false }
        do {
            try FileManager.default.createDirectory(at: diagnosticsDirectory, withIntermediateDirectories: true)
            try (data as Data).write(to: diagnosticsDirectory.appendingPathComponent(name), options: .atomic)
            return true
        } catch {
            return false
        }
    }

    private static func isLockScreenReady(_ frame: CGImage) -> Bool {
        guard let data = frame.dataProvider?.data,
              let bytes = CFDataGetBytePtr(data),
              frame.width >= 320, frame.height >= 480 else { return false }
        let x = frame.width * 60 / 640
        let y = frame.height * 860 / 960
        let offset = y * frame.bytesPerRow + x * 4
        guard offset + 3 <= CFDataGetLength(data) else { return false }
        // Little-endian 0xXXRRGGBB stores [B, G, R, X] at offset+0..2; lock slider knob is bright gray/white (>170).
        return bytes[offset] > 170 && bytes[offset + 1] > 170 && bytes[offset + 2] > 170
    }

    /// Runs automated verification scripts such as "wait-lockscreen:90;capture:lockscreen;drag:50,430,250,430,24".
    func runScript(_ script: String, network: Bool, sound: Bool) {
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            guard let self else { return }
            let fail = { (message: String) in
                DispatchQueue.main.sync {
                    self.scriptError = message
                    self.completedScript = true
                    self.writeCaptureSnapshot()
                    if ProcessInfo.processInfo.environment["PQ_QUIT_AFTER_SCRIPT"] == "1" {
                        NSApplication.shared.terminate(nil)
                    }
                }
            }
            for step in script.split(separator: ";") {
                let parts = step.split(separator: ":", maxSplits: 1).map(String.init)
                switch parts.first {
                case "wait":
                    Thread.sleep(forTimeInterval: Double(parts.last ?? "1") ?? 1)
                case "wait-frame":
                    let timeout = min(180, max(1, Double(parts.last ?? "45") ?? 45))
                    let deadline = ProcessInfo.processInfo.systemUptime + timeout
                    while ProcessInfo.processInfo.systemUptime < deadline {
                        if DispatchQueue.main.sync(execute: { self.image != nil }) { break }
                        Thread.sleep(forTimeInterval: 0.1)
                    }
                    if !DispatchQueue.main.sync(execute: { self.image != nil }) {
                        fail("Timed out waiting for first frame")
                        return
                    }
                case "wait-lockscreen":
                    let timeout = min(180, max(1, Double(parts.last ?? "90") ?? 90))
                    let deadline = ProcessInfo.processInfo.systemUptime + timeout
                    var matched = false
                    while ProcessInfo.processInfo.systemUptime < deadline {
                        if let frame = DispatchQueue.main.sync(execute: { self.image }),
                           Self.isLockScreenReady(frame) {
                            matched = true
                            break
                        }
                        Thread.sleep(forTimeInterval: 0.1)
                    }
                    if !matched {
                        fail("Timed out waiting for iOS 6 lock screen")
                        return
                    }
                case "tap":
                    let vals = (parts.last ?? "").split(separator: ",").compactMap { Double($0) }
                    guard vals.count >= 2 else { continue }
                    let hold = vals.count >= 3 ? vals[2] / 1000.0 : 0.12
                    DispatchQueue.main.sync { self.touch("down", finger: 1, x: CGFloat(vals[0]), y: CGFloat(vals[1])) }
                    Thread.sleep(forTimeInterval: hold)
                    DispatchQueue.main.sync { self.touch("up", finger: 1, x: CGFloat(vals[0]), y: CGFloat(vals[1])) }
                case "drag":
                    let vals = (parts.last ?? "").split(separator: ",").compactMap { Double($0) }
                    guard vals.count >= 4 else { continue }
                    let steps = max(2, Int(vals.count >= 5 ? vals[4] : 24))
                    let (x1, y1, x2, y2) = (vals[0], vals[1], vals[2], vals[3])
                    DispatchQueue.main.sync { self.touch("down", finger: 1, x: CGFloat(x1), y: CGFloat(y1)) }
                    for i in 1...steps {
                        Thread.sleep(forTimeInterval: 1.0 / 60.0)
                        let t = Double(i) / Double(steps)
                        let cx = x1 + (x2 - x1) * t
                        let cy = y1 + (y2 - y1) * t
                        DispatchQueue.main.sync { self.touch("move", finger: 1, x: CGFloat(cx), y: CGFloat(cy)) }
                    }
                    Thread.sleep(forTimeInterval: 0.08)
                    DispatchQueue.main.sync { self.touch("up", finger: 1, x: CGFloat(x2), y: CGFloat(y2)) }
                case "home":
                    DispatchQueue.main.sync { self.returnHome() }
                case "shortcut":
                    guard parts.count == 2 else { continue }
                    let identifier = parts[1]
                    DispatchQueue.main.sync { self.openSystemShortcut(identifier, title: identifier, network: network) }
                case "capture":
                    let label = parts.last ?? "frame"
                    let ok = DispatchQueue.main.sync { self.saveCapture("step-\(label).png") }
                    if !ok {
                        fail("Could not capture step-\(label).png")
                        return
                    }
                default:
                    break
                }
            }
            DispatchQueue.main.sync {
                self.completedScript = true
                self.writeCaptureSnapshot()
                if ProcessInfo.processInfo.environment["PQ_QUIT_AFTER_SCRIPT"] == "1" {
                    NSApplication.shared.terminate(nil)
                }
            }
        }
    }

    func setSound(_ enabled: Bool) {
        rustGuest?.setSound(enabled)
    }

    func refreshFirmware() {
        let environment = ProcessInfo.processInfo.environment
        var candidates = [firmwareDirectory]
        if let importedFirmware { candidates.insert(importedFirmware, at: 0) }
        if let path = environment["PQ_FIRMWARE_ROOT"] { candidates.insert(URL(fileURLWithPath: path), at: 0) }
        firmware = candidates.first {
            FileManager.default.fileExists(
                atPath: $0.appendingPathComponent("System/Library/CoreServices/SystemVersion.plist").path
            )
        }
    }

    static func hasAllKeyboards(_ firmware: URL) -> Bool {
        FileManager.default.fileExists(
            atPath: firmware.appendingPathComponent("System/Library/TextInput/TextInput_ja.bundle").path
        )
    }

    var bundledFirmware: URL? {
        guard let directory = Bundle.main.resourceURL?.appendingPathComponent("firmware"),
              let items = try? FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil)
        else { return nil }
        return items.first { $0.lastPathComponent.contains(".tar") }
    }

    var firmwareArchives: [URL] {
        let items = (try? FileManager.default.contentsOfDirectory(at: documents, includingPropertiesForKeys: nil)) ?? []
        return items.filter { ["tar", "gz", "tgz", "zst", "xz"].contains($0.pathExtension.lowercased()) }
            .sorted { $0.path < $1.path }
    }

    /// Detects IPSW files in the app's Documents folder and matching 10A403 IPSWs in ~/Downloads.
    var firmwarePackages: [URL] {
        var found: [URL] = []
        let docItems = (try? FileManager.default.contentsOfDirectory(at: documents, includingPropertiesForKeys: nil)) ?? []
        found += docItems.filter { $0.pathExtension.lowercased() == "ipsw" }
        if let downloads = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first {
            let dlItems = (try? FileManager.default.contentsOfDirectory(at: downloads, includingPropertiesForKeys: nil)) ?? []
            found += dlItems.filter {
                $0.pathExtension.lowercased() == "ipsw" && $0.lastPathComponent.localizedCaseInsensitiveContains("10A403")
            }
        }
        var seen = Set<String>()
        return found.filter { seen.insert($0.path).inserted }.sorted { $0.path < $1.path }
    }

    var includedGames: [URL] {
        (Bundle.main.urls(forResourcesWithExtension: "ipa", subdirectory: "Games") ?? []).sorted { $0.path < $1.path }
    }

    var applications: [URL] {
        var found: [URL] = []
        for directory in [documents, documents.appendingPathComponent("Apps")] {
            let items = (try? FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil)) ?? []
            found += items.filter { ["ipa", "app"].contains($0.pathExtension.lowercased()) }.sorted { $0.path < $1.path }
        }
        return found + includedGames
    }

    func isIncluded(_ application: URL) -> Bool {
        includedGames.contains(application)
    }

    func isRemovableApplication(_ application: URL) -> Bool {
        let parent = application.deletingLastPathComponent().resolvingSymlinksInPath().path
        let root = documents.resolvingSymlinksInPath().path
        return application.isFileURL
            && ["ipa", "app"].contains(application.pathExtension.lowercased())
            && (parent == root || parent == root + "/Apps")
    }

    func runHome(network: Bool, sound: Bool) {
        guard let firmware else { return }
        image = nil
        runsHome = true
        homeNetwork = network
        runRustGuest(firmware, source: .home(applications, documents: documents, network: network),
                     title: "iOS 6", sound: sound)
    }

    func runSettings(network: Bool) {
        guard let firmware else { return }
        image = nil
        runsHome = false
        runRustGuest(firmware, source: .executable("/Applications/Preferences.app/Preferences", network: network),
                     title: "设置")
    }

    func runSystemApp(_ identifier: String, title: String, network: Bool, url: String? = nil) {
        guard let firmware else { return }
        image = nil
        runsHome = false
        runRustGuest(firmware, source: .systemApp(identifier, network: network, url: url), title: title)
    }

    func openSystemShortcut(_ identifier: String, title: String, network: Bool, url: String? = nil) {
        if runsHome, let rustGuest {
            rustGuest.openShortcut(identifier, network: network, url: url) { [weak self] error in
                self?.shortcutError = error
            }
        } else {
            switchTo {
                self.runSystemApp(identifier, title: title, network: network, url: url)
            }
        }
    }

    func runApplication(_ url: URL, network: Bool, sound: Bool) {
        guard let firmware else { return }
        image = nil
        runsHome = false
        let isBuzzBee = url.lastPathComponent == "BuzzBee.ipa" && isIncluded(url)
        let title = url.deletingPathExtension().lastPathComponent
        let autoplay = isBuzzBee && ProcessInfo.processInfo.environment["PQ_AUTOPLAY"] == "buzzbee"
        runRustGuest(firmware, source: .application(url, network: network, autoplay: autoplay, continuous: isBuzzBee),
                     title: title, sound: sound)
    }

    private func runRustGuest(_ firmware: URL, source: RustGuest.Source, title: String, sound: Bool = false) {
        requestedRemoval = nil
        jitActive = false
        framesPerSecond = 0
        frameCount = 0
        frameWindow = Date()

        let guest = RustGuest(sound: sound) { [weak self] pixels, width, height, owner, jitActive in
            guard let self else { pq_guest_release_frame(owner); return }
            self.receiveRustFrame(pixels, width: width, height: height, owner: owner, jitActive: jitActive)
        }
        rustGuest = guest
        phase = .running(title)

        Task { @MainActor in
            HostIntegration.shared.setKeepAwake(true, reason: "Running iOS 6 in PortQuarry")
            HostIntegration.shared.startMotionAndBattery()
        }

        guest.start(firmware: firmware, data: rustDataDirectory, legacyData: legacyDataDirectory, source: source) {
            [weak self, weak guest] application in
            guard let self, let guest, self.rustGuest === guest, self.isRemovableApplication(application) else { return }
            self.requestedRemoval = application
        } finished: { [weak self] error in
            guard let self else { return }
            HostIntegration.shared.stopMotionAndBattery()
            HostIntegration.shared.setKeepAwake(false)
            self.rustGuest = nil
            self.jitActive = false
            self.framesPerSecond = 0
            let start = self.pendingStart
            self.pendingStart = nil
            self.phase = error.map(Phase.failed) ?? .idle
            start?()
        }
    }

    @MainActor
    func addApplication(_ source: URL) throws {
        let directory = documents.appendingPathComponent("Apps", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let target = directory.appendingPathComponent(source.lastPathComponent)
        if FileManager.default.fileExists(atPath: target.path) {
            try FileManager.default.removeItem(at: target)
        }
        try FileManager.default.copyItem(at: source, to: target)
        objectWillChange.send()
        changeRunningHome(.install(target, documents: documents))
        showToast("已安装 \(source.deletingPathExtension().lastPathComponent)")
    }

    private func changeRunningHome(_ change: RustGuest.ApplicationChange) {
        guard runsHome, case .running = phase, let rustGuest else { return }
        let sound = rustGuest.playsSound
        rustGuest.changeApplication(change) { [weak self, weak rustGuest] reason in
            guard let self, let rustGuest, self.rustGuest === rustGuest, self.runsHome else { return }
            DiagnosticLog.write("live app change failed: \(reason)")
            let network = self.homeNetwork
            self.switchTo { [weak self] in self?.runHome(network: network, sound: sound) }
        }
    }

    func removeApplication(_ application: URL, network: Bool, sound: Bool) throws {
        guard isRemovableApplication(application) else { throw CocoaError(.fileWriteNoPermission) }
        try FileManager.default.removeItem(at: application)
        objectWillChange.send()
        changeRunningHome(.uninstall(application))
    }

    func confirmApplicationRemoval(_ application: URL, network: Bool, sound: Bool) {
        cancelApplicationRemoval()
        do {
            try removeApplication(application, network: network, sound: sound)
        } catch {
            removalError = error.localizedDescription
        }
    }

    func cancelApplicationRemoval() {
        requestedRemoval = nil
    }

    func installFirmware(package: URL, key: String, removeWhenDone: Bool) {
        phase = .installing("正在校验固件包", 0)
        installGeneration { [weak self] destination in
            let failure = RustFirmwareImport.installIpsw(package, key: key, into: destination) { [weak self] label, fraction in
                DispatchQueue.main.async { self?.phase = .installing(label, fraction) }
            }
            if removeWhenDone, failure == nil || failure?.damagedDownload == true {
                try? FileManager.default.removeItem(at: package)
            }
            return failure?.message
        }
    }

    func importFirmware(_ archive: URL) {
        phase = .importing(0)
        installGeneration { [weak self] destination in
            RustFirmwareImport.install(archive, into: destination) { [weak self] fraction in
                DispatchQueue.main.async { self?.phase = .importing(fraction) }
            }
        }
    }

    private func installGeneration(_ install: @escaping (URL) -> String?) {
        let previous = importedFirmware
        let identifier = UUID()
        let destination = firmwareGeneration(identifier)
        let base = firmwareImportBase
        firmwareError = nil
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let error: String?
            do {
                try FileManager.default.createDirectory(at: base, withIntermediateDirectories: true)
                error = install(destination)
            } catch let failure {
                error = failure.localizedDescription
            }
            DispatchQueue.main.async {
                guard let self else { return }
                if let error {
                    DispatchQueue.global(qos: .utility).async { try? FileManager.default.removeItem(at: destination) }
                    self.firmwareError = error
                    self.phase = .failed(error)
                    return
                }
                do {
                    try identifier.uuidString.write(to: self.firmwareSelection, atomically: true, encoding: .utf8)
                } catch {
                    DispatchQueue.global(qos: .utility).async { try? FileManager.default.removeItem(at: destination) }
                    self.phase = .failed(error.localizedDescription)
                    return
                }
                self.refreshFirmware()
                self.phase = .idle
                if let previous {
                    DispatchQueue.global(qos: .utility).async { try? FileManager.default.removeItem(at: previous) }
                }
            }
        }
    }

    func stop() {
        rustGuest?.stop()
    }

    func switchTo(_ start: @escaping () -> Void) {
        if case .running = phase {
            pendingStart = start
            stop()
        } else {
            start()
        }
    }

    func touch(_ phase: String, finger: UInt32 = 1, x: CGFloat, y: CGFloat,
               at eventTime: TimeInterval = ProcessInfo.processInfo.systemUptime) {
        rustGuest?.touch(phase, finger: finger, x: x, y: y, at: eventTime)
    }

    func returnHome() {
        rustGuest?.returnHome()
    }

    @MainActor
    func handleIncomingFile(_ url: URL) {
        let ext = url.pathExtension.lowercased()
        if ext == "ipsw" {
            FirmwareInstaller.shared.install(package: url, removeWhenDone: false)
        } else if ["tar", "gz", "tgz", "zst", "xz"].contains(ext) || url.lastPathComponent.contains(".tar.") {
            switchTo { self.importFirmware(url) }
        } else if ["ipa", "app"].contains(ext) {
            do {
                try addApplication(url)
            } catch {
                shortcutError = "安装应用失败：\(error.localizedDescription)"
            }
        } else {
            shortcutError = "不支持的文件类型：\(url.lastPathComponent)（请拖入 .ipsw、.tar.zst 或 .ipa 文件）"
        }
    }

    @MainActor
    func saveScreenshot() {
        guard let image else {
            showToast("当前没有可截取的画面")
            return
        }
        let dir = diagnosticsDirectory.appendingPathComponent("Screenshots", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let formatter = DateFormatter()
        formatter.dateFormat = "yyyyMMdd-HHmmss"
        let file = dir.appendingPathComponent("PortQuarry-\(formatter.string(from: Date())).png")

        let data = NSMutableData()
        if let destination = CGImageDestinationCreateWithData(data, UTType.png.identifier as CFString, 1, nil) {
            CGImageDestinationAddImage(destination, image, nil)
            if CGImageDestinationFinalize(destination) {
                try? (data as Data).write(to: file, options: .atomic)
            }
        }

        let nsImage = NSImage(cgImage: image, size: NSSize(width: image.width, height: image.height))
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        pasteboard.writeObjects([nsImage])
        showToast("已截屏并复制到剪贴板")
    }

    @MainActor
    func openDataFolderInFinder() {
        try? FileManager.default.createDirectory(at: storageRoot, withIntermediateDirectories: true)
        NSWorkspace.shared.open(storageRoot)
    }

    @MainActor
    func openGuestMobileFolderInFinder() {
        let mobileDir = rustDataDirectory.appendingPathComponent("mobile", isDirectory: true)
        let target = FileManager.default.fileExists(atPath: mobileDir.path) ? mobileDir : rustDataDirectory
        try? FileManager.default.createDirectory(at: target, withIntermediateDirectories: true)
        NSWorkspace.shared.open(target)
    }

    @MainActor
    func openFirmwareFolderInFinder() {
        guard let firmware else { return }
        NSWorkspace.shared.open(firmware)
    }

    @MainActor
    func pressHomeFromKeyboard() {
        let network = UserDefaults.standard.bool(forKey: "guestNetwork")
        let sound = UserDefaults.standard.object(forKey: "sound") as? Bool ?? true
        if runsHome {
            returnHome()
        } else {
            switchTo { self.runHome(network: network, sound: sound) }
        }
    }

    @MainActor
    func showToast(_ message: String) {
        toastMessage = message
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.2) { [weak self] in
            if self?.toastMessage == message {
                self?.toastMessage = nil
            }
        }
    }

    private func receiveRustFrame(_ pixels: UnsafeRawPointer, width: Int, height: Int,
                                  owner: UnsafeMutableRawPointer, jitActive: Bool) {
        let stride = width * 4
        guard let provider = CGDataProvider(
            dataInfo: owner, data: pixels, size: stride * height,
            releaseData: { owner, _, _ in pq_guest_release_frame(owner) }
        ) else {
            pq_guest_release_frame(owner)
            return
        }
        let layout = CGImageAlphaInfo.noneSkipFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
        guard let frame = CGImage(
            width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: stride,
            space: displayColorSpace, bitmapInfo: CGBitmapInfo(rawValue: layout),
            provider: provider, decode: nil, shouldInterpolate: false, intent: .defaultIntent
        ) else { return }

        if Self.presentsDirectly, let layer = directLayer {
            Self.present(frame, on: layer)
        }
        frameLock.lock()
        pendingFrame = (frame, jitActive)
        let schedule = !frameScheduled
        frameScheduled = true
        frameLock.unlock()
        guard schedule else { return }

        DispatchQueue.main.async {
            self.frameLock.lock()
            let latest = self.pendingFrame
            self.frameScheduled = false
            self.frameLock.unlock()
            guard let latest else { return }
            if self.jitActive != latest.jitActive { self.jitActive = latest.jitActive }
            self.image = latest.image
            self.frameCount += 1
            self.totalFrames += 1
            let elapsed = Date().timeIntervalSince(self.frameWindow)
            if elapsed >= 1.0 {
                self.framesPerSecond = Int((Double(self.frameCount) / elapsed).rounded())
                self.peakFramesPerSecond = max(self.peakFramesPerSecond, self.framesPerSecond)
                self.frameCount = 0
                self.frameWindow = Date()
            }
        }
    }
}
