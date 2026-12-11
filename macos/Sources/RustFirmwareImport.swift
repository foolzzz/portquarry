import Foundation

enum RustFirmwareImport {
    struct IpswFailure {
        let message: String
        let damagedDownload: Bool
    }

    private final class Progress {
        let update: (Double) -> Void

        init(_ update: @escaping (Double) -> Void) {
            self.update = update
        }
    }

    static func install(_ archive: URL, into generation: URL, progress: @escaping (Double) -> Void) -> String? {
        let handler = Unmanaged.passRetained(Progress(progress))
        defer { handler.release() }
        let update: pq_import_progress = { context, fraction in
            guard let context else { return }
            Unmanaged<Progress>.fromOpaque(context).takeUnretainedValue().update(fraction)
        }
        var error = [CChar](repeating: 0, count: 512)
        if pq_install_firmware(archive.path, generation.path, update, handler.toOpaque(), &error, error.count) {
            return nil
        }
        return String(cString: error)
    }

    private final class IpswProgress {
        let update: (String, Double) -> Void

        init(_ update: @escaping (String, Double) -> Void) {
            self.update = update
        }
    }

    static func installIpsw(_ archive: URL, key: String, into generation: URL,
                            progress: @escaping (String, Double) -> Void) -> IpswFailure? {
        let handler = Unmanaged.passRetained(IpswProgress(progress))
        defer { handler.release() }
        let update: pq_ipsw_progress = { context, stage, fraction in
            guard let context else { return }
            let label: String
            switch stage {
            case 0: label = "正在校验固件包"
            case 1: label = "正在解密系统镜像"
            default: label = "正在解包 iOS 6 系统"
            }
            Unmanaged<IpswProgress>.fromOpaque(context).takeUnretainedValue().update(label, fraction)
        }
        var error = [CChar](repeating: 0, count: 512)
        let code = pq_install_ipsw(archive.path, key, generation.path, NSTemporaryDirectory(),
                                   update, handler.toOpaque(), &error, error.count)
        return code == 0 ? nil : IpswFailure(message: String(cString: error), damagedDownload: code == -2)
    }
}
