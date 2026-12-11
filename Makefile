GUEST = build/abi-probe
PACKAGE_VERSION ?= 0.5.36
IOS_SIMULATOR ?= booted
IOS_PACKAGE ?= build/dist/PortQuarry-$(PACKAGE_VERSION)-iOS-arm64-unsigned.ipa
ANDROID_PACKAGE ?= build/dist/PortQuarry-$(PACKAGE_VERSION)-Android-arm64.apk
MACOS_APP ?= build/dist/PortQuarry.app
MACOS_APP_WITH_IOS6 ?= build/dist/PortQuarry-$(PACKAGE_VERSION)-macOS-arm64-with-ios6.app
ANDROID_VERSION_CODE ?= 20057

.PHONY: cpu cpu-test ios-simulator ios-ipa ios-device-check release
cpu:
	cd cpu && cargo build --locked --release

cpu-test:
	cd cpu && cargo test --locked --release

.PHONY: rust-runtime-smoke
rust-runtime-smoke: $(GUEST) build/workqueue-probe
	cargo test --locked --manifest-path runtime/Cargo.toml --release
	cargo run --locked --manifest-path runtime/Cargo.toml --release -- run $(GUEST)
	cargo run --locked --manifest-path runtime/Cargo.toml --release -- run build/workqueue-probe

.PHONY: rust-memory-entry-smoke
rust-memory-entry-smoke: build/memory-entry-probe
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the iPhone 4 GSM iOS 6.0 firmware root" >&2; exit 2; }
	cargo run --locked --manifest-path runtime/Cargo.toml --release -- run-firmware \
		--image $< "$(FIRMWARE_ROOT)" /usr/bin/memory-entry-probe

build/memory-entry-probe: guest/memory-entry-probe.c guest/link/libSystem-vm.tbd | build
	xcrun clang -target armv7-apple-ios6.0 -isysroot /var/empty -marm -O2 -ffreestanding \
		-fno-stack-protector -nostdlib -Wno-incompatible-sysroot $^ -o $@

.PHONY: rust-firmware-entry-smoke rust-firmware-render-smoke rust-window-server-smoke rust-settings-touch-smoke
rust-firmware-entry-smoke:
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the iPhone 4 GSM iOS 6.0 firmware root" >&2; exit 2; }
	cargo build --locked --manifest-path runtime/Cargo.toml --release
	@set -e; for guest in /sbin/launchd /usr/libexec/backboardd \
		/Applications/Preferences.app/Preferences /System/Library/CoreServices/SpringBoard.app/SpringBoard; do \
		printf '%s\n' "$$guest"; \
		runtime/target/release/portquarry-runtime run-firmware --stop-at-entry "$(FIRMWARE_ROOT)" "$$guest"; \
	done

rust-firmware-render-smoke: build/graphics-probe build/check-frame
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the iPhone 4 GSM iOS 6.0 firmware root" >&2; exit 2; }
	cargo build --locked --manifest-path runtime/Cargo.toml --release
	runtime/target/release/portquarry-runtime run-firmware --image $< "$(FIRMWARE_ROOT)" \
		/usr/bin/graphics-probe > build/rust-coregraphics.ppm
	build/check-frame build/rust-coregraphics.ppm

rust-window-server-smoke:
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the iPhone 4 GSM iOS 6.0 firmware root" >&2; exit 2; }
	cargo build --locked --manifest-path runtime/Cargo.toml --release
	runtime/target/release/portquarry-runtime run-firmware --stop-at-window-server "$(FIRMWARE_ROOT)" \
		/Applications/Preferences.app/Preferences -RegisterForSystemEvents YES
	runtime/target/release/portquarry-runtime run-firmware --stop-at-window-server "$(FIRMWARE_ROOT)" \
		/System/Library/CoreServices/SpringBoard.app/SpringBoard

rust-settings-touch-smoke: build/check-frame
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the iPhone 4 GSM iOS 6.0 firmware root" >&2; exit 2; }
	cargo build --locked --manifest-path runtime/Cargo.toml --release
	runtime/target/release/portquarry-runtime run-firmware --capture-uikit-frame build/rust-prefs-tap.ppm \
		--tap 118 363 "$(FIRMWARE_ROOT)" /Applications/Preferences.app/Preferences -RegisterForSystemEvents YES
	build/check-frame --settings-tap build/rust-prefs-tap.ppm

