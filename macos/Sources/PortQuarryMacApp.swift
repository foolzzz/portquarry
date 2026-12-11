import AppKit
import SwiftUI
import UniformTypeIdentifiers

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        true
    }

    func application(_ application: NSApplication, open urls: [URL]) {
        Task { @MainActor in
            for url in urls {
                GuestSession.shared.handleIncomingFile(url)
            }
        }
    }
}

enum WindowScale: Double, CaseIterable, Identifiable {
    case small = 1.0
    case medium = 1.35
    case retina = 1.75

    var id: Double { rawValue }
    var label: String {
        switch self {
        case .small: return "1x (320×480)"
        case .medium: return "1.35x (432×648)"
        case .retina: return "1.75x (560×840)"
        }
    }
}

struct PortQuarryMacApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate
    @StateObject private var session = GuestSession.shared
    @AppStorage("guestNetwork") private var network = false
    @AppStorage("sound") private var sound = true
    @AppStorage("windowScale") private var windowScaleRaw = WindowScale.medium.rawValue

    var body: some Scene {
        WindowGroup("PortQuarry · iOS 6") {
            MacContentView(windowScaleRaw: $windowScaleRaw)
                .environmentObject(session)
                .onAppear { session.start() }
        }
        .windowResizability(.contentSize)
        .commands {
            CommandMenu("设备") {
                Button("主屏幕 (Home)") {
                    if session.runsHome {
                        session.returnHome()
                    } else {
                        session.switchTo { session.runHome(network: network, sound: sound) }
                    }
                }
                .keyboardShortcut("h", modifiers: [.command, .shift])
                .disabled(session.firmware == nil)

                Button("重新启动 iOS 6 主屏幕") {
                    session.switchTo { session.runHome(network: network, sound: sound) }
                }
                .keyboardShortcut("r", modifiers: [.command])
                .disabled(session.firmware == nil)

                Divider()

                Button("打开「设置」") {
                    session.openSystemShortcut("com.apple.Preferences", title: "设置", network: network)
                }
                .disabled(session.firmware == nil)

                Button("打开「Safari」") {
                    let url = UserDefaults.standard.string(forKey: "safariAddress")
                    session.openSystemShortcut("com.apple.mobilesafari", title: "Safari", network: true, url: url)
                }
                .disabled(session.firmware == nil)

                Button("打开「备忘录」") {
                    session.openSystemShortcut("com.apple.mobilenotes", title: "备忘录", network: network)
                }
                .disabled(session.firmware == nil)

                Divider()

                Button("截屏并复制到剪贴板") {
                    session.saveScreenshot()
                }
                .keyboardShortcut("s", modifiers: [.command])
                .disabled(session.image == nil)

                Divider()

                Button("向左倾斜设备 (-15°)") { HostIntegration.shared.tiltLeft() }
                    .keyboardShortcut(.leftArrow, modifiers: [.option])
                Button("向右倾斜设备 (+15°)") { HostIntegration.shared.tiltRight() }
                    .keyboardShortcut(.rightArrow, modifiers: [.option])
                Button("重力感应回正 (0°)") { HostIntegration.shared.resetTilt() }
                    .keyboardShortcut(.downArrow, modifiers: [.option])
            }

            CommandMenu("应用与固件") {
                Button("安装 .ipa 应用…") {
                    MacFileDialogs.pickApplication { url in
                        session.handleIncomingFile(url)
                    }
                }
                .keyboardShortcut("o", modifiers: [.command])

                Button("安装本地 .ipsw / 固件归档…") {
                    MacFileDialogs.pickFirmware { url in
                        session.handleIncomingFile(url)
                    }
                }

                Divider()

                Button("在 Finder 中打开数据目录") {
                    session.openDataFolderInFinder()
                }
                .keyboardShortcut("d", modifiers: [.command, .shift])

                Button("浏览 iOS 6 用户沙盒 (/var/mobile)") {
                    session.openGuestMobileFolderInFinder()
                }

                Button("浏览 iOS 6 系统根目录 (RootFS)") {
                    session.openFirmwareFolderInFinder()
                }
                .disabled(session.firmware == nil)
            }

            CommandMenu("视图") {
                Button("窗口尺寸 1x (320×480)") { windowScaleRaw = WindowScale.small.rawValue }
                    .keyboardShortcut("1", modifiers: [.command])
                Button("窗口尺寸 1.35x (默认)") { windowScaleRaw = WindowScale.medium.rawValue }
                    .keyboardShortcut("2", modifiers: [.command])
                Button("窗口尺寸 1.75x (大屏)") { windowScaleRaw = WindowScale.retina.rawValue }
                    .keyboardShortcut("3", modifiers: [.command])
            }
        }
    }
}

