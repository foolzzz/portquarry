# PortQuarry

**English** · [简体中文](README.zh-CN.md)

Run the original iPhone 4 iOS 6.0 userland on a modern iPhone, iPad, or Android device. Slide to unlock, launch apps from SpringBoard, and play [BuzzBee](games/buzzbee/README.md), a game written for iOS 6 and included in both builds. Both hosts share a Rust ARMv7 CPU core and Darwin compatibility layer.

**PortQuarry is an experimental project** that runs iOS 6 and can open some of its original apps, with limited performance and app compatibility.

[Project website](https://atomsprout.com/portquarry/) · [iOS demo](https://youtube.com/shorts/G2QIQL0eIkU) · [Android demo](https://www.youtube.com/shorts/O1Oxu7FRfY8) · [Report an issue](https://github.com/atomsprout/portquarry/issues)

## Download

Choose a release on GitHub and expand **Assets** for the installers and SHA-256 checksums.

| iPhone and iPad | Android |
| --- | --- |
| **[Get iOS IPA](https://github.com/atomsprout/portquarry/releases)** | **[Get Android APK](https://github.com/atomsprout/portquarry/releases)** |
| iOS or iPadOS 16+. Sign the IPA before sideloading. | Android 7+ on arm64. Open the signed APK to install. |
| [iOS installation steps](#iphone-and-ipad-setup) | [Android installation steps](#android-setup) |

### iPhone and iPad setup

Download the IPA and use [Sideloadly](https://sideloadly.io/), [AltStore](https://altstore.io/), or [SideStore](https://sidestore.io/) to sign and install it. Follow your tool's prompts for Developer Mode and signing trust. See the [full iOS installation guide](docs/ios-sideload.md).

### Android setup

Download the APK to your phone and open it. If Android prompts you, allow installs from the browser or file manager that opened the APK.

After setting up iOS 6, open **PortQuarry Settings → Open IPA…** to run a compatible 32-bit iOS app from a file on your device.

### First launch

1. Open PortQuarry and tap **Download iOS 6.0**. The app downloads the iPhone 4 GSM firmware, build **10A403**, from Apple and unpacks it on your device. The download is about 930 MB. Keep about 3.2 GB free for setup.
2. If you've already downloaded the firmware, tap **Choose File** and select the IPSW or a supported PortQuarry firmware archive. **Copy Link** and **Safari** on iOS or **Open in Browser** on Android give you the same [Apple download](https://secure-appldnld.apple.com/iOS6/Restore/041-7175.20120919.wvv7Y/iPhone3,1_6.0_10A403_Restore.ipsw).
3. Slide to unlock, tap an app on the Home screen, and press the round Home button to go back. Swipe left from the first page to find BuzzBee. The gear opens PortQuarry's host settings and app shortcuts.

The public IPA and APK ship without Apple firmware. See the [firmware import guide](docs/ios-app.md#firmware-and-app-import) for archive formats.

## What works

<p align="center">
  <img src="docs/ios-device-home.png" width="190" alt="Original iOS 6 Home screen running in PortQuarry on an iPhone 14">
  <img src="docs/ios-device-settings.png" width="190" alt="Original iOS 6 Settings running in PortQuarry">
</p>

Eleven games reached gameplay on iPhone 14 and Pixel 6. The same eleven were also tested on iPhone 14 in interpreter mode. Physical-device checks cover unlocking, Home-screen navigation, and Settings. A separate 0.2.2 test opened 24 stock apps on both phones. [Compatibility notes and tested games](docs/compatibility.md)

Safari loaded `example.com` on both devices. Open **Safari** from the gear menu, or enable **Guest network access** and restart the guest to browse from the Home screen icon. Modern websites can fail in iOS 6 WebKit. Several Apple services and some audio and camera features remain limited.

- [iOS demo on an iPhone 17 Pro](https://youtube.com/shorts/G2QIQL0eIkU) shows firmware setup, the lock screen, Settings, Notes, Calculator, and BuzzBee.
- [Android demo on a Pixel 6](https://www.youtube.com/shorts/O1Oxu7FRfY8) shows the first launch, unlocking, typing in Notes, browsing Settings, and playing BuzzBee.

## Performance

- **iOS and iPadOS** use the interpreter on a normal launch. Development-signed builds can use optional JIT through a debugger. On devices that need a JIT script, use **Enable JIT with StikDebug** in PortQuarry’s settings. **JIT** appears next to the frame rate once the visible guest executes compiled code. [iOS JIT setup](docs/interpreter.md#arm64-jit)
- **Android** enables JIT by default in the arm64 APK. The interpreter handles the remaining instructions.

On iPhone 14, *Fruit Ninja: Puss in Boots* averaged about 25 FPS with the interpreter and 60 FPS with JIT over matched 3.52-second gameplay samples. [JIT test conditions](docs/compatibility.md#iphone-14-jit-comparison)

The historical Settings and Home timings below were recorded in November 2026 on physical phones using iOS 6.0 build 10A403. All times are in seconds.

| Device | Action | 0.2.4 | 0.2.5 |
| --- | --- | ---: | ---: |
| Pixel 6 | Tap Settings → first frame | 4.66 | 4.70 |
| Pixel 6 | Tap Settings, then General → General visible | 10.37 | 8.94 |
| Pixel 6 | Press Home in Settings → icons visible | 1.85 | 2.39 |
| iPhone 14 | Tap Settings → first frame | 2.52 | 2.03 |
| iPhone 14 | Tap Settings, then General → General visible | 5.35 | 4.36 |
| iPhone 14 | Press Home in Settings → icons visible | 0.97 | 1.01 |

0.2.5 sped up two CoreGraphics bitmap routines and skipped intermediate frames while Settings was busy. Reaching General got faster on both phones. On the Pixel 6, the first Settings frame took about 4.7 seconds. The Home icons appeared about half a second later than in 0.2.4 because PortQuarry waited for SpringBoard to accept input before showing them.

Pixel 6 results are medians of three runs per version and include screenshot capture time. iPhone 14 results are medians of two runs per version timed from guest frames. In a separate clean-install check, the public 0.2.5 APK took about two minutes on a Pixel 6 over Wi-Fi from tapping **Download iOS 6.0** to seeing the lock screen. [Benchmark notes and earlier results](docs/compatibility.md#portquarry-025)

## Architecture

![PortQuarry architecture. The iOS and Android hosts share a Rust session, ARMv7 CPU core, and Darwin runtime for the original iOS 6 guest.](sites/assets/architecture.svg)

The shared Rust session passes touches to the foreground guest and returns frames to either host. The runtime loads the original Mach-O executables from the iPhone 4 firmware and supplies the Darwin interfaces they call. Both platforms share the interpreter and the JIT backend, which compiles hot ARMv7 blocks to AArch64.

[Interpreter internals](docs/interpreter.md) · [Mobile host and firmware notes](docs/ios-app.md)

## Build and test

| Command | Requirements and output |
| --- | --- |
| `make ios-ipa` | macOS, Xcode, XcodeGen, and Rust target `aarch64-apple-ios`. Builds an unsigned IPA. |
| `make android-apk` | JDK, Android SDK Platform 36, Build Tools 36.0.0, NDK 28.1.13356709, and Rust target `aarch64-linux-android`. Builds a test-signed APK by default. |
| `make macos-app` | Apple Silicon macOS with Command Line Tools (`swiftc`, `clang`, `codesign`) and Rust. Builds `build/dist/PortQuarry.app` with native AArch64 JIT enabled. |
| `make test` | Run on macOS with Xcode to build the ARM guest probes and run the Rust test suites. Use `make cpu-test` for the interpreter tests alone. |

Android release artifacts use the release signing key. For Linux Android builds, set `PQ_BUZZBEE_IPA` to a BuzzBee IPA built from the same checkout on macOS.

Use `PQ_ANDROID_JIT=0 make android-apk` to build an interpreter-only APK. For an iOS comparison under the debugger, set `PQ_IOS_JIT=0` in the launch environment. [JIT testing details](docs/interpreter.md#arm64-jit)

With the supported firmware already unpacked, run the guest smoke tests on macOS.

```sh
make firmware-ios6-smoke FIRMWARE_ROOT=/path/to/10A403/mount
```

The [source-build and device-test guide](docs/ios-app.md#build) covers the mobile build and device test commands.

## Contributing

When [opening a GitHub issue](https://github.com/atomsprout/portquarry/issues), include the PortQuarry version, phone model, host OS version, and steps to reproduce. The gear menu's **Report a Problem** action fills in the device and version. If an app crashes or PortQuarry closes, turn on **Record diagnostic log**, reproduce the problem, and attach the file from **Export Log…**. Questions are welcome on [Discord](https://discord.gg/eGzEaP6TzR) and [Telegram](https://t.me/atomsprout).

The app icon is based on a design by [east2-west](https://github.com/east2-west), contributed in [#19](https://github.com/atomsprout/portquarry/issues/19).

## License

PortQuarry and BuzzBee are licensed under [Apache 2.0](LICENSE). See the [third-party notices](THIRD-PARTY-NOTICES.txt) for bundled dependencies.