# IOS_ENVIRONMENT passes PQ_NAME=value pairs to the app, e.g. PQ_FIRMWARE_ROOT and PQ_AUTORUN.
ios-simulator:
	ios/scripts/run-simulator.sh "$(IOS_SIMULATOR)" $(IOS_ENVIRONMENT)

# Scripted scenarios on a connected device that has the app and a firmware installed.
ios-device-check:
	@test -n "$(IOS_DEVICE)" || { echo "Set IOS_DEVICE to the device UDID" >&2; exit 2; }
	ios/scripts/device-check.sh "$(IOS_DEVICE)" build/ios-device-check

ios-ipa:
	IOS_MARKETING_VERSION="$(PACKAGE_VERSION)" ios/scripts/build-ipa.sh "$(IOS_PACKAGE)"

# The package with bundled firmware is for people who hold that firmware; do not publish it openly.
IOS_FIRMWARE_ARCHIVE ?= artifacts/firmware/ios6/ios6-root.tar.zst
IOS_PACKAGE_WITH_IOS6 ?= build/dist/PortQuarry-$(PACKAGE_VERSION)-iOS-arm64-unsigned-with-ios6.ipa

.PHONY: ios-ipa-with-ios6
ios-ipa-with-ios6:
	@test -f "$(IOS_FIRMWARE_ARCHIVE)" || { echo "Pack the firmware first with the pack-ios-firmware Rust tool. See docs/ios-app.md." >&2; exit 2; }
	IOS_MARKETING_VERSION="$(PACKAGE_VERSION)" ios/scripts/build-ipa.sh "$(IOS_PACKAGE_WITH_IOS6)" "$(IOS_FIRMWARE_ARCHIVE)"

# Release packages use the same version on both platforms.
.PHONY: android-release-apk
android-release-apk:
	bash android/build-apk.sh "$(ANDROID_PACKAGE)" "$(PACKAGE_VERSION)" "$(ANDROID_VERSION_CODE)"

release: ios-ipa android-release-apk
	@ls -1 "$(IOS_PACKAGE)" "$(ANDROID_PACKAGE)"

# The same package with the iOS 6 firmware inside, for people who hold that firmware.
.PHONY: release-with-ios6
release-with-ios6: ios-ipa-with-ios6
	@ls -1 "$(IOS_PACKAGE_WITH_IOS6)"

.PHONY: demo

demo: $(GUEST)
	cargo run --locked --manifest-path runtime/Cargo.toml --release -- run $(GUEST)

build:
	mkdir -p $@

build/abi-probe.o: guest/abi-probe.s | build
	xcrun clang -target armv7-apple-ios5.0 -isysroot / -c $< -o $@

$(GUEST): build/abi-probe.o
	xcrun ld -arch armv7 -static -ios_version_min 5.0 -e _start $< -o $@

.PHONY: firmware-ios6-smoke
firmware-ios6-smoke: rust-firmware-entry-smoke rust-firmware-render-smoke rust-settings-touch-smoke \
	rust-springboard-smoke app-resume-smoke app-switcher-kill-smoke rust-photos-smoke camera-smoke notes-smoke rust-buzzbee-smoke \
	input-probe-smoke sound-probe-smoke battery-smoke low-battery-smoke search-smoke mail-smoke calendar-smoke live-install-smoke pinyin-smoke handwriting-smoke \
	traditional-pinyin-smoke romaji-smoke korean-smoke spotlight-swipe-smoke compass-smoke region-smoke \
	app-container-smoke

.PHONY: rust-photos-smoke
rust-photos-smoke:
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the iPhone 4 GSM iOS 6.0 firmware root" >&2; exit 2; }
	cargo run --locked --manifest-path runtime/Cargo.toml --release --example photos-smoke -- \
		"$(FIRMWARE_ROOT)" build/rust-photos

# The original Notes adds and saves a note.
.PHONY: notes-smoke
notes-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the mounted iOS 6.0 image" >&2; exit 2; }
	cargo run --locked --manifest-path runtime/Cargo.toml --release --example notes-smoke -- \
		"$(FIRMWARE_ROOT)" build/rust-notes

# The Simplified Chinese Pinyin keyboard offers candidates and commits 你 in Notes.
.PHONY: pinyin-smoke
pinyin-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the mounted iOS 6.0 image" >&2; exit 2; }
	cargo run --locked --manifest-path runtime/Cargo.toml --release --example pinyin-smoke -- \
		"$(FIRMWARE_ROOT)" build/rust-pinyin