enum MacFileDialogs {
    @MainActor
    static func pickApplication(_ handler: (URL) -> Void) {
        let panel = NSOpenPanel()
        panel.title = "选择已脱壳的 32 位 iOS 6 .ipa 应用"
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowedContentTypes = [UTType(filenameExtension: "ipa") ?? .data]
        if panel.runModal() == .OK, let url = panel.url {
            handler(url)
        }
    }

    @MainActor
    static func pickFirmware(_ handler: (URL) -> Void) {
        let panel = NSOpenPanel()
        panel.title = "选择 iOS 6.0 (10A403) .ipsw 或固件归档"
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        if panel.runModal() == .OK, let url = panel.url {
            handler(url)
        }
    }
}

struct MacContentView: View {
    @EnvironmentObject private var session: GuestSession
    @ObservedObject private var installer = FirmwareInstaller.shared
    @Binding var windowScaleRaw: Double

    @AppStorage("guestNetwork") private var network = false
    @AppStorage("sound") private var sound = true
    @State private var autorunDone = false
    @State private var homeStarted = false
    @State private var showsSettings = false
    @State private var isDropTargeted = false

    private var scale: Double {
        WindowScale(rawValue: windowScaleRaw)?.rawValue ?? WindowScale.medium.rawValue
    }

    var body: some View {
        ZStack {
            Group {
                switch session.phase {
                case .running(let title):
                    MacScreenView(title: title, scale: scale, showsSettings: $showsSettings)
                default:
                    if session.firmware == nil {
                        MacSetupView(showsSettings: $showsSettings)
                    } else {
                        MacStartView(showsSettings: $showsSettings)
                    }
                }
            }

            if isDropTargeted {
                RoundedRectangle(cornerRadius: 16, style: .continuous)
                    .strokeBorder(Color.accentColor, style: StrokeStyle(lineWidth: 3, dash: [8]))
                    .background(Color.accentColor.opacity(0.12))
                    .overlay(
                        Text("松开鼠标安装 .ipsw 固件或 .ipa 应用")
                            .font(.headline)
                            .padding(.horizontal, 16)
                            .padding(.vertical, 10)
                            .background(.ultraThinMaterial, in: Capsule())
                    )
                    .padding(10)
            }

            if let toast = session.toastMessage {
                VStack {
                    Spacer()
                    Text(toast)
                        .font(.callout.weight(.medium))
                        .padding(.horizontal, 14)
                        .padding(.vertical, 8)
                        .background(.ultraThinMaterial, in: Capsule())
                        .padding(.bottom, 18)
                }
                .transition(.opacity)
            }
        }
        .onDrop(of: [.fileURL], isTargeted: $isDropTargeted) { providers in
            handleDrop(providers)
        }
        .alert(session.removalError == nil ? "提示" : "无法移除应用", isPresented: Binding(
            get: { session.shortcutError != nil || session.removalError != nil },
            set: {
                if !$0 {
                    session.shortcutError = nil
                    session.removalError = nil
                }
            }
        )) {
            Button("好", role: .cancel) {}
        } message: {
            Text(session.removalError ?? session.shortcutError ?? "")
        }
        .alert("移除应用？", isPresented: Binding(
            get: { session.requestedRemoval != nil },
            set: { if !$0 { session.cancelApplicationRemoval() } }
        ), presenting: session.requestedRemoval) { application in
            Button("移除", role: .destructive) {
                session.confirmApplicationRemoval(application, network: network, sound: sound)
            }
            Button("取消", role: .cancel) { session.cancelApplicationRemoval() }
        } message: { application in
            Text("从 iOS 6 主屏幕移除「\(application.deletingPathExtension().lastPathComponent)」？")
        }
        .sheet(isPresented: $showsSettings) {
            SettingsView()
                .environmentObject(session)
        }
        .onChange(of: sound) { enabled in session.setSound(enabled) }
        .task { startIdleSession() }
        .onChange(of: session.phase) { _ in startIdleSession() }
        .onChange(of: session.firmware) { firmware in
            guard firmware != nil else { return }
            homeStarted = false
            startIdleSession()
        }
    }

