import AppKit
import Foundation

private func runSelfTest() -> Int32 {
    let jitCode = pq_macos_jit_self_test()
    let expectInterpreter = ProcessInfo.processInfo.environment["PQ_JIT"] == "0"
    let jitOk = expectInterpreter ? (jitCode == 1) : (jitCode == 2)
    let jitMode: String
    switch jitCode {
    case 2: jitMode = "jit_active"
    case 1: jitMode = "interpreter"
    default: jitMode = "failed"
    }

    let hasIcon = Bundle.main.url(forResource: "AppIcon", withExtension: "icns") != nil
    let hasLogo = Bundle.main.url(forResource: "logo", withExtension: "png") != nil
    let hasBuzzBee = Bundle.main.url(forResource: "BuzzBee", withExtension: "ipa", subdirectory: "Games") != nil
    let storagePath = DiagnosticLog.storageRoot.path
    let storageScoped = storagePath.hasSuffix("Library/Application Support/PortQuarry")

    let allOk = jitOk && hasIcon && hasLogo && hasBuzzBee && storageScoped
    let report: [String: Any] = [
        "ok": allOk,
        "jit_code": jitCode,
        "jit_mode": jitMode,
        "expected_mode": expectInterpreter ? "interpreter" : "jit_active",
        "icon_bundled": hasIcon,
        "logo_bundled": hasLogo,
        "buzzbee_bundled": hasBuzzBee,
        "storage_root": storagePath,
        "storage_scoped": storageScoped,
    ]
    if let data = try? JSONSerialization.data(withJSONObject: report, options: [.prettyPrinted, .sortedKeys]),
       let text = String(data: data, encoding: .utf8) {
        print(text)
    }
    return allOk ? 0 : 1
}

if CommandLine.arguments.contains("--self-test") {
    exit(runSelfTest())
}

NSApplication.shared.setActivationPolicy(.regular)
DispatchQueue.main.async {
    NSApplication.shared.activate(ignoringOtherApps: true)
}
PortQuarryMacApp.main()