# A stroke on the Simplified Chinese handwriting keyboard is recognised and commits 一 in Notes.
.PHONY: handwriting-smoke
handwriting-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the mounted iOS 6.0 image" >&2; exit 2; }
	cargo run --locked --manifest-path runtime/Cargo.toml --release --example handwriting-smoke -- \
		"$(FIRMWARE_ROOT)" build/rust-handwriting

# The Traditional Chinese Pinyin keyboard commits 國 or 過 for "guo" in Notes.
.PHONY: traditional-pinyin-smoke
traditional-pinyin-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the mounted iOS 6.0 image" >&2; exit 2; }
	cargo run --locked --manifest-path runtime/Cargo.toml --release --example traditional-pinyin-smoke -- \
		"$(FIRMWARE_ROOT)" build/rust-traditional-pinyin

# The Japanese Romaji keyboard composes に from "ni" and commits it in Notes.
.PHONY: romaji-smoke
romaji-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the mounted iOS 6.0 image" >&2; exit 2; }
	cargo run --locked --manifest-path runtime/Cargo.toml --release --example romaji-smoke -- \
		"$(FIRMWARE_ROOT)" build/rust-romaji

# The Korean keyboard composes 한 and commits it in Notes.
.PHONY: korean-smoke
korean-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the mounted iOS 6.0 image" >&2; exit 2; }
	cargo run --locked --manifest-path runtime/Cargo.toml --release --example korean-smoke -- \
		"$(FIRMWARE_ROOT)" build/rust-korean

# The original Mail account form brings up the keyboard and takes typing.
.PHONY: mail-smoke
mail-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the mounted iOS 6.0 image" >&2; exit 2; }
	cargo run --locked --manifest-path runtime/Cargo.toml --release --example mail-smoke -- \
		"$(FIRMWARE_ROOT)" build/rust-mail

# The original Calendar and Reminders save entries through the original calaccessd.
.PHONY: calendar-smoke
calendar-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the mounted iOS 6.0 image" >&2; exit 2; }
	cargo run --locked --manifest-path runtime/Cargo.toml --release --example calendar-smoke -- \
		"$(FIRMWARE_ROOT)" build/rust-calendar

# BuzzBee, the game that comes with PortQuarry: built from source, then played in the guest.
.PHONY: buzzbee
buzzbee: | build
	games/buzzbee/build.sh build/BuzzBee.ipa

.PHONY: rust-buzzbee-smoke
rust-buzzbee-smoke: buzzbee
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the mounted iOS 6.0 image" >&2; exit 2; }
	mkdir -p build/rust-buzzbee
	unzip -qo build/BuzzBee.ipa -d build/rust-buzzbee
	cargo run --locked --manifest-path runtime/Cargo.toml --release --example buzzbee-smoke -- \
		"$(FIRMWARE_ROOT)" build/rust-buzzbee/Payload/BuzzBee.app build/rust-buzzbee

# InputProbe logs the input UIKit hands it; the check compares that with what the host sent.
.PHONY: input-probe
input-probe: | build
	tests/input-probe/build.sh build/InputProbe.ipa

.PHONY: input-probe-smoke
input-probe-smoke: input-probe
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the mounted iOS 6.0 image" >&2; exit 2; }
	mkdir -p build/input-probe
	unzip -qo build/InputProbe.ipa -d build/input-probe
	cargo run --locked --manifest-path runtime/Cargo.toml --release --example input-probe-smoke -- \
		"$(FIRMWARE_ROOT)" build/input-probe/Payload/InputProbe.app

# SoundProbe makes system sounds of its own files, sets up its audio session, opens OpenAL and
# streams an AudioQueue while its main thread stays busy; the check reads what reached the host.
.PHONY: sound-probe
sound-probe: | build
	tests/sound-probe/build.sh build/SoundProbe.ipa

.PHONY: sound-probe-smoke
sound-probe-smoke: sound-probe
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the mounted iOS 6.0 image" >&2; exit 2; }
	mkdir -p build/sound-probe
	unzip -qo build/SoundProbe.ipa -d build/sound-probe
	cargo run --locked --manifest-path runtime/Cargo.toml --release --example sound-probe-smoke -- \
		"$(FIRMWARE_ROOT)" build/sound-probe/Payload/SoundProbe.app

