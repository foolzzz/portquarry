import AppKit
import SwiftUI
import UniformTypeIdentifiers

struct SettingsView: View {
    @EnvironmentObject private var session: GuestSession
    @Environment(\.dismiss) private var dismiss
    @ObservedObject private var installer = FirmwareInstaller.shared
    @ObservedObject private var host = HostIntegration.shared

    @AppStorage("guestNetwork") private var network = false
    @AppStorage("sound") private var sound = true
    @AppStorage("bitmapAcceleration") private var bitmapAcceleration = true
    @AppStorage("uikitWindowServer") private var uikitWindowServer = true
    @AppStorage("hardwareKeyboardTyping") private var hardwareKeyboardTyping = true
    @AppStorage("trackpadScrollSwipe") private var trackpadScrollSwipe = true
    @AppStorage("safariAddress") private var safariAddress = "http://info.cern.ch/"
    @AppStorage(DiagnosticLog.enabledKey) private var diagnosticLog = false

    @State private var pickerError: String?
    @State private var logMessage: String?

    private var unavailable: Bool {
        if session.firmware == nil || installer.isWorking { return true }
        switch session.phase {
        case .idle, .failed, .running: return false
        default: return true
        }
    }

    private func open(_ start: @escaping () -> Void) {
        dismiss()
        session.switchTo(start)
    }

    private func openShortcut(_ identifier: String, title: String, network: Bool, url: String? = nil) {
        dismiss()
        session.openSystemShortcut(identifier, title: title, network: network, url: url)
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text("PortQuarry 设置")
                    .font(.headline)
                Spacer()
                Button("完成") { dismiss() }
                    .keyboardShortcut(.cancelAction)
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 12)

            Divider()