    private func handleDrop(_ providers: [NSItemProvider]) -> Bool {
        var accepted = false
        for provider in providers where provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) {
            accepted = true
            provider.loadItem(forTypeIdentifier: UTType.fileURL.identifier, options: nil) { item, _ in
                let url: URL?
                if let data = item as? Data {
                    url = URL(dataRepresentation: data, relativeTo: nil)
                } else if let direct = item as? URL {
                    url = direct
                } else {
                    url = nil
                }
                guard let url else { return }
                DispatchQueue.main.async {
                    GuestSession.shared.handleIncomingFile(url)
                }
            }
        }
        return accepted
    }

    @MainActor
    private func startIdleSession() {
        guard session.phase == .idle else { return }
        let env = ProcessInfo.processInfo.environment
        if !autorunDone {
            if session.firmware == nil {
                let automatic = env["PQ_AUTOIMPORT"] != nil ? session.firmwareArchives.first : nil
                if let archive = session.bundledFirmware ?? automatic {
                    session.importFirmware(archive)
                    return
                }
                if env["PQ_AUTOINSTALL"] != nil, !installer.isWorking {
                    if let pkg = session.firmwarePackages.first {
                        installer.install(package: pkg, removeWhenDone: false)
                    } else {
                        installer.download()
                    }
                    return
                }
            }
            autorunDone = true
            if let script = env["PQ_SCRIPT"], !script.isEmpty {
                session.runScript(script, network: network, sound: sound)
            }
            switch env["PQ_AUTORUN"] {
            case "home": session.runHome(network: network, sound: sound)
            case "settings": session.runSettings(network: network)
            case "safari": session.runSystemApp("com.apple.mobilesafari", title: "Safari", network: true, url: env["PQ_URL"])
            case "buzzbee":
                if let game = session.includedGames.first {
                    session.runApplication(game, network: network, sound: sound)
                }
            default: break
            }
        }
        let automated = env["PQ_AUTORUN"] != nil
        if !homeStarted, !automated, session.firmware != nil, !session.hasPendingStart {
            homeStarted = true
            session.runHome(network: network, sound: sound)
        }
    }
}

struct MacSetupView: View {
    @EnvironmentObject private var session: GuestSession
    @ObservedObject private var installer = FirmwareInstaller.shared
    @Binding var showsSettings: Bool
    @State private var copiedLink = false

    private var busy: Bool {
        if installer.isWorking { return true }
        switch session.phase {
        case .importing, .installing: return true
        default: return false
        }
    }