# SPY mouse's sound effects and music (#55). The games aren't in the repository:
# make game-audio-smoke FIRMWARE_ROOT=... SPYMOUSE_IPAS="SPYmouse-1.0.1.ipa SPYmouse-1.1.1.ipa"
.PHONY: game-audio-smoke
game-audio-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the extracted iPhone3,1 10A403 firmware" >&2; exit 2; }
	@test -n "$(SPYMOUSE_IPAS)" || { echo "Set SPYMOUSE_IPAS to the SPY mouse .ipa paths" >&2; exit 2; }
	cargo run --locked --manifest-path mobile/Cargo.toml --release --example game-audio-smoke -- \
		"$(FIRMWARE_ROOT)" build/game-audio $(SPYMOUSE_IPAS)

# Games that play through a RemoteIO audio unit render sound on time, and Minecraft PE's OpenAL
# footsteps reach the host (#67); then the same with no host output (PQ_HOST_AUDIO_UNAVAILABLE=1).
# The games aren't in the repository; list Where's My Water and Minecraft PE 0.3.3 (named mcpe-*):
# make game-sound-smoke FIRMWARE_ROOT=... GAME_SOUND_IPAS="'.../WheresMyWaterFree-1.0.2.ipa' .../mcpe-0.3.3.ipa"
.PHONY: game-sound-smoke
game-sound-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the extracted iPhone3,1 10A403 firmware" >&2; exit 2; }
	@test -n "$(GAME_SOUND_IPAS)" || { echo "Set GAME_SOUND_IPAS to the .ipa paths" >&2; exit 2; }
	cargo run --locked --manifest-path mobile/Cargo.toml --release --example game-sound-smoke -- \
		"$(FIRMWARE_ROOT)" build/game-sound $(GAME_SOUND_IPAS)
	PQ_HOST_AUDIO_UNAVAILABLE=1 cargo run --locked --manifest-path mobile/Cargo.toml --release --example game-sound-smoke -- \
		"$(FIRMWARE_ROOT)" build/game-sound-silent $(GAME_SOUND_IPAS)

# With no host audio output at all, SoundProbe's AudioQueue still gets its buffers back on time
# and its OpenAL and system sounds still finish.
.PHONY: silent-audio-smoke
silent-audio-smoke: sound-probe
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the mounted iOS 6.0 image" >&2; exit 2; }
	mkdir -p build/sound-probe
	unzip -qo build/SoundProbe.ipa -d build/sound-probe
	PQ_HOST_AUDIO_UNAVAILABLE=1 cargo run --locked --manifest-path runtime/Cargo.toml --release --example sound-probe-smoke -- \
		"$(FIRMWARE_ROOT)" build/sound-probe/Payload/SoundProbe.app

# The status bar of Notes and SpringBoard's lock screen follow the host's battery.
.PHONY: battery-smoke
battery-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the extracted iPhone3,1 10A403 firmware" >&2; exit 2; }
	cargo run --locked --manifest-path runtime/Cargo.toml --release --example battery-smoke -- \
		"$(FIRMWARE_ROOT)" build/battery

# Dismissing SpringBoard's Low Battery alert, then opening apps, leaves SpringBoard running (#64).
.PHONY: low-battery-smoke
low-battery-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the extracted iPhone3,1 10A403 firmware" >&2; exit 2; }
	cargo run --locked --manifest-path mobile/Cargo.toml --release --example low-battery-smoke -- \
		"$(FIRMWARE_ROOT)" build/low-battery

# The original Compass turns its dial with the heading locationd works out from the magnetometer.
.PHONY: compass-smoke
compass-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the extracted iPhone3,1 10A403 firmware" >&2; exit 2; }
	cargo run --locked --manifest-path runtime/Cargo.toml --release --example compass-smoke -- \
		"$(FIRMWARE_ROOT)" build/compass

# Searching for "no" on SpringBoard's search page lists Notes, and the result opens it.
.PHONY: search-smoke
search-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the extracted iPhone3,1 10A403 firmware" >&2; exit 2; }
	cargo run --locked --manifest-path runtime/Cargo.toml --release --example search-smoke -- \
		"$(FIRMWARE_ROOT)" build/search