            Form {
                Section("iOS 6 系统") {
                    HStack {
                        Button("重启锁屏 / 主屏幕") {
                            open { session.runHome(network: network, sound: sound) }
                        }
                        .disabled(unavailable)
                        Spacer()
                        if session.jitActive {
                            Label("Apple Silicon JIT 运行中", systemImage: "bolt.fill")
                                .font(.caption)
                                .foregroundStyle(.green)
                        } else {
                            Text("解释器 / 待激活 JIT")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }

                    HStack(spacing: 8) {
                        Button("设置") {
                            openShortcut("com.apple.Preferences", title: "设置", network: network)
                        }
                        Button("Safari") {
                            let address = safariAddress.trimmingCharacters(in: .whitespaces)
                            openShortcut("com.apple.mobilesafari", title: "Safari", network: true,
                                         url: address.isEmpty ? nil : address)
                        }
                        Button("备忘录") {
                            openShortcut("com.apple.mobilenotes", title: "备忘录", network: network)
                        }
                        Button("照片") {
                            openShortcut("com.apple.mobileslideshow", title: "照片", network: network)
                        }
                        Button("计算器") {
                            openShortcut("com.apple.calculator", title: "计算器", network: network)
                        }
                    }
                    .disabled(unavailable)
                }

                Section("已安装应用（可拖入 .ipa 安装）") {
                    ForEach(session.applications, id: \.self) { application in
                        HStack {
                            Button(application.deletingPathExtension().lastPathComponent) {
                                open { session.runApplication(application, network: network, sound: sound) }
                            }
                            .buttonStyle(.link)
                            .disabled(unavailable)
                            Spacer()
                            if session.isIncluded(application) {
                                Text("内置")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            } else if session.isRemovableApplication(application) {
                                Button("移除", role: .destructive) {
                                    do {
                                        try session.removeApplication(application, network: network, sound: sound)
                                        pickerError = nil
                                    } catch {
                                        pickerError = error.localizedDescription
                                    }
                                }
                                .controlSize(.small)
                            }
                        }
                    }
                    Button("添加 .ipa 应用…") { chooseApplication() }
                    if let pickerError {
                        Text(pickerError).font(.caption).foregroundStyle(.red)
                    }
                }

                Section("运行与渲染选项") {
                    TextField("Safari 默认网址", text: $safariAddress)
                    Toggle("允许来宾网络访问（Guest network）", isOn: $network)
                    Toggle("开启声音（OpenAL / AudioQueue）", isOn: $sound)
                    Toggle("QuartzCore 位图绘制加速", isOn: $bitmapAcceleration)
                        .onChange(of: bitmapAcceleration) { enabled in
                            pq_guest_set_bitmap_acceleration(enabled)
                        }
                    Toggle("原版 WindowServer 渲染", isOn: $uikitWindowServer)
                        .onChange(of: uikitWindowServer) { enabled in
                            pq_guest_set_uikit_window_server(enabled)
                        }
                    Toggle("Mac 实体键盘映射输入（英文键盘 + Esc 回主屏）", isOn: $hardwareKeyboardTyping)
                    Toggle("触控板双指滚动 / 滚轮映射滑动", isOn: $trackpadScrollSwipe)
                    HStack {
                        Text("虚拟重力倾斜：\(Int(host.tiltDegrees))°")
                        Spacer()
                        Button("向左") { host.tiltLeft() }
                        Button("回正") { host.resetTilt() }
                        Button("向右") { host.tiltRight() }
                    }
                }

                Section("固件管理") {
                    if let firmware = session.firmware {
                        HStack {
                            Label("已安装 iOS 6.0 (10A403)", systemImage: "checkmark.circle.fill")
                                .foregroundStyle(.green)
                            Spacer()
                            Button("重新安装…") {
                                dismiss()
                                installer.reinstall()
                            }
                            .disabled(installer.isWorking)
                        }
                        Text(firmware.path)
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                    } else {
                        Label("尚未安装 iOS 6.0 固件", systemImage: "arrow.down.circle")
                    }
                    Button("选择本地 .ipsw / 固件归档…") { chooseFirmware() }
                        .disabled(installer.isWorking)
                }

                Section("数据与诊断") {
                    HStack {
                        Button("打开数据目录") {
                            session.openDataFolderInFinder()
                        }
                        Button("浏览 /var/mobile") {
                            session.openGuestMobileFolderInFinder()
                        }
                        Button("浏览 RootFS") {
                            session.openFirmwareFolderInFinder()
                        }
                        .disabled(session.firmware == nil)
                        Spacer()
                        Text("内存约 \(DiagnosticLog.footprintMegabytes()) MB")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                    Toggle("记录诊断日志", isOn: $diagnosticLog)
                        .onChange(of: diagnosticLog) { enabled in
                            if enabled {
                                DiagnosticLog.start(firmwareInstalled: session.firmware != nil)
                            } else {
                                DiagnosticLog.stop()
                            }
                        }
                    HStack {
                        Button("在 Finder 中查看日志") {
                            if !DiagnosticLog.revealLogInFinder() {
                                logMessage = "尚未生成日志文件，请先开启「记录诊断日志」。"
                            } else {
                                logMessage = nil
                            }
                        }
                        if let logMessage {
                            Text(logMessage).font(.caption).foregroundStyle(.secondary)
                        }
                    }
                }
            }
            .formStyle(.grouped)
        }
        .frame(width: 500, height: 610)
    }

    private func chooseApplication() {
        let panel = NSOpenPanel()
        panel.title = "选择已脱壳的 32 位 iOS 6 .ipa 应用"
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        panel.allowedContentTypes = [UTType(filenameExtension: "ipa") ?? .data]
        if panel.runModal() == .OK, let url = panel.url {
            do {
                try session.addApplication(url)
                pickerError = nil
            } catch {
                pickerError = error.localizedDescription
            }
        }
    }

    private func chooseFirmware() {
        let panel = NSOpenPanel()
        panel.title = "选择 iPhone 4 GSM iOS 6.0 (10A403) .ipsw 或固件归档"
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        if panel.runModal() == .OK, let url = panel.url {
            dismiss()
            session.handleIncomingFile(url)
        }
    }
}