    var body: some View {
        VStack(spacing: 18) {
            HStack {
                Spacer()
                Button {
                    showsSettings = true
                } label: {
                    Image(systemName: "gearshape")
                }
                .buttonStyle(.borderless)
                .help("设置")
            }

            if let logoURL = Bundle.main.url(forResource: "logo", withExtension: "png"),
               let nsImage = NSImage(contentsOf: logoURL) {
                Image(nsImage: nsImage)
                    .resizable()
                    .frame(width: 84, height: 84)
                    .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
                    .shadow(color: .black.opacity(0.25), radius: 8, y: 4)
            }

            VStack(spacing: 6) {
                Text("欢迎使用 PortQuarry for macOS")
                    .font(.title2.bold())
                Text("在 Apple Silicon Mac 上通过原生 AArch64 JIT 与 Rust Darwin 运行时运行原版 iPhone 4 的 iOS 6.0。")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .frame(maxWidth: 360)
            }

            VStack(spacing: 12) {
                switch installer.stage {
                case .downloading(let progress, let bytes):
                    let downloadedMB = Double(bytes) / 1_000_000.0
                    ProgressView(value: progress) {
                        Text(String(format: "正在从 Apple 下载 iOS 6.0 · %.0f / 931 MB", downloadedMB))
                            .font(.callout.monospacedDigit())
                    }
                    Button("暂停下载") { installer.cancel() }

                case .lookingUpKey:
                    ProgressView("正在查询 iOS 6.0 (10A403) RootFS 解密密钥…")

                case .needsKey(let reason):
                    Text("自动获取密钥失败：\(reason) 请粘贴 iPhone3,1 10A403 的 72 位十六进制 RootFS 密钥：")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                    TextField("72 位十六进制密钥", text: $installer.manualKey)
                        .font(.system(.caption, design: .monospaced))
                        .textFieldStyle(.roundedBorder)
                    Button("继续解包安装") { installer.continueWithManualKey() }
                        .buttonStyle(.borderedProminent)

                default:
                    if case .importing(let progress) = session.phase {
                        ProgressView(value: progress) {
                            Text("正在导入固件 · \(Int(progress * 100))%")
                        }
                    } else if case .installing(let label, let progress) = session.phase {
                        ProgressView(value: progress) {
                            Text("\(label) · \(Int(progress * 100))%")
                        }
                    } else {
                        if case .failed(let msg) = installer.stage {
                            Text(msg).font(.caption).foregroundStyle(.red).multilineTextAlignment(.center)
                        } else if let msg = session.firmwareError {
                            Text(msg).font(.caption).foregroundStyle(.red).multilineTextAlignment(.center)
                        }

                        Button {
                            installer.download()
                        } label: {
                            Label("从 Apple 下载并安装 iOS 6.0 (930 MB)", systemImage: "arrow.down.circle.fill")
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 4)
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.large)
                        .disabled(busy)

                        ForEach(session.firmwarePackages, id: \.self) { pkg in
                            Button("从本地安装：\(pkg.lastPathComponent)") {
                                installer.install(package: pkg, removeWhenDone: false)
                            }
                            .buttonStyle(.bordered)
                            .disabled(busy)
                        }

                        HStack(spacing: 10) {
                            Button {
                                MacFileDialogs.pickFirmware { url in
                                    session.handleIncomingFile(url)
                                }
                            } label: {
                                Label("选择本地文件…", systemImage: "folder")
                            }

                            Button {
                                NSPasteboard.general.clearContents()
                                NSPasteboard.general.setString(FirmwareInstaller.source.absoluteString, forType: .string)
                                copiedLink = true
                                DispatchQueue.main.asyncAfter(deadline: .now() + 2) { copiedLink = false }
                            } label: {
                                Label(copiedLink ? "已复制链接" : "复制 Apple 下载链接",
                                      systemImage: copiedLink ? "checkmark" : "doc.on.doc")
                            }
                        }
                        .controlSize(.small)
                        .disabled(busy)
                    }
                }
            }
            .frame(maxWidth: 360)

            Text("提示：也可以直接把下载好的 .ipsw 固件或 .ipa 应用拖到此窗口中。")
                .font(.caption)
                .foregroundStyle(.secondary)

            Spacer(minLength: 4)
        }
        .padding(24)
        .frame(width: 460, height: 500)
    }
}

struct MacStartView: View {
    @EnvironmentObject private var session: GuestSession
    @AppStorage("guestNetwork") private var network = false
    @AppStorage("sound") private var sound = true
    @Binding var showsSettings: Bool

    var body: some View {
        VStack(spacing: 16) {
            HStack {
                Spacer()
                Button {
                    showsSettings = true
                } label: {
                    Image(systemName: "gearshape")
                }
                .buttonStyle(.borderless)
            }

            Spacer()

            switch session.phase {
            case .importing(let progress):
                ProgressView(value: progress) { Text("正在导入固件 · \(Int(progress * 100))%") }
                    .frame(width: 300)
            case .installing(let label, let progress):
                ProgressView(value: progress) { Text("\(label) · \(Int(progress * 100))%") }
                    .frame(width: 300)
            case .failed(let message):
                Image(systemName: "exclamationmark.triangle.fill")
                    .font(.largeTitle)
                    .foregroundStyle(.orange)
                Text("iOS 6 会话已停止")
                    .font(.headline)
                Text(message)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .frame(maxWidth: 340)
                Button("重新启动 iOS 6") {
                    session.runHome(network: network, sound: sound)
                }
                .buttonStyle(.borderedProminent)
            default:
                Text("iOS 6.0 (10A403) 已就绪")
                    .font(.title3.bold())
                Button("启动 iOS 6 主屏幕") {
                    session.runHome(network: network, sound: sound)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.large)
            }

            Spacer()
        }
        .padding(24)
        .frame(width: 440, height: 420)
    }
}

struct MacScreenView: View {
    @EnvironmentObject private var session: GuestSession
    @AppStorage("guestNetwork") private var network = false
    @AppStorage("sound") private var sound = true
    @AppStorage("homeHintDone") private var homeHintDone = false

    let title: String
    let scale: Double
    @Binding var showsSettings: Bool

    @State private var touchStart: CGPoint?

    private var screenWidth: CGFloat { CGFloat(320.0 * scale) }
    private var screenHeight: CGFloat { CGFloat(480.0 * scale) }