.PHONY: rust-springboard-smoke
rust-springboard-smoke:
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the extracted iPhone3,1 10A403 firmware" >&2; exit 2; }
	cargo run --locked --manifest-path runtime/Cargo.toml --release --example springboard-smoke -- \
		"$(FIRMWARE_ROOT)" build/rust-springboard

# The app used last stays suspended behind Home and comes back where it was.
.PHONY: app-resume-smoke
app-resume-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the extracted iPhone3,1 10A403 firmware" >&2; exit 2; }
	cargo run --locked --manifest-path mobile/Cargo.toml --release --example app-resume-smoke -- \
		"$(FIRMWARE_ROOT)" build/app-resume

# An imported app appears on the running Home screen, opens, and goes away again when removed.
.PHONY: live-install-smoke
live-install-smoke: buzzbee
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the extracted iPhone3,1 10A403 firmware" >&2; exit 2; }
	cargo run --locked --manifest-path mobile/Cargo.toml --release --example live-install-smoke -- \
		"$(FIRMWARE_ROOT)" build/live-install build/BuzzBee.ipa

# Closing the suspended app in the multitasking bar ends it; its next launch starts afresh.
.PHONY: app-switcher-kill-smoke
app-switcher-kill-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the extracted iPhone3,1 10A403 firmware" >&2; exit 2; }
	cargo run --locked --manifest-path mobile/Cargo.toml --release --example app-switcher-kill-smoke -- \
		"$(FIRMWARE_ROOT)" build/app-switcher-kill

# ContainerProbe records where an app's data goes: each imported app gets its own container, which
# removing the app deletes, and apps from before containers keep the shared home with their saves.
.PHONY: container-probe
container-probe: | build
	tests/container-probe/build.sh build/ContainerProbe.ipa

.PHONY: app-container-smoke
app-container-smoke: container-probe
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the extracted iPhone3,1 10A403 firmware" >&2; exit 2; }
	cargo run --locked --manifest-path mobile/Cargo.toml --release --example app-container-smoke -- \
		"$(FIRMWARE_ROOT)" build/app-container build/ContainerProbe.ipa

# Imported games open afresh, again and again, without falling back to the Home screen (#57).
# GAME_IPAS lists Angry Birds Rio 1.2.1 and Flappy Bird 1.2, in that order, quoted for the shell
# if a path has spaces. GAME_ROUNDS sets the launches of each (3). PQ_SLOW_HOST=20 runs
# the guest about 20 times slower, as on a slow phone; the games must still open.
# PQ_HOST_OPENAL_UNAVAILABLE=1 keeps the host's OpenAL device from opening, as on an iPhone whose
# audio session another app holds; the games must still open, silently.
.PHONY: game-launch-smoke
game-launch-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the extracted iPhone3,1 10A403 firmware" >&2; exit 2; }
	@test -n "$(GAME_IPAS)" || { echo "Set GAME_IPAS to AngryBirdsRio-1.2.1.ipa and FlappyBird-1.2.ipa" >&2; exit 2; }
	cargo run --locked --manifest-path mobile/Cargo.toml --release --example game-launch-smoke -- \
		"$(FIRMWARE_ROOT)" build/game-launch $(or $(GAME_ROUNDS),3) $(GAME_IPAS)

# Flappy Bird 1.2 moves at its real speed: 60 game steps a second, each frame a new one (#66).
# The guest clocks and the display link's vsyncs are also checked by the runtime's unit tests.
# PQ_SLOW_HOST=N runs the guest about N times slower; every frame shown must still be new.
.PHONY: game-speed-smoke
game-speed-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the extracted iPhone3,1 10A403 firmware" >&2; exit 2; }
	@test -n "$(FLAPPY_BIRD_IPA)" || { echo "Set FLAPPY_BIRD_IPA to FlappyBird-1.2.ipa" >&2; exit 2; }
	cargo run --locked --manifest-path mobile/Cargo.toml --release --example game-speed-smoke -- \
		"$(FIRMWARE_ROOT)" build/game-speed "$(FLAPPY_BIRD_IPA)"

# Each given SPY mouse IPA gets from a fresh Home screen to its main menu without aborting.
# Not part of firmware-ios6-smoke: the IPAs are not in the repository.
.PHONY: spymouse-smoke
spymouse-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the extracted iPhone3,1 10A403 firmware" >&2; exit 2; }
	@test -n "$(SPYMOUSE_IPAS)" || { echo "Set SPYMOUSE_IPAS to the SPY mouse .ipa paths" >&2; exit 2; }
	cargo run --locked --manifest-path mobile/Cargo.toml --release --example spymouse-smoke -- \
		"$(FIRMWARE_ROOT)" build/spymouse-smoke $(SPYMOUSE_IPAS)

