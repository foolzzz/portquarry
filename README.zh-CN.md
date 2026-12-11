# PortQuarry

[English](README.md) · **简体中文**

在现代 iPhone、iPad 和 Android 手机上运行原版 iPhone 4 的 iOS 6.0 用户态。滑动解锁，从 SpringBoard 主屏打开应用，或玩一局随安装包附带的原创 iOS 6 游戏 [BuzzBee](games/buzzbee/README.md)。两个平台共用 Rust ARMv7 CPU 核心和 Darwin 兼容层。

**PortQuarry 是一个实验项目**，目前能运行 iOS 6 并打开部分原版 App，操作流畅度和应用兼容性仍有限。

[项目网站](https://atomsprout.com/portquarry/) · [iOS 演示](https://youtube.com/shorts/G2QIQL0eIkU) · [安卓演示](https://www.youtube.com/shorts/O1Oxu7FRfY8) · [报告问题](https://github.com/atomsprout/portquarry/issues)

## 下载

在 GitHub 上选择发布版本，展开 **Assets** 即可下载安装包和 SHA-256 校验文件。

| iPhone 和 iPad | Android |
| --- | --- |
| **[获取 iOS IPA](https://github.com/atomsprout/portquarry/releases)** | **[获取 Android APK](https://github.com/atomsprout/portquarry/releases)** |
| iOS 或 iPadOS 16 及以上。IPA 需签名后侧载。 | Android 7 及以上的 arm64 设备。打开已签名的 APK 即可安装。 |
| [iOS 安装步骤](#iphone-和-ipad-安装步骤) | [Android 安装步骤](#android-安装步骤) |

### iPhone 和 iPad 安装步骤

下载 IPA，用 [Sideloadly](https://sideloadly.io/)、[AltStore](https://altstore.io/) 或 [SideStore](https://sidestore.io/) 签名并侧载。根据工具提示在设备上打开开发者模式或信任签名。详见 [iOS 安装指南](docs/ios-sideload.md)。

### Android 安装步骤

在手机上下载 APK 并打开。若 Android 提示授权，请允许打开该文件的浏览器或文件管理器安装应用。

设置好 iOS 6 后，在 **PortQuarry Settings → Open IPA…** 选择设备上的 IPA，即可运行兼容的 32 位 iOS 应用。

### 首次启动

1. 打开 PortQuarry，点 **Download iOS 6.0**。应用从 Apple 下载 iPhone 4 GSM 的 **10A403** 固件并在本机解包。下载约 930 MB，安装时请预留约 3.2 GB。
2. 已经下载过固件的话，点 **Choose File** 选取 IPSW 或支持的 PortQuarry 固件归档。也可以点 **Copy Link** 复制链接，或用 iOS 上的 **Safari**、Android 上的 **Open in Browser** 打开同一个 [Apple 下载地址](https://secure-appldnld.apple.com/iOS6/Restore/041-7175.20120919.wvv7Y/iPhone3,1_6.0_10A403_Restore.ipsw)。
3. 滑动解锁，点主屏图标打开应用，按圆形 Home 键返回。主屏向左翻一页就能找到 BuzzBee。齿轮菜单里是 PortQuarry 自己的设置和应用快捷入口。

公开发布的 IPA 和 APK 不含 Apple 固件。归档格式见[固件导入指南](docs/ios-app.md#firmware-and-app-import)。

## 现在能做什么

<p align="center">
  <img src="docs/ios-device-home.png" width="190" alt="在 iPhone 14 上通过 PortQuarry 显示的原版 iOS 6 主屏">
  <img src="docs/ios-device-settings.png" width="190" alt="PortQuarry 中运行的原版 iOS 6 设置">
</p>

iPhone 14 和 Pixel 6 已实测 11 款游戏，均进入实玩。在 iPhone 14 上，这 11 款游戏也用解释器模式复测过。两台真机还验证了解锁、主屏操作和「设置」。0.2.2 另测了 24 个原版应用，两台手机均可从主屏打开。[兼容性清单及测试游戏](docs/compatibility.md)

两台真机的 Safari 都打开过 `example.com`。可以从齿轮菜单打开 **Safari**，也可以启用 **Guest network access**、重启来宾后，从主屏 Safari 图标上网。iOS 6 的 WebKit 对现代网页兼容有限，部分 Apple 服务、音频和相机功能也还有缺口。

- [iPhone 17 Pro 上的 iOS 演示](https://youtube.com/shorts/G2QIQL0eIkU) 展示了固件安装、锁屏、设置、备忘录、计算器和 BuzzBee。
- [Pixel 6 上的安卓演示](https://www.youtube.com/shorts/O1Oxu7FRfY8) 展示了首次启动、滑动解锁、备忘录打字、浏览设置和试玩 BuzzBee。

## 性能实测

- **iOS 和 iPadOS** 普通启动时使用解释器。开发签名版本可通过调试器启用 JIT。设备需要 JIT 脚本时，请先打开 PortQuarry，再在右上角齿轮菜单中点 **Enable JIT with StikDebug**。当前画面对应的来宾实际执行编译后的代码后，帧率旁才会显示 **JIT**。[iOS JIT 设置说明](docs/interpreter.md#arm64-jit)
- **Android** 的 arm64 安装包默认启用 JIT。解释器负责执行 JIT 未编译的指令。

在 iPhone 14 上，《水果忍者：穿靴子的猫》的一次 3.52 秒脚本实玩对照中，解释器平均约 25 FPS，启用 JIT 后约 60 FPS。[JIT 对照测试条件](docs/compatibility.md#iphone-14-jit-comparison)

下表是 2026 年 11 月在真机上测得的原版「设置」和 Home 键历史耗时。两台手机均使用 10A403 固件，单位为秒。

| 设备 | 操作 | 0.2.4 | 0.2.5 |
| --- | --- | ---: | ---: |
| Pixel 6 | 点「设置」→ 显示首帧 | 4.66 | 4.70 |
| Pixel 6 | 点「设置」，再点「通用」→ 显示「通用」 | 10.37 | 8.94 |
| Pixel 6 | 在「设置」按 Home → 显示主屏图标 | 1.85 | 2.39 |
| iPhone 14 | 点「设置」→ 显示首帧 | 2.52 | 2.03 |
| iPhone 14 | 点「设置」，再点「通用」→ 显示「通用」 | 5.35 | 4.36 |
| iPhone 14 | 在「设置」按 Home → 显示主屏图标 | 0.97 | 1.01 |

0.2.5 加快了 CoreGraphics 的两条位图绘制路径，也跳过了「设置」忙碌时的部分中间抓帧。两台真机进入「通用」都更快了。Pixel 6 的「设置」首帧测得约 4.7 秒。按 Home 后，0.2.5 等到 SpringBoard 能接收点击再显示图标，Pixel 6 上比 0.2.4 晚了约半秒。

Pixel 6 每版取三次中位数，包含截图采集耗时。iPhone 14 每版取两次中位数，按来宾画面计时。另一次单独的首次安装验证中，Pixel 6 通过 Wi-Fi 使用正式 0.2.5 APK，从点 **Download iOS 6.0** 到出现锁屏约两分钟。[计时方法与历史数据](docs/compatibility.md#portquarry-025)

## 架构

![PortQuarry 架构图。iOS 和 Android 共用 Rust 会话、ARMv7 CPU 核心和 Darwin 运行时，运行原版 iOS 6。](sites/assets/architecture.svg)

两个平台共用同一套 Rust 会话，由它把触摸交给前台来宾进程，再把原版程序画出的画面交给宿主显示。运行时从 iPhone 4 固件加载原版 Mach-O 可执行文件，并响应它们调用的 Darwin 接口。两端共用解释器和 JIT 后端，JIT 将热点 ARMv7 代码块编译成 AArch64。

[解释器内部实现](docs/interpreter.md) · [移动端宿主与固件](docs/ios-app.md)

## 构建和测试

| 命令 | 依赖与产物 |
| --- | --- |
| `make ios-ipa` | 需要 macOS、Xcode、XcodeGen 和 Rust 目标 `aarch64-apple-ios`。生成未签名的 IPA。 |
| `make android-apk` | 需要 JDK、Android SDK Platform 36、Build Tools 36.0.0、NDK 28.1.13356709 和 Rust 目标 `aarch64-linux-android`。默认用测试密钥签名。 |
| `make macos-app` | 需要 Apple Silicon macOS、Command Line Tools（`swiftc`、`clang`、`codesign`）和 Rust。生成默认启用 AArch64 JIT 的 `build/dist/PortQuarry.app`。 |
| `make test` | 在装有 Xcode 的 macOS 上构建 ARM 来宾测试程序并运行 Rust 测试。只测解释器可运行 `make cpu-test`。 |

Android 正式包使用发布密钥签名。在 Linux 上构建 Android 时，用 `PQ_BUZZBEE_IPA` 指向同一份源码在 macOS 上构建的 BuzzBee IPA。

运行 `PQ_ANDROID_JIT=0 make android-apk` 可构建纯解释器 APK。在 iOS 上用调试器做对照时，在启动环境中设置 `PQ_IOS_JIT=0` 即可使用解释器。[JIT 测试说明](docs/interpreter.md#arm64-jit)

固件已解包时，可在 macOS 上运行来宾冒烟测试。

```sh
make firmware-ios6-smoke FIRMWARE_ROOT=/path/to/10A403/mount
```

[构建与真机测试指南](docs/ios-app.md#build)列出了移动端构建和真机测试命令。

## 参与项目

提交 [GitHub issue](https://github.com/atomsprout/portquarry/issues) 时，请附上 PortQuarry 版本、手机型号、宿主系统版本和复现步骤。齿轮菜单的 **Report a Problem** 会自动填入设备和版本信息。如果应用闪退或 PortQuarry 自己关掉，请打开 **Record diagnostic log**，复现问题后用 **Export Log…** 导出文件附上。也可以在 [Discord](https://discord.gg/eGzEaP6TzR) 或 [Telegram](https://t.me/atomsprout) 交流。

## 许可证

PortQuarry 和 BuzzBee 采用 [Apache 2.0](LICENSE) 许可。随包分发的依赖见[第三方声明](THIRD-PARTY-NOTICES.txt)。