    var body: some View {
        VStack(spacing: 10) {
            HStack(spacing: 10) {
                Text(title)
                    .font(.headline)
                    .foregroundStyle(.white)

                HStack(spacing: 5) {
                    Text("\(session.framesPerSecond) fps")
                        .font(.caption.monospacedDigit())
                        .foregroundStyle(.secondary)
                    if session.jitActive {
                        Text("JIT")
                            .font(.caption2.weight(.bold))
                            .padding(.horizontal, 5)
                            .padding(.vertical, 1)
                            .background(Color.green.opacity(0.22), in: Capsule())
                            .foregroundStyle(.green)
                    }
                }

                Spacer()

                Button {
                    sound.toggle()
                } label: {
                    Image(systemName: sound ? "speaker.wave.2.fill" : "speaker.slash.fill")
                        .foregroundStyle(sound ? .white : .secondary)
                }
                .buttonStyle(.borderless)
                .help(sound ? "静音" : "开启声音")

                Button {
                    session.saveScreenshot()
                } label: {
                    Image(systemName: "camera")
                        .foregroundStyle(.white)
                }
                .buttonStyle(.borderless)
                .help("截屏并复制到剪贴板 (⌘S)")

                Button {
                    showsSettings = true
                } label: {
                    Image(systemName: "gearshape")
                        .foregroundStyle(.white)
                }
                .buttonStyle(.borderless)
                .help("设置")
            }
            .padding(.horizontal, 14)
            .padding(.top, 10)

            ZStack {
                Color.black
                if session.showsGuest {
                    GuestSurfaceView { phase, finger, location, time in
                        handleTouch(phase, finger: finger, at: location, time: time)
                    }
                } else {
                    VStack(spacing: 10) {
                        ProgressView()
                            .controlSize(.regular)
                            .tint(.white)
                        Text("正在启动 iOS 6…")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
            }
            .frame(width: screenWidth, height: screenHeight)
            .clipShape(RoundedRectangle(cornerRadius: 4, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 4, style: .continuous)
                    .strokeBorder(Color.white.opacity(0.14), lineWidth: 1)
            )
            .padding(.horizontal, 16)

            if session.runsHome, !homeHintDone, title == "iOS 6" {
                Text("向右拖动滑块解锁 · 支持触控板滑动、Mac 键盘打字、Esc 回主屏")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, 16)
            }

            Button {
                homeHintDone = true
                if session.runsHome {
                    session.returnHome()
                } else {
                    session.switchTo { session.runHome(network: network, sound: sound) }
                }
            } label: {
                MacHomeButtonFace()
            }
            .buttonStyle(MacHomeButtonStyle())
            .help("Home 键 (⌘⇧H)")
            .padding(.bottom, 12)
        }
        .background(Color(white: 0.08))
        .preferredColorScheme(.dark)
    }

    private func handleTouch(_ phase: String, finger: UInt32, at location: CGPoint, time: TimeInterval) {
        let x = min(319.99, max(0, location.x / CGFloat(scale)))
        let y = min(479.99, max(0, location.y / CGFloat(scale)))
        session.touch(phase, finger: finger, x: x, y: y, at: time)
        guard finger == 1 else { return }
        switch phase {
        case "down":
            touchStart = CGPoint(x: x, y: y)
        case "up":
            if let start = touchStart, start.y >= 380, x - start.x >= 140 {
                homeHintDone = true
            }
            touchStart = nil
        case "cancel":
            touchStart = nil
        default:
            break
        }
    }
}

struct MacHomeButtonFace: View {
    var body: some View {
        ZStack {
            Circle().fill(
                LinearGradient(colors: [Color(white: 0.05), Color(white: 0.16)], startPoint: .top, endPoint: .bottom)
            )
            Circle().strokeBorder(
                LinearGradient(colors: [Color(white: 0.02), Color(white: 0.34)], startPoint: .top, endPoint: .bottom),
                lineWidth: 1.5
            )
            RoundedRectangle(cornerRadius: 4.5, style: .continuous)
                .strokeBorder(Color(white: 0.62), lineWidth: 1.6)
                .frame(width: 16, height: 16)
        }
        .frame(width: 52, height: 52)
        .contentShape(Circle())
    }
}

struct MacHomeButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .brightness(configuration.isPressed ? 0.08 : 0)
            .scaleEffect(configuration.isPressed ? 0.95 : 1)
            .animation(.easeOut(duration: 0.08), value: configuration.isPressed)
    }
}