# Leaving the search page after typing, by swipe or Home, shows the first Home page in place.
.PHONY: spotlight-swipe-smoke
spotlight-swipe-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the extracted iPhone3,1 10A403 firmware" >&2; exit 2; }
	cargo run --locked --manifest-path mobile/Cargo.toml --release --example spotlight-swipe-smoke -- \
		"$(FIRMWARE_ROOT)" build/spotlight-swipe

# Picking another Region Format in Settings reaches the running Home screen, whose clock
# turns to the region's 24-hour time.
.PHONY: region-smoke
region-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the extracted iPhone3,1 10A403 firmware" >&2; exit 2; }
	cargo run --locked --manifest-path mobile/Cargo.toml --release --example region-smoke -- \
		"$(FIRMWARE_ROOT)" build/region

# The original Camera saves a picture through the original assetsd.
.PHONY: camera-smoke rust-camera-smoke
rust-camera-smoke: camera-smoke
camera-smoke: | build
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the iPhone 4 GSM iOS 6.0 firmware root" >&2; exit 2; }
	cargo run --locked --manifest-path runtime/Cargo.toml --release --example camera-smoke -- \
		"$(FIRMWARE_ROOT)" build/rust-camera

build/check-frame: tests/check_frame.rs | build
	rustc --edition=2021 -O $< -o $@

build/graphics-probe: build/graphics.o build/graphics-traps.o guest/link/CoreGraphics.tbd guest/link/libSystem.B.tbd
	xcrun ld -arch armv7 -ios_version_min 5.0 -bind_at_load -e _start $^ -o $@

build/graphics.o: guest/graphics.c | build
	xcrun clang -target armv7-apple-ios5.0 -isysroot / -marm -O2 -ffreestanding -fno-stack-protector -c $< -o $@

build/graphics-traps.o: guest/graphics-traps.s | build
	xcrun clang -target armv7-apple-ios5.0 -isysroot / -c $< -o $@

.PHONY: firmware-openal-test
firmware-openal-test: build/openal-probe
	@test -n "$(FIRMWARE_ROOT)" || { echo "Set FIRMWARE_ROOT to the mounted iOS 6.0 image" >&2; exit 2; }
	cargo build --locked --manifest-path runtime/Cargo.toml --release
	runtime/target/release/portquarry-runtime run-firmware --openal --image $< "$(FIRMWARE_ROOT)" \
		/usr/bin/openal-probe

build/openal-probe: build/openal-probe.o build/graphics-traps.o guest/link/OpenAL.tbd guest/link/libSystem.B.tbd
	xcrun ld -arch armv7 -ios_version_min 6.0 -bind_at_load -e _start $^ -o $@

build/openal-probe.o: guest/openal-probe.c | build
	xcrun clang -target armv7-apple-ios6.0 -isysroot / -marm -O2 -ffreestanding -fno-stack-protector -c $< -o $@

.PHONY: test
test: cpu-test rust-runtime-smoke
	cargo test --locked --manifest-path mobile/Cargo.toml --release

build/workqueue-probe: build/workqueue-probe.o
	xcrun ld -arch armv7 -static -ios_version_min 5.0 -e _start $< -o $@

build/workqueue-probe.o: guest/workqueue-probe.s | build
	xcrun clang -target armv7-apple-ios5.0 -isysroot / -c $< -o $@

.PHONY: android-apk
android-apk:
	bash android/build-apk.sh

.PHONY: macos-app macos-app-with-ios6
macos-app:
	bash macos/build-app.sh "$(MACOS_APP)" "$(PACKAGE_VERSION)"

macos-app-with-ios6:
	@test -f "$(IOS_FIRMWARE_ARCHIVE)" || { echo "Pack the firmware first with pack-ios-firmware into $(IOS_FIRMWARE_ARCHIVE)." >&2; exit 2; }
	bash macos/build-app.sh "$(MACOS_APP_WITH_IOS6)" "$(PACKAGE_VERSION)" "$(IOS_FIRMWARE_ARCHIVE)"
