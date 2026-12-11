use crate::bsd::{self, Files, EBADF, EFAULT, EINVAL, EIO, ENOENT, ENOTSUP, MAX_IO};
use crate::camera::Camera;
use crate::firmware::{Firmware, SharedCache, CAPABILITIES};
use crate::gles::Gles;
use crate::input::{Input, TouchPhase};
use crate::lifecycle::{self, Lifecycle};
use crate::mach::{Mach, MessageResult, PhotoRelay, WorkspaceLaunch};
use crate::macho::{word, FileType, Image};
use crate::openal::OpenAl;
use crate::pattern_tiles::PatternTiles;
use crate::process_info::ProcessInfo;
use crate::semaphore;
use crate::springboard_uninstall::SpringBoardUninstall;
use crate::threads::{Action, Scheduler};
use crate::touch_inbox::TouchInbox;
use crate::vm::Vm;
use crate::wallpaper::{self, WallpaperUpdates};
use crate::workspace_snapshot::WorkspaceSnapshot;
use crate::mach::bridge::{self, Bridge};
use crate::{calendar, checkpoint, events, photos};
use pqcpu::cpu::{Cpu, State, Stop};
use pqcpu::mem::{Memory, PAGE_SIZE, PROT_R, PROT_W};
use pqcpu::{state_reg_write, REG_PC_INTERWORK};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const STACK_TOP: u32 = 0x2fd00000;
const STACK_SIZE: u32 = 1024 * 1024;
const STACK_BASE: u32 = STACK_TOP - STACK_SIZE;
const MAX_SEGMENT_SIZE: u32 = 128 * 1024 * 1024;
pub(crate) const PID: u32 = 42;
const THREAD_QUANTUM: u64 = 250_000;
/// The iPhone 4's 800 MHz Cortex-A8 completes roughly this many instructions a second in app code.
const IPHONE_4_INSTRUCTIONS_PER_SECOND: f64 = 500_000_000.0;
/// How long a Mach send without a timeout waits for room in a full queue. XNU waits forever, but
/// a port that nothing in the runtime receives from must not hang the thread for good.
const BLOCKED_SEND_LIMIT: Duration = Duration::from_secs(2);
const PRIO_DARWIN_THREAD: u32 = 3;
const PRIO_DARWIN_PROCESS: u32 = 4;
const PRIO_DARWIN_BG: u32 = 0x1000;
const UNMASKABLE_SIGNALS: u32 = (1 << (9 - 1)) | (1 << (17 - 1));
const WINDOW_SERVER: &[u8] = b"com.apple.CARenderServer";

enum Completion {
    Address,
    Display,
    Exit(u8),
    ServiceReply(Vec<u8>),
    PhotoDeviceCache,
    ServicesReady,
    DaemonSlice,
    PreferencesSaved(bool),
}

#[derive(Clone, Copy)]
enum Boundary<'a> {
    Exit,
    Address(u32),
    TimedAddress(u32, Instant),
    AddressOrDisplay(u32, Instant),
    Display(Instant),
    ServiceReply {
        service: &'static [u8],
        message: u32,
        deadline: Instant,
    },
    PhotoDeviceCache {
        path: &'a Path,
        deadline: Instant,
    },
    ServicesReady {
        names: &'a [&'a [u8]],
        deadline: Instant,
    },
    DaemonSlice(Instant),
    SavePreferences(Instant),
}

impl Boundary<'_> {
    fn deadline(self) -> Option<Instant> {
        match self {
            Self::Display(deadline)
            | Self::TimedAddress(_, deadline)
            | Self::AddressOrDisplay(_, deadline)
            | Self::DaemonSlice(deadline)
            | Self::SavePreferences(deadline) => Some(deadline),
            Self::ServiceReply { deadline, .. }
            | Self::PhotoDeviceCache { deadline, .. }
            | Self::ServicesReady { deadline, .. } => Some(deadline),
            _ => None,
        }
    }

    fn capture(address: u32, deadline: Instant, allow_surfaces: bool) -> Self {
        if allow_surfaces {
            Self::AddressOrDisplay(address, deadline)
        } else {
            Self::TimedAddress(address, deadline)
        }
    }
}

#[derive(Clone)]
pub struct DisplayFrame {
    pub width: u32,
    pub height: u32,
    pub argb: std::sync::Arc<Vec<u32>>,
}

impl DisplayFrame {
    pub(crate) fn new(width: u32, height: u32, argb: Vec<u32>) -> Self {
        Self { width, height, argb: std::sync::Arc::new(argb) }
    }

    pub fn rgb_pixel(&self, x: usize, y: usize) -> [u8; 3] {
        let [_, red, green, blue] = self.argb[y * self.width as usize + x].to_be_bytes();
        [red, green, blue]
    }

    pub fn rgb_bytes(&self) -> Vec<u8> {
        self.argb.iter().flat_map(|pixel| {
            let [_, red, green, blue] = pixel.to_be_bytes();
            [red, green, blue]
        }).collect()
    }

    pub(crate) fn has_color(&self) -> bool {
        self.argb.iter().any(|&pixel| pixel & 0x00ffffff != 0)
    }

    pub(crate) fn read_bgra(
        memory: &Memory,
        address: u32,
        width: u32,
        height: u32,
        stride: u32,
    ) -> Option<Self> {
        Self::read_bgra_pixels(memory, address, width, height, stride, true)
    }

    fn read_bgra_pixels(
        memory: &Memory,
        address: u32,
        width: u32,
        height: u32,
        stride: u32,
        opaque: bool,
    ) -> Option<Self> {
        let row_length = width.checked_mul(4)?;
        if width == 0 || height == 0 || stride < row_length {
            return None;
        }
        let mut argb = vec![0u32; width.checked_mul(height)? as usize];
        {
            // Every byte pattern is valid for u32, and the byte view has exclusive access.
            let bytes = unsafe {
                std::slice::from_raw_parts_mut(argb.as_mut_ptr().cast(), argb.len() * 4)
            };
            if stride == row_length {
                if !memory.read_raw(address, bytes) {
                    return None;
                }
            } else {
                for (y, row) in bytes.chunks_exact_mut(row_length as usize).enumerate() {
                    if !memory.read_raw(address.checked_add((y as u32).checked_mul(stride)?)?, row) {
                        return None;
                    }
                }
            }
        }
        for pixel in &mut argb {
            *pixel = u32::from_le(*pixel) | if opaque { 0xff000000 } else { 0 };
        }
        Some(Self::new(width, height, argb))
    }

    fn with_ui_overlay(mut self, overlay: Option<&Self>) -> Self {
        let Some(overlay) =
            overlay.filter(|frame| frame.width == self.width && frame.height == self.height)
        else {
            return self;
        };
        for (background, &foreground) in std::sync::Arc::make_mut(&mut self.argb)
            .iter_mut()
            .zip(overlay.argb.iter())
        {
            let [alpha, red, green, blue] = foreground.to_be_bytes();
            if alpha == 255 {
                *background = foreground;
            } else if alpha != 0 {
                let [_, old_red, old_green, old_blue] = background.to_be_bytes();
                let blend = |front: u8, back: u8| {
                    front.saturating_add((u16::from(back) * u16::from(255 - alpha) / 255) as u8)
                };
                *background = u32::from_be_bytes([
                    255,
                    blend(red, old_red),
                    blend(green, old_green),
                    blend(blue, old_blue),
                ]);
            }
        }
        self
    }
}

#[cfg(test)]
mod display_tests {
    use super::DisplayFrame;

    #[test]
    fn transparent_ui_pixels_preserve_the_game_display() {
        let game = DisplayFrame::new(3, 1, vec![0xff004080; 3]);
        let keyboard = DisplayFrame::new(3, 1, vec![0, 0xfff0f0f0, 0x80800000]);
        let composed = game.clone().with_ui_overlay(Some(&keyboard));

        assert_eq!(composed.argb.as_slice(), &[0xff004080, 0xfff0f0f0, 0xff801f3f]);
        assert_eq!(game.argb.as_slice(), &[0xff004080; 3]);
    }
}

pub struct Process {
    cpu: Cpu,
    mach: Mach,
    files: Files,
    gles: Gles,
    /// Reported once on the app's first frame: the GL functions it imports that are not translated.
    untranslated_gl: Option<String>,
    gles_overlay: Option<DisplayFrame>,
    openal: Option<OpenAl>,
    #[cfg(any(target_vendor = "apple", target_os = "android"))]
    audio_queues: Option<crate::audio_queue::AudioQueues>,
    #[cfg(any(target_vendor = "apple", target_os = "android"))]
    can_forward_audio_queues: bool,
    #[cfg(any(target_vendor = "apple", target_os = "android"))]
    fmod_output: Option<crate::fmod_output::FmodOutput>,
    #[cfg(any(target_vendor = "apple", target_os = "android"))]
    remote_io: Option<crate::remote_io::RemoteIo>,
    #[cfg(any(target_vendor = "apple", target_os = "android"))]
    can_open_remote_io: bool,
    ui_sounds: crate::ui_sound::UiSounds,
    /// Where AudioServicesCreateSystemSoundID continues to get its URL's path.
    system_sound_stub: Option<u32>,
    audio_session: Option<crate::audio_session::AudioSession>,
    sound_completions: crate::system_sound::Completions,
    sound_enabled: bool,
    /// When each thread whose Mach message waits for room in a full queue first tried to send it.
    blocked_sends: HashMap<u32, Instant>,
    /// The running thread and the instruction count when its time slice began. A slice spans the
    /// runtime's breaks and system calls, so a thread that calls into the runtime often (a game
    /// drawing with GL) still gives the other runnable threads their turn.
    slice: (u32, u64),
    firmware: Option<Firmware>,
    cache: Option<(SharedCache, u32)>,
    scheduler: Scheduler,
    vm: Vm,
    info: ProcessInfo,
    signals: [[u32; 4]; 32],
    window_server_started: bool,
    uikit_observer: Option<UIKitObserver>,
    capturing_uikit_display: bool,
    input: Input,
    touches: Option<Arc<TouchInbox>>,
    workspace_snapshot: Option<WorkspaceSnapshot>,
    springboard_uninstall: Option<SpringBoardUninstall>,
    wallpaper: Option<WallpaperUpdates>,
    workspace_launch: Option<WorkspaceLaunch>,
    workspace_bundle: Option<String>,
    next_workspace_pid: u32,
    photo_session: Option<PhotoSession>,
    calendar_session: Option<CalendarSession>,
    camera: Option<Camera>,
    assetsd_screen_scale: bool,
    pattern_tiles: Option<PatternTiles>,
    guest_pvrtc: bool,
    network_online: bool,
    parked: bool,
    exited: bool,
    /// How long every guest thread has waited for a timer or a message, in host time.
    waited: Duration,
}

struct CalendarSession {
    bridge: Bridge,
    daemon: Option<Box<Process>>,
    next_pump: Instant,
}

struct PhotoSession {
    client: photos::Client,
    daemon: Option<Box<Process>>,
    relay: PhotoRelay,
    next_pump: Instant,
}

struct UIKitObserver {
    address: u32,
    interrupted: Option<State>,
    main_run_loop: u32,
    lifecycle: Lifecycle,
    saving_preferences: Option<State>,
    preferences_dirty: bool,
}

impl Process {
    pub fn load(image: &Image, args: &[&[u8]], environment: &[&[u8]]) -> io::Result<Self> {
        Self::prepare(image, None, args, environment, PID)
    }

    pub fn load_from_firmware(
        firmware: Firmware,
        image: &Image,
        args: &[&[u8]],
        environment: &[&[u8]],
    ) -> io::Result<Self> {
        Self::load_firmware_task(firmware, image, args, environment, PID)
    }

    pub(crate) fn load_firmware_task(
        firmware: Firmware,
        image: &Image,
        args: &[&[u8]],
        environment: &[&[u8]],
        pid: u32,
    ) -> io::Result<Self> {
        Self::prepare(image, Some(firmware), args, environment, pid)
    }

    fn prepare(
        image: &Image,
        firmware: Option<Firmware>,
        args: &[&[u8]],
        environment: &[&[u8]],
        pid: u32,
    ) -> io::Result<Self> {
        if image.file_type != FileType::Executable {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "expected an ARM executable",
            ));
        }
        let header = image.header_address()?;
        let mut cpu = Cpu::new();
        cpu.st.cpacr = 0x00f0_0000; // Enable the guest's VFP and NEON coprocessors.
        cpu.st.fpexc = 0x4000_0000;
        map_image(&mut cpu.mem, image)?;
        let (entry, stack_header) = if let Some(dyld_path) = &image.interpreter {
            let firmware = firmware
                .as_ref()
                .ok_or_else(|| io::Error::other("dynamic executable requires a firmware root"))?;
            let dyld = firmware.executable(Path::new(dyld_path))?;
            if dyld.file_type != FileType::DynamicLinker {
                return Err(io::Error::other("expected an ARM dynamic linker"));
            }
            map_commpage(&mut cpu.mem, firmware.commpage)?;
            map_image(&mut cpu.mem, &dyld)?;
            (dyld.entry, Some(header))
        } else {
            (image.entry, None)
        };
        let entry = entry.ok_or_else(|| io::Error::other("no ARM startup entry"))?;
        // An imported app runs in its own container, however it is started.
        let home = match (&firmware, args.first()) {
            (Some(firmware), Some(program)) => {
                firmware.application_environment(Path::new(OsStr::from_bytes(program)))?
            }
            _ => Vec::new(),
        };
        let environment: Vec<&[u8]> = environment
            .iter()
            .copied()
            .chain(home.iter().map(Vec::as_slice))
            .collect();
        set_stack(&mut cpu, stack_header, args, &environment)?;
        state_reg_write(&mut cpu.st, REG_PC_INTERWORK, u64::from(entry));
        let scheduler = Scheduler::new(cpu.st);
        let mut mach = Mach::new(
            firmware
                .as_ref()
                .is_some_and(|version| version.commpage == 0xffff1000),
        );
        mach.pid = pid;
        let standalone = args
            .windows(2)
            .any(|pair| pair == [b"-RegisterForSystemEvents".as_slice(), b"YES"]);
        let photo_client = firmware
            .as_ref()
            .filter(|firmware| firmware.commpage == 0xffff1000 && firmware.file_mappings().is_some())
            .and_then(|_| photos::client(args[0], image.bytes()));
        let vm = Vm::default();
        #[cfg(any(target_vendor = "apple", target_os = "android"))]
        let mut vm = vm;
        #[cfg(any(target_vendor = "apple", target_os = "android"))]
        let mut fmod_output = None;
        if let Some(firmware) = &firmware {
            let (mut services, prefix) = firmware.bootstrap(args[0]);
            if firmware.commpage == 0xffff1000 {
                mach.share_brightness(firmware.brightness.clone());
                mach.install_wifi(firmware.wifi.clone(), firmware.network_enabled)
                    .ok_or_else(|| io::Error::other("cannot register MobileWiFi"))?;
                if firmware.network_enabled {
                    mach.install_trust()
                        .ok_or_else(|| io::Error::other("cannot register the guest certificate service"))?;
                }
                mach.install_privacy(args[0], image.bytes(), photo_client.is_some())
                    .ok_or_else(|| io::Error::other("cannot register the guest privacy service"))?;
                mach.install_locationd()
                    .ok_or_else(|| io::Error::other("cannot register the location daemon"))?;
                mach.install_accounts()
                    .ok_or_else(|| io::Error::other("cannot register the account store"))?;
                if args[0] == b"/Applications/MobileMail.app/MobileMail" {
                    mach.install_offline_configd().ok_or_else(|| {
                        io::Error::other("cannot register the guest configuration store")
                    })?;
                }
                if matches!(
                    args[0],
                    b"/usr/libexec/lsd"
                        | b"/System/Library/CoreServices/SpringBoard.app/SpringBoard"
                ) {
                    mach.install_mobile_installation(firmware.application_inventory()?)
                        .ok_or_else(|| io::Error::other("cannot register MobileInstallation"))?;
                }
                if args[0] == b"/System/Library/CoreServices/SpringBoard.app/SpringBoard" {
                    mach.install_search(firmware.search_applications())
                        .ok_or_else(|| io::Error::other("cannot register the search daemon"))?;
                    mach.install_launch_services(crate::launch_services::current_store(&firmware))
                        .ok_or_else(|| io::Error::other("cannot register LaunchServices"))?;
                    mach.install_distributed_notifications().ok_or_else(|| {
                        io::Error::other("cannot register the distributed notification server")
                    })?;
                }
            }
            if standalone {
                mach.enable_status_bar();
                services.extend(
                    [
                        b"com.apple.CARenderServer".as_slice(),
                        b"com.apple.UIKit.statusbarserver",
                        b"PurpleSystemEventPort",
                    ]
                    .into_iter()
                    .map(<[u8]>::to_vec),
                );
            }
            mach.declare_services(services, prefix);
            if firmware.commpage == 0xffff1000 {
                if args[0] != b"/System/Library/CoreServices/SpringBoard.app/SpringBoard" {
                    mach.install_springboard_services()
                        .ok_or_else(|| io::Error::other("cannot register the motion requests"))?;
                }
                if args[0] != b"/System/Library/CoreServices/SpringBoard.app/SpringBoard" {
                    mach.install_hid_events()
                        .ok_or_else(|| io::Error::other("cannot register the HID event system"))?;
                }
                mach.install_web_bookmarks()
                    .ok_or_else(|| io::Error::other("cannot register the WebBookmarks service"))?;
                // FMOD's own CoreAudio output plays through the emulated RemoteIO unit. Only where
                // that is missing does FMOD fall back to its silent mixer, read by `fmod_output`.
                #[cfg(any(target_vendor = "apple", target_os = "android"))]
                let remote_io = crate::remote_io::RemoteIo::supports(image);
                #[cfg(not(any(target_vendor = "apple", target_os = "android")))]
                let remote_io = false;
                if !remote_io
                    && !mach.service_is_active(b"com.apple.audio.AudioSession")
                    && crate::system_sound::install_fmod_fallback(&mut cpu.mem, image)
                {
                    #[cfg(any(target_vendor = "apple", target_os = "android"))]
                    {
                        fmod_output = crate::fmod_output::FmodOutput::install(
                            &mut cpu, &mut vm, image, true,
                        );
                    }
                }
            }
        }
        let mut files = Files::for_firmware(firmware.as_ref(), pid);
        if let Some(firmware) = &firmware {
            if firmware.commpage == 0xffff1000
                && (args[0] == b"/System/Library/CoreServices/SpringBoard.app/SpringBoard"
                    || args[0] == checkpoint::EXECUTABLE.as_bytes()
                    || args[0] == crate::mach::ASSETSD.as_bytes()
                    || standalone)
            {
                files
                    .shared
                    .seed(CAPABILITIES, &firmware.board_capabilities()?)
                    .map_err(shared_error)?;
            }
        }
        let assetsd_screen_scale = args[0] == crate::mach::ASSETSD.as_bytes()
            && firmware.as_ref().is_some_and(|firmware| firmware.commpage == 0xffff1000);
        if assetsd_screen_scale {
            photos::install_screen_scale(&mut cpu);
        }
        let calendar_session = firmware
            .as_ref()
            .filter(|firmware| firmware.commpage == 0xffff1000 && calendar::is_client(args[0]))
            .and_then(|_| mach.install_bridged_service(calendar::SERVICE))
            .map(|bridge| CalendarSession {
                bridge,
                daemon: None,
                next_pump: Instant::now(),
            });
        let photo_session = if let Some(client) = photo_client {
            mach.install_photo_proxy()
                .ok_or_else(|| io::Error::other("cannot register the Photos peer service"))?;
            // The Settings root page has no need for assetsd. Start it if a panel
            // such as the wallpaper picker connects to the photo service.
            let daemon = if matches!(client, photos::Client::Settings) {
                None
            } else {
                let trace = std::env::var_os("PQ_TRACE").is_some();
                Some(Box::new(photos::start_photo_daemon_as(
                    firmware.as_ref().unwrap().clone(),
                    pid + 1,
                    trace,
                )?))
            };
            Some(PhotoSession {
                client,
                daemon,
                relay: PhotoRelay::default(),
                next_pump: Instant::now(),
            })
        } else {
            None
        };
        let network_online = firmware.as_ref().is_some_and(Firmware::network_online);
        let workspace = WorkspaceSnapshot::supports(args[0], image.bytes());
        let wallpaper = firmware
            .as_ref()
            .filter(|_| workspace)
            .map(WallpaperUpdates::new);
        let guest_pvrtc = crate::guest_pvrtc::install(&mut cpu, image);
        Ok(Self {
            cpu,
            mach,
            files,
            gles: Gles::default(),
            untranslated_gl: {
                let missing = crate::gles::untranslated_imports(image.imported_symbols());
                (!missing.is_empty()).then(|| format!(
                    "PortQuarry: this app imports OpenGL ES functions that are not translated: {}\n",
                    missing.join(" ")
                ))
            },
            gles_overlay: None,
            openal: None,
            #[cfg(any(target_vendor = "apple", target_os = "android"))]
            audio_queues: None,
            #[cfg(any(target_vendor = "apple", target_os = "android"))]
            can_forward_audio_queues: crate::audio_queue::AudioQueues::supports(image),
            #[cfg(any(target_vendor = "apple", target_os = "android"))]
            fmod_output,
            #[cfg(any(target_vendor = "apple", target_os = "android"))]
            remote_io: None,
            #[cfg(any(target_vendor = "apple", target_os = "android"))]
            can_open_remote_io: crate::remote_io::RemoteIo::supports(image),
            ui_sounds: crate::ui_sound::UiSounds::new(true),
            system_sound_stub: None,
            audio_session: None,
            sound_completions: Default::default(),
            sound_enabled: true,
            blocked_sends: HashMap::new(),
            slice: (0, 0),
            firmware,
            cache: None,
            scheduler,
            vm,
            info: ProcessInfo::new(pid, args[0]),
            signals: [[0, 0, 0, 2]; 32], // Default handler, trampoline, mask, and SA_RESTART.
            window_server_started: false,
            uikit_observer: None,
            capturing_uikit_display: false,
            input: Input::default(),
            touches: None,
            workspace_snapshot: workspace.then(WorkspaceSnapshot::default),
            springboard_uninstall: None,
            wallpaper,
            workspace_launch: None,
            workspace_bundle: None,
            next_workspace_pid: PID + 1,
            photo_session,
            calendar_session,
            camera: None,
            assetsd_screen_scale,
            pattern_tiles: None,
            guest_pvrtc,
            network_online,
            parked: false,
            exited: false,
            waited: Duration::ZERO,
        })
    }

    pub fn seed_shared_memory(&mut self, name: &[u8], bytes: &[u8]) -> io::Result<()> {
        self.files.shared.seed(name, bytes).map_err(shared_error)
    }

    pub fn shared_memory_snapshot(&self, name: &[u8]) -> Option<Vec<u8>> {
        self.files.shared.snapshot(name)
    }

    pub fn queue_touch(&mut self, phase: TouchPhase, x: f32, y: f32) -> bool {
        self.input.touch(phase, x, y, None)
    }

    pub fn queue_touch_with_age(&mut self, phase: TouchPhase, x: f32, y: f32, age: Duration) -> bool {
        self.input.touch(phase, x, y, Instant::now().checked_sub(age))
    }

    /// One of several fingers down at once. `finger` is the host's id for it.
    pub fn queue_finger_touch(&mut self, finger: u32, phase: TouchPhase, x: f32, y: f32) -> bool {
        self.input.finger_touch(finger, phase, x, y, Some(Instant::now()))
    }

    /// Takes the host's touches while running, or none when another guest is in front.
    pub fn listen_for_touches(&mut self, touches: Option<&Arc<TouchInbox>>) {
        self.touches = touches.cloned();
    }

    pub fn receive_touches(&mut self) {
        if let Some(touches) = &self.touches {
            for touch in touches.take() {
                self.input.finger_touch(touch.finger, touch.phase, touch.x, touch.y, Some(touch.time));
            }
            let wanted = crate::touch_inbox::Wanted {
                accelerometer: self.accelerometer_interval(),
                gyro: self.gyro_interval(),
                magnetometer: self.magnetometer_interval(),
                heading: self.heading_interval(),
            };
            let motion = touches.exchange_motion(wanted);
            if let Some(acceleration) = motion.acceleration {
                self.input.set_acceleration(acceleration);
            }
            if let Some(rotation) = motion.rotation {
                self.input.set_rotation(rotation);
            }
            if let Some(field) = motion.magnetic_field {
                self.input.set_magnetic_field(field);
            }
            if let Some(field) = motion.calibrated_field {
                self.input.set_calibrated_field(field);
            }
            self.input.set_orientation(motion.orientation);
            if let Some(battery) = motion.battery {
                self.mach.set_battery(battery, &mut self.cpu.mem, &mut self.vm);
            }
        }
    }

    /// The host's battery, for the status bar and for SpringBoard.
    pub fn set_battery(&mut self, battery: crate::battery::HostBattery) {
        self.mach.set_battery(battery, &mut self.cpu.mem, &mut self.vm);
    }

    /// The accelerometer's reading in g along the guest screen: x to the right, y to the top
    /// and z out of the screen, so a phone upright in portrait reads (0, -1, 0).
    pub fn set_acceleration(&mut self, acceleration: [f32; 3]) {
        self.input.set_acceleration(acceleration);
    }

    /// The device's orientation as a UIDeviceOrientation, 1 to 6.
    pub fn set_orientation(&mut self, orientation: u32) {
        self.input.set_orientation(orientation);
    }

    /// The gyroscope's reading in radians a second about the guest screen's axes.
    pub fn set_rotation(&mut self, rotation: [f32; 3]) {
        self.input.set_rotation(rotation);
    }

    /// How often the guest wants accelerometer readings, through UIAccelerometer or Core
    /// Motion, if at all.
    pub fn accelerometer_interval(&self) -> Option<Duration> {
        let uikit = self.mach.accelerometer_interval();
        let motion = self.mach.hid_interval(crate::mach::Sensor::Accelerometer);
        // Headings use the accelerometer to know which way is down.
        uikit.into_iter().chain(motion).chain(self.mach.heading_interval()).min()
    }

    /// How often the guest wants gyroscope readings, if at all.
    pub fn gyro_interval(&self) -> Option<Duration> {
        self.mach.hid_interval(crate::mach::Sensor::Gyro)
    }

    /// The magnetometer's reading in microtesla along the guest screen's axes.
    pub fn set_magnetic_field(&mut self, field: [f32; 3]) {
        self.input.set_magnetic_field(field);
    }

    /// How often the guest wants magnetometer readings, for Core Motion or for headings from
    /// Core Location, if at all.
    pub fn magnetometer_interval(&self) -> Option<Duration> {
        let motion = self.mach.hid_interval(crate::mach::Sensor::Compass);
        motion.into_iter().chain(self.mach.heading_interval()).min()
    }

    /// The magnetometer's reading with the device's own magnetism taken out, for headings from
    /// Core Location. Without it, headings use the raw reading.
    pub fn set_calibrated_magnetic_field(&mut self, field: [f32; 3]) {
        self.input.set_calibrated_field(field);
    }

    /// How often the guest wants headings from Core Location, if at all.
    pub fn heading_interval(&self) -> Option<Duration> {
        self.mach.heading_interval()
    }

    pub fn cancel_touch(&mut self) {
        self.input.cancel();
    }

    pub fn wants_camera(&self) -> bool {
        self.camera.is_some()
    }

    /// Stages one 480 × 640 BGRA frame for the guest Camera preview.
    pub fn offer_camera_frame(&mut self, pixels: &[u8]) -> bool {
        self.camera.as_mut().is_some_and(|camera| camera.offer_frame(pixels))
    }

    pub fn clear_camera_frame(&mut self) {
        if let Some(camera) = &mut self.camera {
            camera.clear_frame();
        }
    }

    pub fn queue_open_url(&mut self, url: &str) -> io::Result<()> {
        if !self
            .firmware
            .as_ref()
            .is_some_and(|firmware| firmware.commpage == 0xffff1000 && firmware.network_enabled)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "opening a URL requires iOS 6 and guest network access",
            ));
        }
        if !self.input.open_url(url) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected an absolute ASCII HTTP or HTTPS URL",
            ));
        }
        Ok(())
    }

    #[cfg(target_os = "android")]
    pub fn press_single_workspace_home(&mut self, frame: Option<DisplayFrame>) {
        let arm = frame.is_some()
            && self.input.home_button_released()
            && self.mach.workspace_application_active();
        self.press_home_button(frame);
        if arm {
            if let Some(snapshot) = &mut self.workspace_snapshot {
                snapshot.arm_single_home();
            }
        }
    }

    #[cfg(target_os = "android")]
    fn clear_single_workspace_home(&mut self) {
        if let Some(snapshot) = &mut self.workspace_snapshot {
            snapshot.clear_single_home();
        }
    }

    #[cfg(target_os = "android")]
    pub fn coalescing_workspace_home(&self) -> bool {
        self.workspace_snapshot.as_ref().is_some_and(WorkspaceSnapshot::coalescing_single_home)
    }

    pub fn press_home_button(&mut self, frame: Option<DisplayFrame>) {
        #[cfg(target_os = "android")]
        self.clear_single_workspace_home();
        if let Some(snapshot) = &mut self.workspace_snapshot {
            snapshot.frame = frame;
        }
        self.input.press_home();
    }

    /// Carries the system-wide notifications `app` posted to this process, as notifyd would.
    pub fn hear_system_notifications(&mut self, app: &mut Self) {
        for name in app.mach.take_system_notifications() {
            self.mach.publish_notification(&name);
        }
        self.share_status_clock(app);
    }

    /// Shows SpringBoard's status bar time in the status bar of an app it launched.
    pub fn share_status_clock(&self, app: &mut Self) {
        app.mach.set_status_clock(self.mach.status_clock());
    }

    pub fn workspace_application_active(&self) -> bool {
        self.mach.workspace_application_active()
    }

    pub fn take_application_removal(&mut self) -> Option<PathBuf> {
        self.springboard_uninstall.as_mut()?.take_request()
    }

    pub fn uikit_blocks_interaction(&self) -> bool {
        self.window_server_started && crate::uikit::blocks_interaction(&self.cpu)
    }

    /// Flush the application's CoreFoundation defaults while its main run loop is still alive.
    pub fn save_preferences(&mut self, timeout: Duration) -> io::Result<()> {
        self.service_application(timeout, &mut io::sink(), &mut io::sink())
    }

    pub fn set_application_foreground(
        &mut self, foreground: bool, timeout: Duration,
        stdout: &mut dyn Write, stderr: &mut dyn Write,
    ) -> io::Result<()> {
        if let Some(observer) = &mut self.uikit_observer {
            observer.lifecycle.request(foreground);
            if observer.lifecycle.pending() && self.cpu.breaks.insert(lifecycle::APPLICATION_STATE) {
                self.cpu.mark(lifecycle::APPLICATION_STATE);
            }
        }
        self.service_application(timeout, stdout, stderr)
    }

    fn service_application(
        &mut self, timeout: Duration, stdout: &mut dyn Write, stderr: &mut dyn Write,
    ) -> io::Result<()> {
        if self.uikit_observer.as_ref().is_none_or(|observer| {
            observer.interrupted.is_some()
                || (!observer.lifecycle.pending()
                    && !observer.preferences_dirty && observer.saving_preferences.is_none()
                    && self.input.drained(&self.mach))
        }) {
            return Ok(());
        }
        if let Some(port) = self.uikit_observer.as_ref()
            .and_then(|observer| observer.main_run_loop.checked_add(0x34))
            .and_then(|address| lifecycle::read_word(&self.cpu, address))
        {
            self.mach.wake_run_loop(port);
        }
        let result = self.run_until(
            100_000_000,
            stdout,
            stderr,
            false,
            Boundary::SavePreferences(Instant::now() + timeout),
        );
        match result {
            Err(error) if error.kind() == io::ErrorKind::TimedOut =>
                Err(io::Error::new(io::ErrorKind::TimedOut, "guest lifecycle or save timed out")),
            Err(error) => Err(error),
            Ok(Completion::PreferencesSaved(true) | Completion::Exit(_)) => Ok(()),
            Ok(Completion::PreferencesSaved(false)) => Err(io::Error::other("guest preferences could not be saved")),
            _ => Err(io::Error::other("guest did not finish saving its preferences")),
        }
    }

    fn can_capture_uikit(&self) -> bool {
        // A moving finger always has another event on its way. UIKit has handled the earlier ones
        // when its run loop gets here, so the picture is worth showing.
        (self.input.drained(&self.mach) || self.input.only_moving())
            && (self.info.process_name() != b"Preferences" || !self.uikit_blocks_interaction())
    }

    /// Adds an application while SpringBoard runs, the way installd and lsd do on a device:
    /// the bundle appears under /Applications, installd's lookups include it, and SpringBoard
    /// hears `applicationRegistered` and puts its icon on the Home screen. `managed` names the
    /// imported file and its documents folder when the guest may remove the application.
    /// Returns the bundle identifier.
    pub fn install_application(
        &mut self,
        bundle: &Path,
        managed: Option<(&Path, &Path)>,
    ) -> io::Result<String> {
        let firmware = self
            .firmware
            .as_mut()
            .ok_or_else(|| io::Error::other("installing an application requires firmware"))?;
        let executable = match managed {
            Some((source, documents)) => {
                firmware.mount_managed_application(bundle, source, documents)?
            }
            None => firmware.mount_application(bundle)?,
        };
        firmware.reject_duplicate_mount()?;
        let identifier = firmware
            .mounted_application_identifier(&executable)
            .unwrap_or_default()
            .to_owned();
        self.announce_applications(crate::mach::distnote::APPLICATION_REGISTERED, &identifier)?;
        Ok(identifier)
    }

    /// Removes the application imported from `source` while SpringBoard runs.
    pub fn uninstall_imported_application(&mut self, source: &Path) -> io::Result<bool> {
        let Some(identifier) = self
            .firmware
            .as_ref()
            .and_then(|firmware| firmware.managed_application_identifier(source))
            .map(str::to_owned)
        else {
            return Ok(false);
        };
        self.uninstall_application(&identifier)
    }

    /// Removes an imported application while SpringBoard runs, and takes its icon away.
    pub fn uninstall_application(&mut self, identifier: &str) -> io::Result<bool> {
        let firmware = self
            .firmware
            .as_mut()
            .ok_or_else(|| io::Error::other("removing an application requires firmware"))?;
        if !firmware.unmount_application(identifier) {
            return Ok(false);
        }
        // Its data goes with it, so adding it again starts afresh.
        if let Err(error) = firmware.remove_application_data(identifier) {
            eprintln!("{identifier}: its data could not be removed: {error}");
        }
        self.announce_applications(crate::mach::distnote::APPLICATION_UNREGISTERED, identifier)?;
        Ok(true)
    }

    fn announce_applications(&mut self, notification: &[u8], identifier: &str) -> io::Result<()> {
        // lsd rebuilds the LaunchServices store, which SpringBoard's LSApplicationWorkspace reads
        // again once `com.apple.LaunchServices.database` changes.
        let firmware = self.firmware.take().unwrap();
        let firmware = match crate::launch_services::prepare_launch_services(firmware.clone(), false) {
            Ok(updated) => updated,
            Err(error) => {
                self.firmware = Some(firmware);
                return Err(error);
            }
        };
        self.mach
            .set_launch_services_store(crate::launch_services::current_store(&firmware));
        self.firmware = Some(firmware);
        self.mach.publish_notification(b"com.apple.LaunchServices.database");
        let firmware = self.firmware.as_ref().unwrap();
        crate::icons::prepare(firmware)?;
        self.mach
            .set_installed_applications(firmware.application_inventory()?);
        self.mach
            .set_search_applications(firmware.search_applications());
        let mut info = plist::Dictionary::new();
        info.insert(
            "bundleIDs".to_owned(),
            plist::Value::Array(vec![plist::Value::String(identifier.to_owned())]),
        );
        let mut bytes = Vec::new();
        plist::Value::Dictionary(info)
            .to_writer_binary(&mut bytes)
            .map_err(io::Error::other)?;
        self.mach
            .post_distributed_notification(notification, Some(&bytes));
        Ok(())
    }

    pub fn open_workspace_application(
        &mut self,
        stderr: &mut dyn Write,
    ) -> io::Result<Option<Self>> {
        let Some(launch) = self.mach.workspace_launch_requested() else {
            return Ok(None);
        };
        match self.load_workspace_application(&launch.bundle, None) {
            Ok(mut app) => {
                app.workspace_bundle = Some(launch.bundle.clone());
                app.workspace_launch = Some(launch);
                Ok(Some(app))
            }
            Err(error) => {
                writeln!(stderr, "{}: {error}", launch.bundle)?;
                self.mach
                    .workspace_failed(launch)
                    .map_err(workspace_error)?;
                Ok(None)
            }
        }
    }

    /// Whether SpringBoard waits for an application to open.
    pub fn workspace_launch_pending(&self) -> bool {
        self.mach.workspace_launch_pending()
    }

    /// Brings a suspended application back if SpringBoard has asked for that one.
    pub fn resume_workspace_application(&mut self, app: &mut Self) -> io::Result<bool> {
        let Some(launch) = app.workspace_bundle.as_deref()
            .and_then(|bundle| self.mach.workspace_resume_requested(bundle))
        else {
            return Ok(false);
        };
        #[cfg(target_os = "android")]
        self.clear_single_workspace_home();
        self.mach.workspace_resumed(launch).map_err(workspace_error)?;
        app.set_sound(self.sound_enabled);
        Ok(true)
    }

    /// The suspended application SpringBoard ended since the last call, as it does when one is
    /// closed in the multitasking bar. SpringBoard already heard that it exited.
    pub fn take_workspace_termination(&mut self) -> Option<String> {
        self.mach.workspace_termination()
    }

    /// The bundle SpringBoard opened this application as.
    pub fn workspace_bundle(&self) -> Option<&str> {
        self.workspace_bundle.as_deref()
    }

    /// Whether the application stays in memory after Home, as its property list says.
    pub fn can_be_suspended(&self) -> bool {
        self.workspace_bundle.is_some()
            && self.firmware.as_ref().is_some_and(|firmware| {
                !firmware.exits_on_suspend(Path::new(OsStr::from_bytes(self.info.executable())))
            })
    }

    #[cfg(any(target_os = "ios", target_os = "macos"))]
    pub fn jit_active(&self) -> bool {
        self.cpu.jit_active()
    }

    pub fn is_imported_application(&self) -> bool {
        self.firmware.as_ref().is_some_and(|firmware| {
            firmware.is_imported_application(Path::new(OsStr::from_bytes(self.info.executable())))
        })
    }

    pub fn finish_workspace_launch(&mut self, app: &mut Self, visible: bool) -> io::Result<()> {
        #[cfg(target_os = "android")]
        self.clear_single_workspace_home();
        let Some(launch) = app.workspace_launch.take() else {
            return Ok(());
        };
        if visible {
            self.mach
                .workspace_ready(launch, app.info.pid())
                .map_err(workspace_error)
        } else {
            self.mach.workspace_failed(launch).map_err(workspace_error)
        }
    }

    /// Runs a system app on this session's data volume without replacing SpringBoard.
    pub fn open_system_shortcut(
        &mut self,
        bundle: &str,
        network: bool,
        url: Option<&str>,
    ) -> io::Result<Self> {
        let mut app = self.load_workspace_application(bundle, Some(network))?;
        if let Some(url) = url {
            app.queue_open_url(url)?;
        }
        Ok(app)
    }

    fn load_workspace_application(&mut self, bundle: &str, network: Option<bool>) -> io::Result<Self> {
        let pid = self.next_workspace_pid;
        self.next_workspace_pid = if pid == 32767 { PID + 1 } else { pid + 1 };
        let firmware = self
            .firmware
            .as_ref()
            .ok_or_else(|| io::Error::other("workspace requires firmware"))?;
        let executable = firmware.application_executable(bundle)?;
        let image = firmware.executable(&executable)?;
        let entry = image
            .entry
            .ok_or_else(|| io::Error::other("workspace application has no entry"))?;
        let args: &[&[u8]] = &[
            executable.as_os_str().as_bytes(),
            b"-RegisterForSystemEvents",
            b"YES",
        ];
        let mut firmware = firmware.clone();
        if let Some(network) = network {
            firmware.network_enabled = network;
        }
        let mut app = Self::prepare(&image, Some(firmware), args, &[], pid)?;
        app.set_sound(self.sound_enabled);
        self.share_status_clock(&mut app);
        app.start_ios6_window_server(entry, 120_000_000, &mut io::sink(), &mut io::sink(), false)?;
        Ok(app)
    }

    pub fn close_workspace_application(&mut self) -> io::Result<()> {
        #[cfg(target_os = "android")]
        self.clear_single_workspace_home();
        self.mach.workspace_closed(0).map_err(workspace_error)
    }

    pub fn run(
        &mut self,
        limit: u64,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
        trace: bool,
        stop_at: Option<u32>,
    ) -> io::Result<u8> {
        let boundary = stop_at.map_or(Boundary::Exit, Boundary::Address);
        match self.run_until(limit, stdout, stderr, trace, boundary)? {
            Completion::Address => {
                writeln!(
                    stdout,
                    "reached executable entry {:#010x}",
                    self.cpu.st.r[15]
                )?;
                Ok(0)
            }
            Completion::Exit(status) => Ok(status),
            Completion::Display
            | Completion::ServiceReply(_)
            | Completion::PhotoDeviceCache
            | Completion::ServicesReady
            | Completion::DaemonSlice
            | Completion::PreferencesSaved(_) => {
                unreachable!()
            }
        }
    }

    pub(crate) fn run_to_service_reply(
        &mut self,
        service: &'static [u8],
        message: u32,
        limit: u64,
        timeout: Duration,
        trace: bool,
    ) -> io::Result<Vec<u8>> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| io::Error::other("service timeout exceeds the host clock range"))?;
        let mut stderr = io::stderr().lock();
        match self.run_until(
            limit,
            &mut io::sink(),
            &mut stderr,
            trace,
            Boundary::ServiceReply {
                service,
                message,
                deadline,
            },
        )? {
            Completion::ServiceReply(reply) => Ok(reply),
            _ => Err(io::Error::other("guest stopped before its service replied")),
        }
    }

    pub(crate) fn read_service_memory(&self, address: u32, output: &mut [u8]) -> bool {
        self.cpu.mem.read_raw(address, output)
    }

    pub(crate) fn generate_photo_device_cache(
        &mut self,
        path: &Path,
        trace: bool,
    ) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(35);
        let completion = self.run_until(
            1_500_000_000,
            &mut io::sink(),
            &mut io::stderr(),
            trace,
            Boundary::PhotoDeviceCache { path, deadline },
        )?;
        if matches!(completion, Completion::PhotoDeviceCache) {
            Ok(())
        } else {
            Err(io::Error::other(
                "checkpointd stopped before writing the photo device cache",
            ))
        }
    }

    pub(crate) fn wait_for_services(
        &mut self,
        names: &[&[u8]],
        timeout: Duration,
        trace: bool,
    ) -> io::Result<()> {
        let deadline = Instant::now() + timeout;
        let completion = self.run_until(
            1_500_000_000,
            &mut io::sink(),
            &mut io::stderr(),
            trace,
            Boundary::ServicesReady { names, deadline },
        );
        match completion {
            Ok(Completion::ServicesReady) => Ok(()),
            Ok(_) => Err(io::Error::other(
                "the daemon stopped before registering its Mach services",
            )),
            Err(error) if error.kind() == io::ErrorKind::TimedOut => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the daemon did not register its Mach services before the deadline",
            )),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn into_firmware(mut self) -> Option<Firmware> {
        self.firmware.take()
    }

    pub fn run_to_display_frame(
        &mut self,
        instruction_limit: u64,
        timeout: Duration,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
        trace: bool,
    ) -> io::Result<DisplayFrame> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| io::Error::other("display timeout exceeds the host clock range"))?;
        self.gles.capture();
        self.run_to_composited_frame(instruction_limit, deadline, stdout, stderr, trace)
    }

    /// Stops at the next display frame without starting to read back the guest's OpenGL layers.
    /// An OpenGL layer such as the map in Maps would otherwise replace the controls around it.
    fn run_to_composited_frame(
        &mut self,
        instruction_limit: u64,
        deadline: Instant,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
        trace: bool,
    ) -> io::Result<DisplayFrame> {
        self.mach.capture_display(true);
        match self.run_until(
            instruction_limit,
            stdout,
            stderr,
            trace,
            Boundary::Display(deadline),
        )? {
            Completion::Display => self.take_display_frame(),
            _ => Err(io::Error::other(
                "guest exited before presenting its display",
            )),
        }
    }

    fn take_display_frame(&mut self) -> io::Result<DisplayFrame> {
        if self.gles.latest_frame().is_none() {
            self.gles_overlay = None;
        }
        if let Some(frame) = self.gles.take_frame() {
            return Ok(frame.with_ui_overlay(self.gles_overlay.as_ref()));
        }
        self.mach
            .take_display_frame()
            .ok_or_else(|| io::Error::other("guest display frame disappeared"))
    }

    /// Gives the hidden SpringBoard time to service its workspace without copying its display.
    pub fn advance_workspace(
        &mut self,
        instruction_limit: u64,
        timeout: Duration,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
    ) -> io::Result<()> {
        self.mach.capture_display(false);
        let deadline = Instant::now() + timeout;
        match self.run_until(instruction_limit, stdout, stderr, false, Boundary::DaemonSlice(deadline)) {
            Ok(Completion::DaemonSlice) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::TimedOut => Ok(()),
            Err(error) => Err(error),
            Ok(_) => Err(io::Error::other("SpringBoard exited while an app was open")),
        }
    }

    pub fn run_to_uikit_frame(
        &mut self,
        limit: u64,
        timeout: Duration,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
        trace: bool,
    ) -> io::Result<DisplayFrame> {
        if self.camera.is_some() {
            return self.run_to_application_frame(limit, timeout, stdout, stderr, trace);
        }
        self.capture_windows(limit, timeout, stdout, stderr, trace, false)
    }

    pub fn run_to_application_frame(
        &mut self,
        limit: u64,
        timeout: Duration,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
        trace: bool,
    ) -> io::Result<DisplayFrame> {
        if let Some(notice) = self.untranslated_gl.take() {
            stderr.write_all(notice.as_bytes())?;
        }
        self.mach.capture_display(true);
        self.gles.capture();
        self.capture_windows(limit, timeout, stdout, stderr, trace, true)
    }

    fn capture_windows(
        &mut self,
        limit: u64,
        timeout: Duration,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
        trace: bool,
        allow_surfaces: bool,
    ) -> io::Result<DisplayFrame> {
        use crate::uikit::{ALL_WINDOWS_BITMAP_READY, BITMAP_READY};
        if !self.window_server_started {
            return Err(io::Error::other(
                "UIKit capture requires the verified iOS 6 QuartzCore cache",
            ));
        }
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| io::Error::other("capture timeout exceeds the host clock range"))?;
        let start = self.cpu.executed;
        let Some(stub) =
            self.install_uikit_observer(limit, deadline, stdout, stderr, trace, allow_surfaces)?
        else {
            return self.take_display_frame();
        };
        // UIKit system apps can opt into the same original display-server path as
        // SpringBoard. Keep the observer for lifecycle/preferences callbacks, but
        // suppress its extra bitmap rasterization while waiting for display output.
        if !allow_surfaces && crate::uikit_output::uikit_window_server_enabled() {
            self.capturing_uikit_display = true;
            let result = self.run_to_composited_frame(
                limit.saturating_sub(self.cpu.executed - start), deadline, stdout, stderr, trace,
            );
            self.capturing_uikit_display = false;
            return result;
        }
        let bitmap_ready = if self.capture_all_windows() {
            ALL_WINDOWS_BITMAP_READY
        } else {
            BITMAP_READY
        };
        loop {
            let outcome = self.run_until(
                limit.saturating_sub(self.cpu.executed - start),
                stdout,
                stderr,
                trace,
                Boundary::capture(stub + bitmap_ready, deadline, allow_surfaces),
            )?;
            match outcome {
                Completion::Display => return self.take_display_frame(),
                Completion::Address => (),
                _ => return Err(io::Error::other("guest exited before drawing a frame")),
            }
            self.input.finish_move();
            // The bitmap hook is a Thumb NOP. Resume at the following instruction to close the context.
            self.cpu.st.r[15] += 2;
            if !self.can_capture_uikit() {
                continue;
            }
            let stride = self.cpu.st.r[7];
            if stride != 640 * 4 || self.cpu.st.r[5] == 0 {
                return Err(io::Error::other("UIKit returned an invalid window bitmap"));
            }
            let background = self.gles.latest_frame().filter(|_| allow_surfaces);
            let frame = DisplayFrame::read_bgra_pixels(
                &self.cpu.mem,
                self.cpu.st.r[5],
                640,
                960,
                stride,
                background.is_none(),
            )
            .ok_or_else(|| io::Error::other("UIKit returned an unreadable window bitmap"))?;
            if let Some(background) = background {
                let overlay = frame.argb.iter().any(|pixel| pixel >> 24 != 0).then_some(frame);
                let unchanged = overlay.as_ref().map(|frame| &frame.argb)
                    == self.gles_overlay.as_ref().map(|frame| &frame.argb);
                self.gles_overlay = overlay;
                // The host has shown the latest OpenGL frame with this overlay. Returning it
                // again would cost one of the 60 frames a second the host paces itself to, with
                // the guest stopped meanwhile: a game drawing from CADisplayLink then got every
                // other callback and ran at half speed (#66). Keep running until the game
                // presents again or the UIKit layers change.
                if unchanged {
                    continue;
                }
                return Ok(background.clone().with_ui_overlay(self.gles_overlay.as_ref()));
            }
            if frame.has_color() {
                return Ok(frame);
            }
        }
    }

    fn install_uikit_observer(
        &mut self,
        limit: u64,
        deadline: Instant,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
        trace: bool,
        allow_surfaces: bool,
    ) -> io::Result<Option<u32>> {
        use crate::uikit::{
            observer_code, APPLICATION_MAIN, FIRST_WINDOW, INSTALL_RETURN, MAKE_KEY_AND_VISIBLE,
            OBSERVER_ENTRY,
        };
        let start = self.cpu.executed;
        if self.uikit_observer.is_none() {
            let all_windows = self.capture_all_windows();
            let is_photos = self
                .photo_session
                .as_ref()
                .is_some_and(|session| matches!(session.client, photos::Client::Photos));
            let wait_for_window =
                !all_windows || is_photos || self.info.process_name() == b"Preferences";
            let entry = if !wait_for_window {
                // A nib-based app can show its first window without calling makeKeyAndVisible.
                APPLICATION_MAIN
            } else {
                MAKE_KEY_AND_VISIBLE
            };
            match self.run_until(
                limit,
                stdout,
                stderr,
                trace,
                Boundary::capture(entry, deadline, allow_surfaces),
            )? {
                Completion::Address => (),
                Completion::Display => return Ok(None),
                _ => return Err(io::Error::other("guest exited before starting UIKit")),
            }
            let address = self
                .vm
                .allocate(&mut self.cpu.mem, PAGE_SIZE, 3)
                .map_err(shared_error)?;
            if !self
                .cpu
                .mem
                .write_raw(address, &observer_code(address, all_windows))
                || !self.cpu.mem.protect(address, u64::from(PAGE_SIZE), 5)
            {
                let _ = self.vm.deallocate(&mut self.cpu.mem, address, PAGE_SIZE);
                return Err(io::Error::other("cannot install the UIKit observer code"));
            }
            self.uikit_observer = Some(UIKitObserver {
                address,
                interrupted: Some(self.cpu.st),
                main_run_loop: 0,
                lifecycle: Lifecycle::default(),
                saving_preferences: None,
                preferences_dirty: false,
            });
            let main_run_loop = address + crate::uikit::MAIN_RUN_LOOP;
            self.cpu.breaks.insert(main_run_loop);
            self.cpu.mark(main_run_loop);
            state_reg_write(&mut self.cpu.st, REG_PC_INTERWORK, u64::from(address | 1));
        }
        let observer = self.uikit_observer.as_ref().unwrap();
        let address = observer.address;
        let Some(saved) = observer.interrupted else {
            return Ok(Some(address));
        };
        // A display deadline may expire inside CFRunLoopObserverCreate or its registration.
        // Leave the guest at its current PC and finish the installation in the next slice.
        let outcome = self.run_until(
            limit.saturating_sub(self.cpu.executed - start),
            stdout,
            stderr,
            trace,
            Boundary::TimedAddress(address + INSTALL_RETURN, deadline),
        )?;
        let installed = matches!(outcome, Completion::Address) && self.cpu.st.r[5] != 0;
        self.cpu.st = saved;
        if !installed {
            self.uikit_observer = None;
            self.vm
                .deallocate(&mut self.cpu.mem, address, PAGE_SIZE)
                .map_err(shared_error)?;
            return Err(io::Error::other(
                "UIKit did not install its run-loop observer",
            ));
        }
        self.uikit_observer.as_mut().unwrap().interrupted = None;
        if self.capture_all_windows() {
            let first_window = address + FIRST_WINDOW;
            self.cpu.breaks.insert(first_window);
            self.cpu.mark(first_window);
        }
        if let Some(camera) = &mut self.camera {
            camera.set_observer(&mut self.cpu, address + OBSERVER_ENTRY);
        } else {
            let entry = address + OBSERVER_ENTRY;
            self.cpu.breaks.insert(entry);
            self.cpu.mark(entry);
        }
        for offset in [crate::uikit::PREFERENCES_RETURN, crate::uikit::LIFECYCLE_RETURN] {
            let return_address = address + offset;
            self.cpu.breaks.insert(return_address);
            self.cpu.mark(return_address);
        }
        for write in crate::uikit::PREFERENCES_WRITES {
            self.cpu.breaks.insert(write);
            self.cpu.mark(write);
        }
        Ok(Some(address))
    }

    fn capture_all_windows(&self) -> bool {
        self.info.process_name() != b"SpringBoard"
    }

    pub fn set_sound(&mut self, enabled: bool) {
        self.sound_enabled = enabled;
        self.ui_sounds.set_enabled(enabled);
        if let Some(openal) = &mut self.openal {
            openal.set_enabled(enabled);
        }
        #[cfg(any(target_vendor = "apple", target_os = "android"))]
        if let Some(queues) = &mut self.audio_queues {
            queues.set_enabled(enabled);
        }
        #[cfg(any(target_vendor = "apple", target_os = "android"))]
        if let Some(output) = &mut self.fmod_output {
            output.set_enabled(enabled);
        }
        #[cfg(any(target_vendor = "apple", target_os = "android"))]
        if let Some(remote_io) = &mut self.remote_io {
            remote_io.set_enabled(enabled);
        }
    }

    pub fn start_ios6_openal(
        &mut self,
        entry: u32,
        limit: u64,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
        trace: bool,
    ) -> io::Result<()> {
        let firmware = self
            .firmware
            .as_ref()
            .ok_or_else(|| io::Error::other("OpenAL requires firmware"))?;
        firmware.validate_ios6_window_server_cache()?;
        if !matches!(
            self.run_until(limit, stdout, stderr, trace, Boundary::Address(entry))?,
            Completion::Address
        ) || !matches!(self.cache, Some((_, 0x30000000)))
        {
            return Err(io::Error::other(
                "dyld did not start with the expected iOS 6 OpenAL image",
            ));
        }
        self.install_openal();
        Ok(())
    }

    fn install_openal(&mut self) {
        if self.openal.is_none() {
            self.openal = OpenAl::install(&mut self.cpu, self.sound_enabled);
        }
    }

    pub fn start_ios6_window_server(
        &mut self,
        entry: u32,
        limit: u64,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
        trace: bool,
    ) -> io::Result<()> {
        let firmware = self
            .firmware
            .as_ref()
            .ok_or_else(|| io::Error::other("the window server requires firmware"))?;
        firmware.validate_ios6_window_server_cache()?;
        if let Some(snapshot) = &mut self.workspace_snapshot {
            snapshot.install(&mut self.cpu, &mut self.vm)?;
            // Also with no imported app yet: one can be added while SpringBoard runs.
            self.springboard_uninstall = Some(SpringBoardUninstall::install(&mut self.cpu, &mut self.vm)?);
        }
        self.mach.declare_service(WINDOW_SERVER.to_vec());
        self.mach.declare_service(b"PurpleSystemAppPort".to_vec());
        self.mach
            .reserve_service_port(b"PurpleWorkspacePort")
            .ok_or_else(|| io::Error::other("cannot allocate a workspace port"))?;
        self.mach
            .install_backboard_hid()
            .ok_or_else(|| io::Error::other("cannot allocate a HID port"))?;
        if self.info.process_name() == b"SpringBoard" {
            self.mach
                .install_backboard_display()
                .ok_or_else(|| io::Error::other("cannot allocate a display service port"))?;
            self.mach
                .install_workspace()
                .ok_or_else(|| io::Error::other("cannot allocate a workspace service port"))?;
        }
        let start = self.cpu.executed;
        if !matches!(
            self.run_until(limit, stdout, stderr, trace, Boundary::Address(entry))?,
            Completion::Address
        ) {
            return Err(io::Error::other(
                "guest exited before starting the window server",
            ));
        }
        if !matches!(self.cache, Some((_, 0x30000000))) {
            return Err(io::Error::other(
                "dyld did not map the iOS 6 window server at its expected address",
            ));
        }
        let optimize_notes = cfg!(any(target_os = "android", feature = "bitmap-accel"))
            && self.info.process_name() == b"MobileNotes";
        crate::uikit::install_compositor_routines(&mut self.cpu, optimize_notes);
        pqcpu::native::install_guest_libc(&mut self.cpu);
        if crate::guest_inflate::recognized(&self.cpu.mem) {
            let address = crate::guest_inflate::ENTRY;
            self.cpu.breaks.insert(address);
            self.cpu.mark(address);
        }
        self.pattern_tiles = Some(PatternTiles::install(&mut self.cpu, &mut self.vm)?);
        self.system_sound_stub = crate::system_sound::install(&mut self.cpu, &mut self.vm);
        if !self.mach.service_is_listening(b"com.apple.audio.AudioSession") {
            self.audio_session = crate::audio_session::AudioSession::install(&mut self.cpu, &mut self.vm);
        }
        self.install_openal();
        #[cfg(any(target_vendor = "apple", target_os = "android"))]
        if self.can_forward_audio_queues
            && !self.mach.service_is_listening(b"com.apple.audio.AudioQueueServer")
        {
            self.audio_queues = Some(crate::audio_queue::AudioQueues::install(
                &mut self.cpu,
                self.sound_enabled,
            ));
        }
        #[cfg(any(target_vendor = "apple", target_os = "android"))]
        if self.can_open_remote_io && self.remote_io.is_none() {
            self.remote_io = crate::remote_io::RemoteIo::install(&mut self.cpu, &mut self.vm, self.sound_enabled);
        }
        Gles::install(&mut self.cpu);
        if self
            .photo_session
            .as_ref()
            .is_some_and(|session| matches!(session.client, photos::Client::Camera))
        {
            self.camera = Some(Camera::install(&mut self.cpu, &mut self.mach, &mut self.vm)?);
        }
        let address = self
            .vm
            .allocate(&mut self.cpu.mem, PAGE_SIZE, 3)
            .map_err(shared_error)?;
        // Run CARenderServerStart(), CARenderServerRegister(NULL), and [CAWindowServer server]
        // in the firmware. The addresses apply to the cache verified above.
        let instructions = [
            0x4b05u16, 0x4798, 0x2000, 0x4b05, 0x4798, 0x4805, 0x4905, 0x4b06, 0x4798,
        ];
        let mut trampoline: Vec<_> = instructions
            .into_iter()
            .chain([0xbf00; 3])
            .flat_map(u16::to_le_bytes)
            .collect();
        trampoline.extend(
            [
                0x3149d835u32,
                0x3149d841,
                0x397a1520,
                0x35201d04,
                0x351face4,
            ]
            .into_iter()
            .flat_map(u32::to_le_bytes),
        );
        if !self.cpu.mem.write_raw(address, &trampoline)
            || !self.cpu.mem.protect(address, u64::from(PAGE_SIZE), 5)
        {
            return Err(io::Error::other(
                "cannot install the iOS 6 window server entry stub",
            ));
        }
        let saved = self.cpu.st;
        state_reg_write(&mut self.cpu.st, REG_PC_INTERWORK, u64::from(address | 1));
        let end = address + instructions.len() as u32 * 2;
        let remaining = limit - (self.cpu.executed - start);
        if !matches!(
            self.run_until(remaining, stdout, stderr, trace, Boundary::Address(end))?,
            Completion::Address
        ) || self.cpu.st.r[0] == 0
            || !self.mach.service_is_active(WINDOW_SERVER)
        {
            return Err(io::Error::other(
                "iOS 6 QuartzCore did not start its window server",
            ));
        }
        self.cpu.st = saved;
        state_reg_write(&mut self.cpu.st, REG_PC_INTERWORK, u64::from(entry));
        self.vm
            .deallocate(&mut self.cpu.mem, address, PAGE_SIZE)
            .map_err(shared_error)?;
        self.window_server_started = true;
        writeln!(
            stderr,
            "started the original iOS 6 QuartzCore window server"
        )
    }

    fn return_from_break(&mut self, result: u32) {
        self.cpu.st.r[0] = result;
        let link = self.cpu.st.r[14];
        state_reg_write(&mut self.cpu.st, REG_PC_INTERWORK, u64::from(link));
        self.cpu.executed += 1;
    }

    fn run_until(
        &mut self,
        limit: u64,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
        trace: bool,
        boundary: Boundary<'_>,
    ) -> io::Result<Completion> {
        let completion = self.run_until_stop(limit, stdout, stderr, trace, boundary);
        if matches!(completion, Ok(Completion::Exit(_))) {
            self.exited = true;
        }
        completion
    }

    /// The time this process has taken as an iPhone 4 would see it: its instructions at the
    /// speed of that phone's processor, plus the time its threads waited for timers and
    /// messages. Unlike the host's clock, this doesn't grow when the host runs the guest slowly.
    pub fn guest_time(&self) -> Duration {
        Duration::from_secs_f64(self.cpu.executed as f64 / IPHONE_4_INSTRUCTIONS_PER_SECOND) + self.waited
    }

    /// Whether the guest has ended its process, as SpringBoard does to relaunch itself.
    pub fn has_exited(&self) -> bool {
        self.exited
    }

    /// The firmware and data volume this process runs on, with the apps mounted into it.
    pub fn firmware(&self) -> Option<&Firmware> {
        self.firmware.as_ref()
    }

    fn run_until_stop(
        &mut self,
        limit: u64,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
        trace: bool,
        boundary: Boundary<'_>,
    ) -> io::Result<Completion> {
        if let (Some(wallpaper), Some(firmware)) = (&mut self.wallpaper, &self.firmware) {
            if wallpaper.poll(firmware, Instant::now()) {
                self.mach.publish_notification(wallpaper::CHANGED);
            }
        }
        let start = self.cpu.executed;
        let deadline = boundary.deadline();
        let stop_at = match boundary {
            Boundary::Address(entry)
            | Boundary::TimedAddress(entry, _)
            | Boundary::AddressOrDisplay(entry, _) => Some(entry),
            _ => None,
        };
        let mut service_reply = None;
        let mut checkpoint_request = None;
        let mut checkpoint_generating = false;
        loop {
            if matches!(boundary, Boundary::DaemonSlice(end) if Instant::now() >= end) {
                return Ok(Completion::DaemonSlice);
            }
            if let Boundary::ServicesReady { names, .. } = boundary {
                if names
                    .iter()
                    .all(|name| self.mach.service_is_listening(name))
                {
                    return Ok(Completion::ServicesReady);
                }
            }
            if matches!(
                boundary,
                Boundary::Display(_) | Boundary::AddressOrDisplay(_, _)
            ) && (self.gles.has_frame()
                || self.gles.latest_frame().is_none() && self.mach.has_display_frame())
            {
                self.input.finish_move();
                return Ok(Completion::Display);
            }
            if let Boundary::ServiceReply {
                service, message, ..
            } = boundary
            {
                if service_reply.is_none() {
                    service_reply = self
                        .mach
                        .request_guest_service(service, message, &mut self.cpu.mem, &mut self.vm)
                        .map_err(|status| {
                            io::Error::other(format!(
                                "cannot send request to {:?}: {status:#x}",
                                String::from_utf8_lossy(service)
                            ))
                        })?;
                }
                if let Some(reply) =
                    service_reply.and_then(|receiver| self.mach.take_service_reply(receiver))
                {
                    return Ok(Completion::ServiceReply(reply));
                }
            }
            if let Boundary::PhotoDeviceCache { path, .. } = boundary {
                if checkpoint_generating {
                    if checkpoint::cache_ready(path) {
                        return Ok(Completion::PhotoDeviceCache);
                    }
                } else if let Some(request) = checkpoint_request {
                    let command = plist::Value::Dictionary(
                        [("command".to_owned(), plist::Value::Integer(0.into()))]
                            .into_iter()
                            .collect(),
                    );
                    self.mach
                        .send_guest_xpc_plist(request, &command, &mut self.cpu.mem, &mut self.vm)
                        .map_err(|status| {
                            io::Error::other(format!(
                                "checkpointd rejected its cache request: {status:#x}"
                            ))
                        })?;
                    checkpoint_generating = true;
                } else {
                    checkpoint_request = self
                        .mach
                        .connect_guest_xpc(checkpoint::SERVICE, &mut self.cpu.mem, &mut self.vm)
                        .map_err(|status| {
                            io::Error::other(format!("cannot connect to checkpointd: {status:#x}"))
                        })?
                        .map(|(requests, _)| requests);
                }
            }
            check_deadline(deadline)?;
            self.pump_photo_session(deadline, stderr, trace)?;
            self.pump_calendar_session(deadline, stderr, trace)?;
            if self.parked {
                if !self.wait_for_thread(boundary, stderr, trace)? {
                    return Err(io::Error::other("no runnable guest thread"));
                }
            } else {
                self.resume_waiters();
                self.pump_audio_output();
            }
            let remaining = limit - (self.cpu.executed - start);
            let runnable = self.scheduler.has_runnable();
            if self.slice.0 != self.scheduler.current.id {
                self.slice = (self.scheduler.current.id, self.cpu.executed);
            }
            let slice = if runnable && self.scheduler.current.background {
                THREAD_QUANTUM / 2
            } else {
                THREAD_QUANTUM
            };
            let used = self.cpu.executed - self.slice.1;
            // A break the guest is to run through again belongs to this thread.
            if runnable && used >= slice && !self.cpu.skip_break {
                self.resume_waiters();
                self.slice.1 = self.cpu.executed;
                self.switch_thread(Action::Yield, boundary, stderr, trace)?;
                continue;
            }
            let quantum = if runnable {
                remaining.min(slice.saturating_sub(used).max(1))
            } else if deadline.is_some() || self.next_deadline().is_some() {
                remaining.min(THREAD_QUANTUM)
            } else {
                remaining
            };
            let stop = self
                .cpu
                .run(quantum, stop_at.map_or(u32::MAX, |entry| entry & !1));
            // Unopposed execution must not consume a newly contested timeslice.
            if !runnable {
                self.slice.1 = self.cpu.executed;
            }
            if stop == Stop::Until {
                return Ok(Completion::Address);
            }
            if stop == Stop::Break {
                let address = self.cpu.st.r[15];
                if address == lifecycle::APPLICATION_STATE {
                    if let Some(state) = self.uikit_observer.as_ref()
                        .and_then(|observer| observer.lifecycle.application_state(&self.cpu))
                    {
                        self.return_from_break(state);
                    } else {
                        self.cpu.skip_break = true;
                    }
                    continue;
                }
                if crate::uikit::PREFERENCES_WRITES.contains(&address) {
                    if let Some(observer) = &mut self.uikit_observer {
                        observer.preferences_dirty = true;
                    }
                    self.cpu.skip_break = true;
                    continue;
                }
                if self.scheduler.current.id == 1 {
                    if let Some(observer) = &mut self.uikit_observer {
                        if address == observer.address + crate::uikit::MAIN_RUN_LOOP {
                            observer.main_run_loop = self.cpu.st.r[0];
                            self.cpu.breaks.remove(&address);
                            self.cpu.skip_break = true;
                            continue;
                        }
                        if address == observer.address + crate::uikit::LIFECYCLE_RETURN {
                            observer.lifecycle.restore(&mut self.cpu)?;
                            continue;
                        }
                        if address == observer.address + crate::uikit::PREFERENCES_RETURN {
                            let saved = self.cpu.st.r[0] != 0;
                            self.cpu.st = observer.saving_preferences.take().ok_or_else(|| {
                                io::Error::other("unexpected guest preferences return")
                            })?;
                            if matches!(boundary, Boundary::SavePreferences(_))
                                && (!saved || (!observer.lifecycle.pending() && !observer.preferences_dirty))
                            {
                                return Ok(Completion::PreferencesSaved(saved));
                            }
                            if !saved {
                                writeln!(stderr, "Guest preferences could not be saved")?;
                            }
                            continue;
                        }
                        if address == observer.address + crate::uikit::OBSERVER_ENTRY
                            && observer.saving_preferences.is_none()
                            && !observer.lifecycle.calling()
                            && self.input.drained(&self.mach)
                        {
                            if observer.lifecycle.deliver(
                                &mut self.cpu,
                                observer.address + crate::uikit::LIFECYCLE_TRAMPOLINE,
                                observer.address + crate::uikit::LIFECYCLE_RETURN,
                            )? {
                                continue;
                            }
                            if !observer.preferences_dirty
                                && matches!(boundary, Boundary::SavePreferences(_))
                            {
                                return Ok(Completion::PreferencesSaved(true));
                            }
                            if observer.preferences_dirty {
                                // Coalesce writes in the same run-loop turn. At this point
                                // the main thread has returned from handling the input and
                                // is outside the preferences setter.
                                let interrupted = self.cpu.st;
                                crate::uikit::call_save_preferences(
                                    &mut self.cpu,
                                    observer.address + crate::uikit::PREFERENCES_RETURN,
                                )?;
                                observer.saving_preferences = Some(interrupted);
                                observer.preferences_dirty = false;
                                continue;
                            }
                        }
                    }
                }
                if let (Some(uninstall), Some(firmware)) = (&mut self.springboard_uninstall, &self.firmware) {
                    if uninstall.on_break(&mut self.cpu, firmware, self.scheduler.current.id) {
                        continue;
                    }
                }
                if let Some(observer) = self.uikit_observer.as_ref().filter(|observer| {
                    self.capture_all_windows()
                        && address == observer.address + crate::uikit::FIRST_WINDOW
                }) {
                    if self.gles.latest_frame().is_some() {
                        // The backmost window usually holds the GL drawable, whose pixels come
                        // from the host framebuffer; UIKit supplies the windows above it. Every
                        // window stops at WINDOW_LAYER, which leaves out the backmost one while
                        // it holds the drawable.
                        let layer = observer.address + crate::uikit::WINDOW_LAYER;
                        if self.cpu.breaks.insert(layer) {
                            self.cpu.mark(layer);
                        }
                        self.cpu.st.r[7] = 0; // The `movs r7, #0` at FIRST_WINDOW.
                        self.cpu.st.r[15] = observer.address + crate::uikit::NEXT_WINDOW;
                    } else {
                        self.cpu.skip_break = true;
                    }
                    continue;
                }
                if let Some(observer) = self.uikit_observer.as_ref().filter(|observer| {
                    self.capture_all_windows()
                        && address == observer.address + crate::uikit::WINDOW_LAYER
                }) {
                    let window = self.cpu.st.r[0];
                    if self.gles.latest_frame().is_some()
                        && self.cpu.st.r[7] == 0
                        && crate::uikit::window_contains_layer(&self.cpu, window, self.gles.drawable_layer())
                    {
                        // Once a full-screen modal view has replaced the GL view, as Minecraft
                        // PE's settings do, the backmost window is drawn like the others.
                        self.cpu.st.r[15] = observer.address + crate::uikit::ADVANCE_WINDOW;
                    } else if self.gles.latest_frame().is_some() {
                        self.cpu.st.r[1] = self.cpu.st.r[6];
                        self.cpu.st.r[14] = (observer.address + crate::uikit::ADVANCE_WINDOW) | 1;
                        self.cpu.st.r[15] = observer.address + crate::uikit::RENDER_WINDOW;
                    } else {
                        self.cpu.skip_break = true;
                    }
                    continue;
                }
                #[cfg(target_os = "android")]
                if address == crate::workspace_snapshot::HOME_DEFERRED_EVENT {
                    if self.scheduler.current.id == 1
                        && self.input.home_button_released()
                        && self.mach.workspace_application_active()
                    {
                        if let Some(snapshot) = &mut self.workspace_snapshot {
                            snapshot.shorten_home_defer(&mut self.cpu);
                        }
                    }
                    self.cpu.skip_break = true;
                    continue;
                }
                if crate::system_sound::PLAY.contains(&address) {
                    let id = self.cpu.st.r[0];
                    let firmware = self.firmware.as_ref();
                    // A sound that can't play finishes at once.
                    let length = self
                        .ui_sounds
                        .play(id, |path| std::fs::read(firmware?.resolve(Path::new(path)).ok()?).ok())
                        .then(|| self.ui_sounds.length(id))
                        .flatten()
                        .unwrap_or_default();
                    let outcome = match self.system_sound_stub {
                        Some(stub) => {
                            let thread = self.scheduler.current.id;
                            self.sound_completions.played(&mut self.cpu, stub, id, length, thread)?
                        }
                        None => crate::system_sound::Outcome::Return(0),
                    };
                    if let crate::system_sound::Outcome::Return(value) = outcome {
                        self.return_from_break(value);
                    }
                    continue;
                }
                if let Some(stub) = self.system_sound_stub {
                    let thread = self.scheduler.current.id;
                    match self.sound_completions.call(&mut self.cpu, stub, address, thread)? {
                        Some(crate::system_sound::Outcome::Return(value)) => {
                            self.return_from_break(value);
                            continue;
                        }
                        Some(crate::system_sound::Outcome::Running) => continue,
                        None => (),
                    }
                }
                if let Some(session) = &mut self.audio_session {
                    match session.call(&mut self.cpu, address, self.scheduler.current.id)? {
                        Some(crate::audio_session::Outcome::Return(status)) => {
                            self.return_from_break(status);
                            continue;
                        }
                        Some(crate::audio_session::Outcome::Running) => continue,
                        None => (),
                    }
                }
                if address == crate::system_sound::CREATE {
                    let [url, output, ..] = self.cpu.st.r;
                    match self.system_sound_stub {
                        Some(stub) if url != 0 && output != 0 => {
                            state_reg_write(&mut self.cpu.st, REG_PC_INTERWORK, u64::from(stub | 1));
                        }
                        _ => self.return_from_break((-50i32) as u32),
                    }
                    continue;
                }
                if self
                    .system_sound_stub
                    .is_some_and(|stub| address == stub + crate::system_sound::CREATED)
                {
                    let [converted, path, output, ..] = self.cpu.st.r;
                    let firmware = self.firmware.as_ref();
                    let id = (converted != 0)
                        .then(|| crate::system_sound::read_path(&mut self.cpu.mem, path))
                        .flatten()
                        .and_then(|path| std::fs::read(firmware?.resolve(Path::new(OsStr::from_bytes(&path))).ok()?).ok())
                        .and_then(|file| self.ui_sounds.create(&file));
                    if trace {
                        writeln!(stderr, "[guest] AudioServicesCreateSystemSoundID gave {id:?}")?;
                    }
                    let status = if self.cpu.mem.write32(output, id.unwrap_or(0)).is_err() {
                        -50
                    } else if id.is_some() {
                        0
                    } else {
                        crate::ui_sound::UNSPECIFIED_ERROR
                    };
                    self.return_from_break(status as u32);
                    continue;
                }
                if address == crate::system_sound::DISPOSE {
                    let id = self.cpu.st.r[0];
                    self.ui_sounds.dispose(id);
                    self.sound_completions.dispose(id);
                    self.return_from_break(0);
                    continue;
                }
                if address == crate::guest_inflate::ENTRY {
                    if let Some(result) = crate::guest_inflate::prepare(&self.cpu) {
                        result.apply(&mut self.cpu.mem)?;
                        self.return_from_break(self.cpu.st.r[0]);
                    } else {
                        self.cpu.skip_break = true;
                    }
                    continue;
                }
                if self.guest_pvrtc && address == crate::guest_pvrtc::ENTRY {
                    if crate::guest_pvrtc::run(&mut self.cpu).is_some() {
                        self.return_from_break(self.cpu.st.r[0]);
                    } else {
                        self.cpu.skip_break = true;
                    }
                    continue;
                }
                if self.camera.is_none()
                    && self.uikit_observer.as_ref().is_some_and(|observer| {
                        address == observer.address + crate::uikit::OBSERVER_ENTRY
                    })
                {
                    if self.capturing_uikit_display {
                        self.return_from_break(0);
                    } else if self.can_capture_uikit() {
                        self.cpu.skip_break = true;
                    } else {
                        // Let UIKit handle queued events and finish its interaction-blocking
                        // transitions before it rasterizes a host-visible capture.
                        self.return_from_break(0);
                    }
                    continue;
                }
                if let Some(result) = self
                    .openal
                    .as_mut()
                    .and_then(|openal| openal.invoke(&mut self.cpu, self.scheduler.current.port))
                {
                    self.return_from_break(result);
                    continue;
                }
                #[cfg(any(target_vendor = "apple", target_os = "android"))]
                if let Some(queues) = &mut self.audio_queues {
                    if address == queues.worker {
                        if let Some((callback, arguments)) = queues.take_callback() {
                            self.cpu.st.r[..3].copy_from_slice(&arguments);
                            self.cpu.st.r[14] = address | 1;
                            state_reg_write(&mut self.cpu.st, REG_PC_INTERWORK, u64::from(callback));
                        } else {
                            let interval = Duration::from_millis(if queues.has_queues() { 12 } else { 100 });
                            let action = Action::SleepUntil(Instant::now() + interval);
                            if !self.switch_thread(action, boundary, stderr, trace)? {
                                return Err(io::Error::other("no runnable guest thread after audio wait"));
                            }
                        }
                        continue;
                    }
                    if crate::audio_queue::AudioQueues::is_new_output(address)
                        && queues.worker_thread.is_none()
                    {
                        if let Ok(entry) = queues.prepare_worker(&mut self.cpu, &mut self.vm) {
                            queues.worker_thread = self
                                .scheduler
                                .create_thread(
                                    &mut self.cpu,
                                    &mut self.vm,
                                    &mut self.mach,
                                    [entry, 0, 512 * 1024, 0, 0],
                                )
                                .ok()
                                .map(|(_, port)| port);
                        }
                        if queues.worker_thread.is_none() {
                            self.return_from_break((-108i32) as u32);
                            continue;
                        }
                    }
                    if let Some(result) = queues.invoke(&mut self.cpu, &mut self.vm) {
                        if trace {
                            writeln!(
                                stderr,
                                "[guest] AudioQueue at {address:#010x} returned {result:#x}"
                            )?;
                        }
                        self.return_from_break(result);
                        continue;
                    }
                }
                #[cfg(any(target_vendor = "apple", target_os = "android"))]
                if let Some(remote_io) = &mut self.remote_io {
                    if remote_io.needs_worker(&self.cpu, address) {
                        let entry = remote_io.worker_entry();
                        remote_io.worker_thread = self
                            .scheduler
                            .create_thread(&mut self.cpu, &mut self.vm, &mut self.mach, [entry, 0, 512 * 1024, 0, 0])
                            .ok()
                            .map(|(_, port)| port);
                        if remote_io.worker_thread.is_none() {
                            self.return_from_break((-108i32) as u32);
                            continue;
                        }
                    }
                    let host_time = self.mach.monotonic_ticks();
                    if let Some(stop) = remote_io.on_break(&mut self.cpu, &mut self.vm, address, host_time) {
                        use crate::remote_io::Stop;
                        match stop {
                            Stop::Return(result) => {
                                if trace {
                                    writeln!(stderr, "[guest] RemoteIO at {address:#010x} returned {result:#x}")?;
                                }
                                self.return_from_break(result);
                            }
                            Stop::PassThrough => self.cpu.skip_break = true,
                            Stop::Continue => (),
                            Stop::Sleep(until) => {
                                if !self.switch_thread(Action::SleepUntil(until), boundary, stderr, trace)? {
                                    return Err(io::Error::other("no runnable guest thread after RemoteIO wait"));
                                }
                            }
                        }
                        continue;
                    }
                }
                #[cfg(any(target_vendor = "apple", target_os = "android"))]
                if let Some(stop) = self.fmod_output.as_mut()
                    .and_then(|output| output.invoke(&mut self.cpu, address, self.scheduler.current.port))
                {
                    use crate::fmod_output::FmodOutputStop;
                    match stop {
                        FmodOutputStop::PassThrough => self.cpu.skip_break = true,
                        FmodOutputStop::Return(result) => self.return_from_break(result),
                    }
                    continue;
                }
                if self.assetsd_screen_scale && address == photos::SCREEN_SCALE_STORE {
                    photos::store_screen_scale(&mut self.cpu);
                    continue;
                }
                if let Some(tiles) = &mut self.pattern_tiles {
                    if tiles.on_break(&mut self.cpu, self.scheduler.current.id)? {
                        continue;
                    }
                }
                if let Some(camera) = &mut self.camera {
                    if camera.on_break(&mut self.cpu, self.scheduler.current.id)? {
                        continue;
                    }
                }
                if let Some(snapshot) = &mut self.workspace_snapshot {
                    if snapshot.on_break(
                        &mut self.cpu,
                        &mut self.mach,
                        &mut self.vm,
                        self.scheduler.current.id,
                    )? {
                        continue;
                    }
                }
                let arguments = <[u32; 4]>::try_from(&self.cpu.st.r[..4]).unwrap();
                let result = self.gles.invoke(
                    &mut self.cpu,
                    &mut self.vm,
                    self.scheduler.current.id,
                )?;
                if trace {
                    writeln!(
                        stderr,
                        "[guest] OpenGL at {address:#010x} {arguments:x?} returned {result:?}"
                    )?;
                }
                if let Some(result) = result {
                    self.return_from_break(result);
                } else if self.cpu.st.r[15] == address {
                    self.cpu.skip_break = true;
                }
                continue;
            }
            if stop == Stop::Count && quantum < remaining {
                self.resume_waiters();
                self.slice.1 = self.cpu.executed;
                self.switch_thread(Action::Yield, boundary, stderr, trace)?;
                continue;
            }
            if stop != Stop::Svc {
                let pc = self.cpu.st.r[15];
                if trace && stop == Stop::Fault {
                    writeln!(
                        stderr,
                        "[guest] fault thread={} registers={:08x?}",
                        self.scheduler.current.id, self.cpu.st.r
                    )?;
                }
                return Err(match stop {
                    Stop::Count => {
                        io::Error::other(format!("instruction limit reached at {pc:#010x}"))
                    }
                    Stop::Fault => io::Error::other(format!(
                        "guest fault at {pc:#010x}: {:?}",
                        self.cpu.last_fault
                    )),
                    _ => io::Error::other(format!("unexpected CPU stop {stop:?} at {pc:#010x}")),
                });
            }
            self.check_svc()?;
            let registers = self.cpu.st.r;
            if trace {
                let pc = registers[15] - if self.cpu.st.thumb { 2 } else { 4 };
                writeln!(
                    stderr,
                    "[guest] {pc:#010x} svc {} args={:x?}",
                    registers[12] as i32,
                    &registers[..7]
                )?;
                if registers[12] as i32 == -31 && registers[1] & 1 != 0 && registers[2] >= 24 {
                    let mut header = [0; 24];
                    if self.cpu.mem.read_raw(registers[0], &mut header) {
                        writeln!(
                            stderr,
                            "[guest] Mach send id={} remote={:#x} local={:#x} bits={:#x}",
                            word(&header, 20),
                            word(&header, 8),
                            word(&header, 12),
                            word(&header, 0)
                        )?;
                    }
                }
            }
            if registers[12] == 0x80000000 {
                match registers[3] {
                    0 => {
                        let start = u64::from(registers[0]);
                        let length = u64::from(registers[1]);
                        if length != 0 && start + length <= 1 << 32 {
                            self.cpu.mem.invalidate_range(registers[0], length);
                        }
                    }
                    1 => {} // Guest and host memory are already coherent.
                    2 => self.cpu.st.tls_ro = registers[0],
                    operation => {
                        return Err(io::Error::other(format!(
                            "unimplemented ARM platform call {operation}"
                        )))
                    }
                }
                self.cpu.st.r[0] = 0;
                continue;
            }
            let number = registers[12] as i32;
            if number == -3 {
                let nanoseconds = self.mach.monotonic_ticks();
                self.cpu.st.r[0] = nanoseconds as u32;
                self.cpu.st.r[1] = (nanoseconds >> 32) as u32;
                continue;
            }
            if number < 0 {
                let (result, action) = if matches!(number, -60 | -59) {
                    if self.scheduler.has_runnable() {
                        (1, Action::Yield)
                    } else {
                        (0, Action::Continue)
                    }
                } else if number == -61 {
                    match (registers[1], registers[2]) {
                        (2, milliseconds) if milliseconds != 0 => (
                            0,
                            Action::SleepUntil(
                                Instant::now() + Duration::from_millis(u64::from(milliseconds)),
                            ),
                        ),
                        (0..=2, _) => {
                            if self.mach.has_send(registers[0]) {
                                self.scheduler.prefer_thread(registers[0]);
                            }
                            (0, Action::Yield)
                        }
                        _ => (crate::mach::KERN_INVALID_ARGUMENT, Action::Continue),
                    }
                } else if (-39..=-33).contains(&number) {
                    semaphore::mach_call(
                        &mut self.mach,
                        &mut self.scheduler,
                        number,
                        registers[..4].try_into().unwrap(),
                    )
                } else if number == -31 {
                    let running = self.cpu.st;
                    let thread = self.scheduler.current.port;
                    let result = self.mach.message(
                        registers[..6].try_into().unwrap(),
                        &mut self.cpu.mem,
                        &mut self.vm,
                        |port| self.scheduler.thread_state(port, running),
                    );
                    let first_try = match result {
                        MessageResult::SendFull { .. } => {
                            *self.blocked_sends.entry(thread).or_insert_with(Instant::now)
                        }
                        _ => self.blocked_sends.remove(&thread).unwrap_or_else(Instant::now),
                    };
                    match result {
                        MessageResult::Complete(status) => (status, Action::Continue),
                        MessageResult::Pending(wait) => (0, Action::WaitMach(wait)),
                        // Core Animation sends every layer tree commit this way. Failing the
                        // send would drop the commit, and the screen would keep the last state
                        // the render server saw, such as a page halfway through scrolling.
                        MessageResult::SendFull { timeout } => {
                            if first_try.elapsed() >= timeout.unwrap_or(BLOCKED_SEND_LIMIT) {
                                self.blocked_sends.remove(&thread);
                                (crate::mach::SEND_TIMED_OUT, Action::Continue)
                            } else {
                                // Run the call again once the receiver has had a chance to run.
                                self.cpu.st.r[15] -= if self.cpu.st.thumb { 2 } else { 4 };
                                let action = if self.scheduler.has_runnable() {
                                    Action::Yield
                                } else {
                                    Action::SleepUntil(Instant::now() + Duration::from_millis(1))
                                };
                                (registers[0], action)
                            }
                        }
                    }
                } else {
                    let result = self
                        .mach
                        .trap(
                            number,
                            &registers,
                            &mut self.cpu.mem,
                            self.scheduler.current.port,
                            &mut self.vm,
                        )
                        .ok_or_else(|| {
                            io::Error::other(format!(
                                "unimplemented Mach trap {number} at {:#010x}",
                                registers[15]
                            ))
                        })?;
                    (result, Action::Continue)
                };
                self.cpu.st.r[0] = result;
                if trace {
                    writeln!(
                        stderr,
                        "[guest] Mach {number} result={:#x}",
                        self.cpu.st.r[0]
                    )?;
                }
                if action != Action::Continue
                    && !self.switch_thread(action, boundary, stderr, trace)?
                {
                    return Err(io::Error::other("no runnable guest thread after Mach trap"));
                }
                continue;
            }
            let (number, args) = if number == 0 {
                (registers[0], &registers[1..7])
            } else {
                (number as u32, &registers[..7])
            };
            if trace
                && matches!(
                    number,
                    5 | 10 | 33 | 58 | 128 | 136 | 137 | 220 | 338 | 340 | 345 | 398 | 441
                )
            {
                if let Ok(path) = bsd::guest_path(&self.cpu.mem, args[0]) {
                    writeln!(stderr, "[guest] BSD {number} path={}", path.display())?;
                }
            }
            let mut action = Action::Continue;
            let result = match number {
                1 if stop_at.is_some() => {
                    return Err(io::Error::other("guest exited before reaching its entry"))
                }
                1 => return Ok(Completion::Exit(args[0] as u8)),
                2 | 66 => Err(bsd::EPERM), // Guest apps cannot fork or vfork.
                3 | 396 => self
                    .files
                    .read(&mut self.cpu.mem, args[0], args[1], args[2]),
                4 | 121 | 397 | 412 => {
                    self.write_descriptor(args, matches!(number, 121 | 412), stdout, stderr)
                }
                5 | 398 => self.files.open(
                    &self.cpu.mem,
                    self.firmware.as_ref(),
                    args[0],
                    args[1],
                    args[2],
                ),
                6 | 399 => self.files.close(args[0]),
                9 => bsd::link(&self.cpu.mem, self.firmware.as_ref(), args[0], args[1]),
                10 => bsd::unlink(&self.cpu.mem, self.firmware.as_ref(), args[0]),
                12 => bsd::guest_path(&self.cpu.mem, args[0]).and_then(|path| {
                    self.firmware
                        .as_mut()
                        .ok_or(ENOENT)?
                        .change_directory(&path)
                        .map(|()| 0)
                        .map_err(bsd::errno)
                }),
                15 => bsd::chmod(&self.cpu.mem, self.firmware.as_ref(), args[0], args[1]),
                16 => bsd::chown(
                    &self.cpu.mem,
                    self.firmware.as_ref(),
                    args[0],
                    args[1],
                    args[2],
                ),
                20 => Ok(self.info.pid()),
                24 | 25 | 43 | 47 => Ok(bsd::MOBILE_ID),
                26 if args[0] == 31 => Ok(0), // PT_DENY_ATTACH. Guest ptrace cannot attach.
                26 => Err(ENOTSUP),
                28 | 402 => self
                    .files
                    .send_socket_message(&self.cpu.mem, args[..3].try_into().unwrap()),
                29 | 403 => self.files.socket_transfer(
                    &mut self.cpu.mem,
                    args[..6].try_into().unwrap(),
                    true,
                ),
                30 | 404 => self.files.reject_socket_listener(args[0]),
                31 | 32 => self.files.socket_name(
                    &mut self.cpu.mem,
                    args[..3].try_into().unwrap(),
                    number == 31,
                ),
                33 => bsd::access(&self.cpu.mem, self.firmware.as_ref(), args[0], args[1]),
                35 => self.files.fchflags(args[0], args[1]),
                41 => self.files.duplicate(args[0], 0, false),
                42 => self.files.pipe().map(|[read, write]| {
                    self.cpu.st.r[1] = write;
                    read
                }),
                46 => self.sigaction(args[0], args[1], args[2]),
                48 | 329 => self.sigprocmask(args[0], args[1], args[2]),
                54 => self
                    .files
                    .ioctl(&mut self.cpu.mem, args[..3].try_into().unwrap()),
                58 => bsd::readlink(
                    &mut self.cpu.mem,
                    self.firmware.as_ref(),
                    args[0],
                    args[1],
                    args[2],
                ),
                60 => self.files.umask(args[0]),
                65 | 405 => self.vm.sync(&self.cpu.mem, args[0], args[1], args[2]),
                73 => self.vm.deallocate(&mut self.cpu.mem, args[0], args[1]),
                74 => self
                    .vm
                    .protect(&mut self.cpu.mem, args[0], args[1], args[2]),
                75 => {
                    if matches!(args[2], 1 | 5) {
                        Ok(0)
                    } else {
                        Err(EINVAL)
                    }
                }
                89 => Ok(bsd::getdtablesize()),
                92 | 406 => self
                    .files
                    .fcntl(&mut self.cpu.mem, args[0], args[1], args[2]),
                93 | 407 => self
                    .files
                    .select(&mut self.cpu.mem, args[..5].try_into().unwrap())
                    .map(|(count, wait)| {
                        if let Some(wait) = wait {
                            action = Action::WaitSelect(wait);
                        }
                        count
                    }),
                95 => self.files.fsync(args[0]),
                96 => match (args[0], args[1]) {
                    (PRIO_DARWIN_THREAD, 0) => {
                        self.scheduler.current.background = args[2] == PRIO_DARWIN_BG;
                        Ok(0)
                    }
                    (PRIO_DARWIN_THREAD, _) => Err(EINVAL),
                    _ => Err(ENOTSUP),
                },
                97 => self
                    .files
                    .socket(args[0], args[1], args[2], self.network_online),
                98 | 409 => self.files.connect(
                    self.firmware.as_ref(),
                    &self.cpu.mem,
                    args[..3].try_into().unwrap(),
                ),
                100 => match (args[0], args[1]) {
                    (PRIO_DARWIN_THREAD, 0) => Ok(u32::from(self.scheduler.current.background)),
                    (PRIO_DARWIN_THREAD, _) => Err(EINVAL),
                    (PRIO_DARWIN_PROCESS, pid) if matches!(pid, 0) || pid == self.info.pid() => {
                        Ok(0)
                    }
                    (PRIO_DARWIN_PROCESS, _) => Err(3), // ESRCH
                    _ => Err(ENOTSUP),
                },
                104 => self
                    .files
                    .bind(&self.cpu.mem, args[..3].try_into().unwrap()),
                105 | 118 => self.files.socket_option(
                    &mut self.cpu.mem,
                    args[..5].try_into().unwrap(),
                    number == 118,
                ),
                106 => self.files.reject_socket_listener(args[0]),
                116 => self.gettimeofday(args[0], args[1]),
                117 => bsd::getrusage(&mut self.cpu.mem, args[0], args[1]),
                123 => self.files.fchown(args[0], args[1], args[2]),
                124 => self.files.fchmod(args[0], args[1]),
                128 => bsd::rename(&self.cpu.mem, self.firmware.as_ref(), args[0], args[1]),
                131 => self.files.flock(args[0], args[1]).map(|ticket| {
                    if let Some(ticket) = ticket {
                        action = Action::WaitLock(ticket);
                    }
                    0
                }),
                133 | 413 => self.files.socket_transfer(
                    &mut self.cpu.mem,
                    args[..6].try_into().unwrap(),
                    false,
                ),
                134 => self.files.socket_shutdown(args[0], args[1]),
                135 => self
                    .files
                    .socket_pair(&mut self.cpu.mem, args[..4].try_into().unwrap()),
                136 => self
                    .files
                    .mkdir(&self.cpu.mem, self.firmware.as_ref(), args[0], args[1]),
                137 => bsd::rmdir(&self.cpu.mem, self.firmware.as_ref(), args[0]),
                138 => bsd::utimes(&self.cpu.mem, self.firmware.as_ref(), args[0], args[1]),
                139 => self.files.futimes(&self.cpu.mem, args[0], args[1]),
                142 => bsd::gethostuuid(&mut self.cpu.mem, args[0], args[1]),
                153 | 154 | 414 | 415 => self.files.positioned_io(
                    &mut self.cpu.mem,
                    args[..5].try_into().unwrap(),
                    matches!(number, 154 | 415),
                ),
                180 => Ok(0), // The virtual kernel has no kdebug trace buffer enabled.
                194 => bsd::getrlimit(&mut self.cpu.mem, args[0], args[1], STACK_SIZE),
                196 | 344 => self.files.getdirentries(
                    &mut self.cpu.mem,
                    args[..4].try_into().unwrap(),
                    number == 344,
                ),
                197 if matches!(args[3], 0x1001 | 0x1002 | 0x1012 | 0x1802) => {
                    self.vm.map_anonymous(
                        &mut self.cpu.mem,
                        args[0],
                        args[1],
                        args[2],
                        args[3] & 0x10 != 0,
                    )
                }
                197 => match args.try_into() {
                    Ok(args) => self.files.mmap_file(&mut self.cpu.mem, &mut self.vm, args),
                    Err(_) => Err(EINVAL),
                },
                199 => {
                    let offset = u64::from(args[1]) | (u64::from(args[2]) << 32);
                    self.files
                        .seek(args[0], offset as i64, args[3])
                        .map(|position| {
                            self.cpu.st.r[1] = (position >> 32) as u32;
                            position as u32
                        })
                }
                201 => self
                    .files
                    .ftruncate(args[0], u64::from(args[1]) | (u64::from(args[2]) << 32)),
                202 => bsd::sysctl(
                    &mut self.cpu.mem,
                    self.firmware.as_ref(),
                    &self.info,
                    STACK_TOP,
                    args[..6].try_into().unwrap(),
                ),
                220 => bsd::getattrlist(
                    &mut self.cpu.mem,
                    self.firmware.as_ref(),
                    args[..5].try_into().unwrap(),
                ),
                221 => Err(bsd::ENOTSUP), // Virtual volumes do not support setting attribute lists.
                234..=241 => self.files.extended_attribute(
                    &mut self.cpu.mem,
                    self.firmware.as_ref(),
                    number,
                    args[..6].try_into().unwrap(),
                ),
                242 => bsd::guest_path(&self.cpu.mem, args[0])
                    .and_then(|name| {
                        self.firmware
                            .as_ref()
                            .ok_or(ENOENT)?
                            .resolve(&name)
                            .map_err(bsd::errno)
                    })
                    .and(Err(ENOTSUP)), // The virtual volumes do not support HFS control commands.
                283 => self.files.fchmod_extended(args[..5].try_into().unwrap()),
                286 => Err(3), // ESRCH: this thread has no identity override.
                266 => self.files.shm_open(&self.cpu.mem, args[0], args[1]),
                267 => bsd::guest_path(&self.cpu.mem, args[0])
                    .and_then(|name| self.files.shared.unlink(name.as_os_str().as_bytes())),
                268 => bsd::guest_path(&self.cpu.mem, args[0]).and_then(|name| {
                    let (mach, initial) = (&mut self.mach, args[3]);
                    if initial > 32767 {
                        return Err(EINVAL); // SEM_VALUE_MAX
                    }
                    self.files.semaphore_open(
                        name.into_os_string().into_encoded_bytes(),
                        args[1],
                        || mach.new_semaphore(initial),
                    )
                }),
                269 => self.files.semaphore_close(args[0]),
                270 => bsd::guest_path(&self.cpu.mem, args[0])
                    .and_then(|name| self.files.semaphore_unlink(name.as_os_str().as_bytes())),
                271 | 272 | 420 => self
                    .files
                    .semaphore_port(args[0])
                    .and_then(|port| semaphore::posix_wait(&mut self.mach, port, number == 272))
                    .map(|next| {
                        action = next;
                        0
                    }),
                273 => self.files.semaphore_port(args[0]).map(|port| {
                    semaphore::signal(&mut self.mach, &mut self.scheduler, port, None, false);
                    0
                }),
                294 => self.shared_region(args[0])?,
                301 | 302 => self
                    .scheduler
                    .psynch_mutex(number == 301, args[0], args[1], args[2], args[5])
                    .map(|(result, next)| {
                        action = next;
                        result
                    }),
                303..=305 | 312 => match args.try_into() {
                    Ok(args) => self
                        .scheduler
                        .psynch_condition(number, args, &self.cpu.mem, registers[13])
                        .map(|(result, next)| {
                            action = next;
                            result
                        }),
                    Err(_) => Err(EINVAL),
                },
                306..=308 => self
                    .scheduler
                    .psynch_rwlock(number, args[0], args[1], args[2], args[3])
                    .map(|(result, next)| {
                        action = next;
                        result
                    }),
                323 if args[..4] == [1, 10, 4, 3] => self.cpu_resource_policy(args[4], args[5]),
                327 => Ok(0), // Credential changes are not exposed to the guest.
                328 if args[1] == 6 => {
                    if matches!(boundary, Boundary::Exit) {
                        return Ok(Completion::Exit(134));
                    }
                    return Err(io::Error::other("the guest aborted with SIGABRT"));
                }
                331 => Ok(0), // There are no asynchronous signals delivered to guest threads.
                334 | 423 => match args.try_into() {
                    Ok(args) => {
                        semaphore::bsd_call(&mut self.mach, &mut self.scheduler, args).map(|next| {
                            action = next;
                            0
                        })
                    }
                    Err(_) => Err(EINVAL),
                },
                336 => match args.try_into() {
                    Ok(args) => self.info.call(
                        &mut self.cpu.mem,
                        &mut self.scheduler.current,
                        self.files.count(),
                        args,
                    ),
                    Err(_) => Err(EINVAL),
                },
                188 | 190 | 338 | 340..=342 => bsd::stat_path(
                    &mut self.cpu.mem,
                    self.firmware.as_ref(),
                    args[0],
                    args[1],
                    matches!(number, 188 | 338 | 341),
                    number < 338,
                )
                .and_then(|status| match number {
                    341 | 342 => bsd::empty_acl(&mut self.cpu.mem, args[2], args[3]),
                    _ => Ok(status),
                }),
                339 | 343 => self
                    .files
                    .stat64(&mut self.cpu.mem, args[0], args[1])
                    .and_then(|status| match number {
                        343 => bsd::empty_acl(&mut self.cpu.mem, args[2], args[3]),
                        _ => Ok(status),
                    }),
                345 => bsd::statfs64(&mut self.cpu.mem, self.firmware.as_ref(), args[0], args[1]),
                346 => self.files.statfs64(&mut self.cpu.mem, args[0], args[1]),
                347 => bsd::getfsstat64(
                    &mut self.cpu.mem,
                    self.firmware.as_ref(),
                    args[..3].try_into().unwrap(),
                ),
                357 => bsd::get_audit_address(&mut self.cpu.mem, args[0], args[1]),
                // Queue the new thread without preempting the caller's current timeslice.
                360 => self.scheduler.create_thread(
                    &mut self.cpu,
                    &mut self.vm,
                    &mut self.mach,
                    args[..5].try_into().unwrap(),
                ).map(|(pthread, _)| pthread),
                361 => self
                    .terminate_thread(args[..4].try_into().unwrap())
                    .inspect(|_| action = Action::Terminate),
                362 => self.files.kqueue(),
                363 | 369 => {
                    let wide = number == 369;
                    let timeout_index = if wide { 6 } else { 5 };
                    let timeout = args.get(timeout_index).copied().ok_or(EINVAL);
                    timeout
                        .and_then(|timeout| {
                            self.files.kevent(
                                &mut self.cpu.mem,
                                &mut self.mach,
                                args[0],
                                [args[1], args[2], args[3], args[4], timeout],
                                wide,
                            )
                        })
                        .map(|result| match result {
                            events::Outcome::Ready(count) => count,
                            events::Outcome::Wait(wait) => {
                                action = Action::WaitEvents(wait);
                                0
                            }
                        })
                }
                366 => self.scheduler.register(args[0], args[1], args[2]),
                367 => self.scheduler.open_workqueue(),
                368 => self
                    .scheduler
                    .workqueue_operation(args[0], args[1], args[2], args[3])
                    .map(|next| {
                        action = next;
                        0
                    }),
                372 => {
                    self.cpu.st.r[1] = 0;
                    Ok(self.scheduler.current.id)
                }
                381 => self
                    .mach
                    .sandbox_policy(&mut self.cpu.mem, args[..3].try_into().unwrap()),
                410 if self.info.process_name() == b"checkpointd" => {
                    self.scheduler.current.signal_mask = args[0] & !UNMASKABLE_SIGNALS;
                    action = Action::Yield;
                    Err(4) // EINTR. The daemon's Mach worker generates the cache.
                }
                428 => Ok(0),        // The guest has no audit session.
                435 => Err(ENOTSUP), // pid_hibernate requires a system process freezer.
                441 => self.files.guarded_open(
                    &self.cpu.mem,
                    self.firmware.as_ref(),
                    args[..5].try_into().unwrap(),
                ),
                442 => self.files.guarded_close(&self.cpu.mem, args[0], args[1]),
                _ => {
                    let pc = self.cpu.st.r[15];
                    return Err(io::Error::other(format!(
                        "unimplemented BSD syscall {number} at {pc:#010x}"
                    )));
                }
            };
            if action == Action::Continue {
                if let Err(error) = result {
                    if let Some(wait) =
                        self.files
                            .socket_wait(number as u32, args[..6].try_into().unwrap(), error)
                    {
                        action = Action::WaitSocket(wait);
                    }
                }
            }
            self.cpu.st.c = result.is_err();
            self.cpu.st.r[0] = result.unwrap_or_else(|error| error);
            if trace {
                writeln!(
                    stderr,
                    "[guest] BSD {number} result={:#x}, carry={}",
                    self.cpu.st.r[0], self.cpu.st.c
                )?;
            }
            if action != Action::Continue && !self.switch_thread(action, boundary, stderr, trace)? {
                if action == Action::Terminate && !self.scheduler.has_waiters() && stop_at.is_none()
                {
                    return Ok(Completion::Exit(0));
                }
                return Err(io::Error::other("no runnable guest thread"));
            }
        }
    }

    fn switch_thread(
        &mut self,
        action: Action,
        boundary: Boundary<'_>,
        stderr: &mut dyn Write,
        trace: bool,
    ) -> io::Result<bool> {
        if self
            .scheduler
            .switch(action, &mut self.cpu, &mut self.vm, &mut self.mach)
            .map_err(schedule_error)?
        {
            return Ok(true);
        }
        self.parked = true;
        self.wait_for_thread(boundary, stderr, trace)
    }

    fn pump_photo_session(
        &mut self,
        wall_deadline: Option<Instant>,
        stderr: &mut dyn Write,
        trace: bool,
    ) -> io::Result<()> {
        let Some(session) = self.photo_session.as_mut() else {
            return Ok(());
        };
        let has_requests = self.mach.has_photo_requests();
        if session.daemon.is_none() {
            if !has_requests {
                return Ok(());
            }
            session.daemon = Some(Box::new(photos::start_photo_daemon_as(
                self.firmware.as_ref().unwrap().clone(),
                self.info.pid() + 1,
                trace,
            )?));
        }
        let now = Instant::now();
        if now < session.next_pump && !has_requests {
            return Ok(());
        }
        let daemon = session.daemon.as_mut().unwrap();
        let relay_error = |status| {
            io::Error::other(format!(
                "Photos Mach relay failed with status {status:#010x}"
            ))
        };
        session
            .relay
            .exchange(
                &mut self.mach,
                &mut daemon.mach,
                &mut daemon.cpu.mem,
                &mut daemon.vm,
            )
            .map_err(relay_error)?;
        let slice = now + Duration::from_millis(2);
        let deadline = wall_deadline.map_or(slice, |end| end.min(slice));
        match daemon.run_until(
            20_000_000,
            &mut io::sink(),
            stderr,
            trace,
            Boundary::DaemonSlice(deadline),
        ) {
            Ok(Completion::DaemonSlice) => (),
            Err(error) if error.kind() == io::ErrorKind::TimedOut => (),
            Ok(_) => return Err(io::Error::other("assetsd exited while serving Photos")),
            Err(error) => return Err(io::Error::other(format!("assetsd: {error}"))),
        }
        session
            .relay
            .exchange(
                &mut self.mach,
                &mut daemon.mach,
                &mut daemon.cpu.mem,
                &mut daemon.vm,
            )
            .map_err(relay_error)?;
        session.next_pump = Instant::now() + Duration::from_millis(2);
        Ok(())
    }

    fn pump_calendar_session(
        &mut self,
        wall_deadline: Option<Instant>,
        stderr: &mut dyn Write,
        trace: bool,
    ) -> io::Result<()> {
        let Some(session) = self.calendar_session.as_mut() else {
            return Ok(());
        };
        let waiting = session.bridge.client_waiting(&self.mach);
        if session.daemon.is_none() {
            if !waiting {
                return Ok(());
            }
            session.daemon = Some(Box::new(calendar::start_calendar_daemon_as(
                self.firmware.as_ref().unwrap().clone(),
                self.info.pid() + 2,
                trace,
            )?));
        }
        let now = Instant::now();
        if now < session.next_pump && !waiting {
            return Ok(());
        }
        let daemon = session.daemon.as_mut().unwrap();
        let mut exchange = |client: &mut Mach, memory: &mut Memory, vm: &mut Vm, daemon: &mut Process| {
            session.bridge.exchange(
                bridge::Process { mach: client, memory, vm },
                bridge::Process {
                    mach: &mut daemon.mach,
                    memory: &mut daemon.cpu.mem,
                    vm: &mut daemon.vm,
                },
            )
        };
        exchange(&mut self.mach, &mut self.cpu.mem, &mut self.vm, daemon);
        let slice = now + Duration::from_millis(2);
        let deadline = wall_deadline.map_or(slice, |end| end.min(slice));
        match daemon.run_until(
            20_000_000,
            &mut io::sink(),
            stderr,
            trace,
            Boundary::DaemonSlice(deadline),
        ) {
            Ok(Completion::DaemonSlice) => (),
            Err(error) if error.kind() == io::ErrorKind::TimedOut => (),
            Ok(_) => return Err(io::Error::other("calaccessd exited while serving the app")),
            Err(error) => return Err(io::Error::other(format!("calaccessd: {error}"))),
        }
        exchange(&mut self.mach, &mut self.cpu.mem, &mut self.vm, daemon);
        session.next_pump = Instant::now() + Duration::from_millis(2);
        Ok(())
    }

    fn wait_for_thread(
        &mut self,
        boundary: Boundary<'_>,
        stderr: &mut dyn Write,
        trace: bool,
    ) -> io::Result<bool> {
        let wall_deadline = boundary.deadline();
        loop {
            check_deadline(wall_deadline)?;
            self.pump_photo_session(wall_deadline, stderr, trace)?;
            self.pump_calendar_session(wall_deadline, stderr, trace)?;
            self.resume_waiters();
            self.pump_audio_output();
            if self
                .scheduler
                .dispatch(&mut self.cpu, &mut self.vm, &mut self.mach)
                .map_err(schedule_error)?
            {
                self.parked = false;
                return Ok(true);
            }
            // A cooperative daemon must yield its unused time to the caller.
            if matches!(boundary, Boundary::DaemonSlice(_)) {
                return Err(io::Error::from(io::ErrorKind::TimedOut));
            }
            if self.input.finish_move() {
                // The guest handled the last move without a new frame. Send the next one now.
                continue;
            }
            let wake = match (self.next_deadline(), wall_deadline) {
                (Some(guest), Some(wall)) => guest.min(wall),
                (Some(deadline), None) | (None, Some(deadline)) => deadline,
                (None, None) => return Ok(false),
            };
            let started = Instant::now();
            let idle = wake.saturating_duration_since(started);
            match &self.touches {
                Some(touches) => touches.wait(idle),
                None => std::thread::sleep(idle),
            }
            self.waited += started.elapsed();
        }
    }

    fn pump_audio_output(&mut self) {
        // Give the guest's decoder a turn before its host playback queue runs dry.
        #[cfg(target_os = "android")]
        let thread = self.audio_queues.as_mut().and_then(crate::audio_queue::AudioQueues::poll_output)
            .or_else(|| self.fmod_output.as_mut().and_then(crate::fmod_output::FmodOutput::audio_thread_to_schedule));
        #[cfg(not(target_os = "android"))]
        let thread: Option<u32> = None;
        #[cfg(any(target_vendor = "apple", target_os = "android"))]
        let thread = thread.or_else(|| self.remote_io.as_ref().and_then(crate::remote_io::RemoteIo::thread_to_schedule));
        let thread = thread.or_else(|| self.openal.as_mut().and_then(crate::openal::OpenAl::poll_output));
        if let Some(port) = thread {
            if self.parked {
                self.scheduler.prefer_thread(port);
            } else if self.scheduler.current.port != port {
                self.scheduler.yield_to_ready_thread(port, &mut self.cpu);
            }
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.scheduler
            .earliest_deadline()
            .into_iter()
            .chain(self.mach.timer_deadline())
            .chain(self.mach.display_deadline())
            .chain(self.mach.status_bar_deadline())
            .chain(self.mach.wifi_deadline())
            .chain(self.input.deadline())
            .chain(self.mach.hid_deadline())
            .chain(self.mach.heading_deadline())
            .chain(
                self.photo_session
                    .as_ref()
                    .filter(|session| session.daemon.is_some())
                    .map(|session| session.next_pump),
            )
            .chain(
                self.calendar_session
                    .as_ref()
                    .filter(|session| session.daemon.is_some())
                    .map(|session| session.next_pump),
            )
            .min()
    }

    fn resume_waiters(&mut self) {
        let network_online = self.firmware.as_ref().is_some_and(Firmware::network_online);
        if self.network_online && !network_online {
            self.files.disconnect_guest_network();
        }
        self.network_online = network_online;
        self.mach.expire_timers();
        self.mach.refresh_display();
        self.mach.refresh_wifi(&mut self.cpu.mem, &mut self.vm);
        self.mach
            .refresh_status_bar(&mut self.cpu.mem, &mut self.vm);
        self.receive_touches();
        self.input.deliver(&mut self.mach);
        self.scheduler.resume_sleeping();
        self.scheduler
            .resume_mach(&mut self.mach, &mut self.cpu.mem);
        self.scheduler.resume_semaphores(&self.mach);
        self.scheduler.resume_file_locks(&mut self.files);
        self.scheduler.resume_conditions();
        self.scheduler.resume_select(&self.files, &mut self.cpu.mem);
        self.scheduler
            .resume_sockets(&mut self.files, &mut self.cpu.mem);
        self.scheduler
            .resume_events(&mut self.files, &mut self.cpu.mem, &mut self.mach);
    }

    fn terminate_thread(
        &mut self,
        [address, length, port, semaphore]: [u32; 4],
    ) -> Result<u32, u32> {
        if address != 0 && length != 0 {
            self.vm.deallocate(&mut self.cpu.mem, address, length)?;
        }
        if semaphore != 0 {
            semaphore::signal(&mut self.mach, &mut self.scheduler, semaphore, None, false);
        }
        if port != 0 {
            self.mach.release_thread_send(port);
        }
        Ok(0)
    }

    fn cpu_resource_policy(&self, attributes: u32, pid: u32) -> Result<u32, u32> {
        if pid != self.info.pid() {
            return Err(3); // ESRCH. This kernel tracks CPU policy for its own task.
        }
        let mut bytes = [0; 24];
        if attributes == 0
            || !crate::vm::range_allows(
                &self.cpu.mem,
                attributes,
                bytes.len() as u64,
                PROT_R as u32,
            )
            || !self.cpu.mem.read_raw(attributes, &mut bytes)
        {
            return Err(EFAULT);
        }
        if word(&bytes, 0) > 5 {
            return Err(EINVAL);
        }
        Err(ENOTSUP)
    }

    fn gettimeofday(&mut self, timeval: u32, timezone: u32) -> Result<u32, u32> {
        if timezone != 0 && !self.cpu.mem.write_raw(timezone, &[0; 8]) {
            return Err(EFAULT);
        }
        if timeval == 0 {
            return Ok(0);
        }
        let time = semaphore::wall_time();
        self.cpu.st.r[1] = time.subsec_micros();
        Ok(time.as_secs() as u32)
    }

    fn shared_region(&mut self, output: u32) -> io::Result<Result<u32, u32>> {
        let Some(firmware) = &self.firmware else {
            return Ok(Err(ENOENT));
        };
        if self.cache.is_none() {
            let mut cache = firmware.shared_cache()?;
            let base = cache.map(&mut self.cpu.mem)?;
            self.cache = Some((cache, base));
        }
        let (_, base) = self.cache.as_ref().unwrap();
        Ok(
            if self
                .cpu
                .mem
                .write_raw(output, &u64::from(*base).to_le_bytes())
            {
                Ok(0)
            } else {
                Err(EFAULT)
            },
        )
    }

    fn sigaction(&mut self, signal: u32, input: u32, output: u32) -> Result<u32, u32> {
        if !(1..32).contains(&signal) || UNMASKABLE_SIGNALS & (1 << (signal - 1)) != 0 {
            return Err(EINVAL);
        }
        let old = &mut self.signals[signal as usize];
        let new = if input == 0 {
            None
        } else {
            let mut bytes = [0; 16];
            if !self.cpu.mem.read_raw(input, &mut bytes) {
                return Err(EFAULT);
            }
            Some([
                word(&bytes, 0),
                word(&bytes, 4),
                word(&bytes, 8) & !UNMASKABLE_SIGNALS,
                word(&bytes, 12),
            ])
        };
        if output != 0 {
            let mut bytes = [0; 12];
            for (slot, value) in bytes
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip([old[0], old[2], old[3]])
            {
                *slot = value.to_le_bytes();
            }
            if !self.cpu.mem.write_raw(output, &bytes) {
                return Err(EFAULT);
            }
        }
        if let Some(new) = new {
            *old = new;
        }
        Ok(0)
    }

    fn sigprocmask(&mut self, operation: u32, input: u32, output: u32) -> Result<u32, u32> {
        if output != 0
            && !self
                .cpu
                .mem
                .write_raw(output, &self.scheduler.current.signal_mask.to_le_bytes())
        {
            return Err(EFAULT);
        }
        if input != 0 {
            let mut bytes = [0; 4];
            if !self.cpu.mem.read_raw(input, &mut bytes) {
                return Err(EFAULT);
            }
            let mask = u32::from_le_bytes(bytes);
            let saved = &mut self.scheduler.current.signal_mask;
            *saved = match operation {
                1 => *saved | mask,
                2 => *saved & !mask,
                3 => mask,
                _ => return Err(EINVAL),
            } & !UNMASKABLE_SIGNALS;
        }
        Ok(0)
    }

    fn check_svc(&self) -> io::Result<()> {
        let instruction: &[u8] = if self.cpu.st.thumb {
            &[0x80, 0xdf]
        } else {
            &[0x80, 0, 0, 0xef]
        };
        let pc = self.cpu.st.r[15].wrapping_sub(instruction.len() as u32);
        let mut actual = [0; 4];
        let received = &mut actual[..instruction.len()];
        if !self.cpu.mem.read_raw(pc, received) || received != instruction {
            return Err(io::Error::other(format!(
                "unsupported supervisor call at {pc:#010x}"
            )));
        }
        Ok(())
    }

    fn write_descriptor(
        &mut self,
        args: &[u32],
        vectored: bool,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
    ) -> Result<u32, u32> {
        let descriptor = args[0];
        if !matches!(descriptor, 1 | 2) && !self.files.can_write(descriptor) {
            return Err(if self.files.is_shared(descriptor) {
                ENOTSUP
            } else {
                EBADF
            });
        }
        if self.files.is_file_backed(descriptor) {
            return write_file_buffer(&self.cpu.mem, args[1], args[2], vectored,
                |bytes| self.files.write(descriptor, bytes));
        }
        let bytes = write_buffer(&self.cpu.mem, args[1], args[2], vectored)?;
        let written = match descriptor {
            1 => stdout.write(&bytes),
            2 => stderr.write(&bytes),
            _ => return self.files.write(descriptor, &bytes),
        };
        written.map(|written| written as u32).map_err(|_| EIO)
    }
}

// A file-backed write completes the requested transfer without allocating it all at once.
fn write_file_buffer(
    memory: &pqcpu::mem::Memory,
    pointer: u32,
    count: u32,
    vectored: bool,
    mut write: impl FnMut(&[u8]) -> Result<u32, u32>,
) -> Result<u32, u32> {
    let ranges = if vectored {
        if !(1..=1024).contains(&count) {
            return Err(EINVAL);
        }
        let mut vectors = vec![0; count as usize * 8];
        if !memory.read_raw(pointer, &mut vectors) {
            return Err(EFAULT);
        }
        vectors
            .as_chunks::<8>()
            .0
            .iter()
            .map(|v| (word(v, 0), word(v, 4)))
            .collect::<Vec<_>>()
    } else {
        vec![(pointer, count)]
    };
    let requested: u64 = ranges.iter().map(|&(_, n)| u64::from(n)).sum();
    if requested > i32::MAX as u64 {
        return Err(EINVAL);
    }
    let mut written = 0u32;
    let mut buffer = vec![0; requested.min(u64::from(MAX_IO)) as usize];
    for (address, length) in ranges {
        let mut offset = 0u32;
        while offset < length {
            let size = (length - offset).min(MAX_IO) as usize;
            let result = address.checked_add(offset).ok_or(EFAULT).and_then(|at| {
                if !memory.read_raw(at, &mut buffer[..size]) {
                    return Err(EFAULT);
                }
                write(&buffer[..size])
            });
            match result {
                Ok(n) => {
                    written += n;
                    if n < size as u32 {
                        return Ok(written);
                    }
                    offset += n;
                }
                Err(error) => {
                    return if written == 0 {
                        Err(error)
                    } else {
                        Ok(written)
                    }
                }
            }
        }
    }
    Ok(written)
}

fn write_buffer(
    memory: &pqcpu::mem::Memory,
    pointer: u32,
    count: u32,
    vectored: bool,
) -> Result<Vec<u8>, u32> {
    let mut bytes = Vec::new();
    if vectored {
        if !(1..=1024).contains(&count) {
            return Err(EINVAL);
        }
        let mut vectors = vec![0; count as usize * 8];
        if !memory.read_raw(pointer, &mut vectors) {
            return Err(EFAULT);
        }
        for vector in vectors.as_chunks::<8>().0 {
            let start = bytes.len();
            let total = start + word(vector, 4) as usize;
            if total > MAX_IO as usize {
                return Err(EINVAL);
            }
            bytes.resize(total, 0);
            if !memory.read_raw(word(vector, 0), &mut bytes[start..]) {
                return Err(EFAULT);
            }
        }
    } else {
        if count > MAX_IO {
            return Err(EINVAL);
        }
        bytes.resize(count as usize, 0);
        if !memory.read_raw(pointer, &mut bytes) {
            return Err(EFAULT);
        }
    }
    Ok(bytes)
}

fn schedule_error(error: u32) -> io::Error {
    io::Error::other(format!(
        "cannot schedule guest thread: Darwin errno {error}"
    ))
}

fn check_deadline(deadline: Option<Instant>) -> io::Result<()> {
    if deadline.is_some_and(|time| Instant::now() >= time) {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "guest did not present a display frame before the deadline",
        ));
    }
    Ok(())
}

fn shared_error(errno: u32) -> io::Error {
    io::Error::other(format!(
        "guest shared memory failed with Darwin errno {errno}"
    ))
}

fn workspace_error(status: u32) -> io::Error {
    io::Error::other(format!(
        "BackBoard workspace failed with Mach status {status:#010x}"
    ))
}

fn map_image(memory: &mut Memory, image: &Image) -> io::Result<()> {
    for segment in &image.segments {
        if !segment.address.is_multiple_of(PAGE_SIZE) || segment.size > MAX_SEGMENT_SIZE {
            return Err(io::Error::other(format!(
                "unsupported segment layout for {}",
                segment.name
            )));
        }
        let size = u64::from(segment.size.next_multiple_of(PAGE_SIZE));
        if !memory.map(segment.address, size, segment.protection & 7)
            || !memory.write_raw(segment.address, image.segment_bytes(segment))
        {
            return Err(io::Error::other(format!(
                "cannot map segment {} at {:#010x}",
                segment.name, segment.address
            )));
        }
    }
    Ok(())
}

fn map_commpage(memory: &mut Memory, address: u32) -> io::Result<()> {
    if !memory.map(address, u64::from(PAGE_SIZE), PROT_R as u32) {
        return Err(io::Error::other("cannot map guest commpage"));
    }
    if address == 0xffff1000 {
        let cpu_capabilities = (1u32 << 16) | (1 << 15);
        memory.write_raw(address + 0x20, &cpu_capabilities.to_le_bytes());
        memory.write_raw(address + 0x34, &[1, 1, 1]);
    }
    Ok(())
}

fn set_stack(
    cpu: &mut Cpu,
    header: Option<u32>,
    args: &[&[u8]],
    environment: &[&[u8]],
) -> io::Result<()> {
    if args.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "guest argv needs the executable path",
        ));
    }
    if !cpu
        .mem
        .map(STACK_BASE, u64::from(STACK_SIZE), (PROT_R | PROT_W) as u32)
    {
        return Err(io::Error::other("cannot map guest stack"));
    }
    let mut cursor = STACK_TOP;
    let arg_pointers = stack_strings(cpu, &mut cursor, args)?;
    let env_pointers = stack_strings(cpu, &mut cursor, environment)?;
    let mut vector = Vec::new();
    // After envp comes the Darwin apple vector, whose first entry denotes the executable path.
    for word in header
        .into_iter()
        .chain([arg_pointers.len() as u32])
        .chain(arg_pointers.iter().copied())
        .chain([0])
        .chain(env_pointers)
        .chain([0, arg_pointers[0], 0])
    {
        vector.extend(word.to_le_bytes());
    }
    cursor = (cursor - vector.len() as u32) & !15;
    if cursor < STACK_BASE || !cpu.mem.write_raw(cursor, &vector) {
        return Err(io::Error::other(
            "initial vectors do not fit the guest stack",
        ));
    }
    cpu.st.r[13] = cursor;
    Ok(())
}

fn stack_strings(cpu: &mut Cpu, cursor: &mut u32, values: &[&[u8]]) -> io::Result<Vec<u32>> {
    let mut pointers = Vec::new();
    for value in values {
        if value.contains(&0) || value.len() >= (*cursor - STACK_BASE) as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid guest stack string",
            ));
        }
        *cursor -= value.len() as u32 + 1;
        // Fresh stack pages are zero-filled, including the terminator after every string.
        if !cpu.mem.write_raw(*cursor, value) {
            return Err(io::Error::other("cannot write guest stack string"));
        }
        pointers.push(*cursor);
    }
    Ok(pointers)
}

#[cfg(test)]
mod write_buffer_tests {
    use super::*;
    #[test]
    fn oversized_file_write_finishes_with_bounded_copies() {
        let mut memory = pqcpu::mem::Memory::new();
        let data: Vec<u8> = (0..MAX_IO as usize + 32768)
            .map(|i| (i % 251) as u8)
            .collect();
        assert!(memory.map(0x10000, data.len() as u64, 3));
        assert!(memory.write_raw(0x10000, &data));
        let mut output = Vec::new();
        let written = write_file_buffer(&memory, 0x10000, data.len() as u32, false, |chunk| {
            assert!(chunk.len() <= MAX_IO as usize);
            output.extend_from_slice(chunk);
            Ok(chunk.len() as u32)
        })
        .unwrap();
        assert_eq!(written as usize, data.len());
        assert_eq!(output, data);
    }
    #[test]
    fn file_write_preserves_errors_and_partial_counts() {
        let mut memory = pqcpu::mem::Memory::new();
        assert!(memory.map(0x10000, u64::from(MAX_IO) + 4096, 3));
        let count = MAX_IO + 4096;
        assert_eq!(
            write_file_buffer(&memory, 0x10000, count, false, |_| Err(EIO)),
            Err(EIO)
        );
        let mut calls = 0;
        assert_eq!(
            write_file_buffer(&memory, 0x10000, count, false, |bytes| {
                calls += 1;
                if calls == 1 {
                    Ok(bytes.len() as u32)
                } else {
                    Err(EIO)
                }
            }),
            Ok(MAX_IO)
        );
        assert_eq!(calls, 2);
        calls = 0;
        assert_eq!(
            write_file_buffer(&memory, 0x10000, count, false, |_| {
                calls += 1;
                Ok(17)
            }),
            Ok(17)
        );
        assert_eq!(calls, 1);
    }

    #[test]
    fn file_write_reports_guest_memory_faults_after_partial_progress() {
        let mut memory = pqcpu::mem::Memory::new();
        assert!(memory.map(0x10000, u64::from(MAX_IO), 3));
        assert_eq!(
            write_file_buffer(&memory, 0x10000, MAX_IO + 4096, false, |bytes| Ok(
                bytes.len() as u32
            )),
            Ok(MAX_IO)
        );
        assert_eq!(
            write_file_buffer(&memory, 0x10000 + MAX_IO, 4096, false, |_| panic!(
                "unmapped memory must not reach the file"
            )),
            Err(EFAULT)
        );
    }

    #[test]
    fn vectored_file_write_finishes_across_copy_boundaries() {
        let mut memory = pqcpu::mem::Memory::new();
        assert!(memory.map(0x1000, 4096, 3));
        assert!(memory.map(0x10000, u64::from(MAX_IO) + 4096, 3));
        let data: Vec<u8> = (0..MAX_IO as usize + 4096)
            .map(|i| (i % 239) as u8)
            .collect();
        assert!(memory.write_raw(0x10000, &data));
        let vectors: Vec<u8> = [0x10000u32, MAX_IO - 100, 0x10000 + MAX_IO - 100, 4196]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        assert!(memory.write_raw(0x1000, &vectors));
        let mut output = Vec::new();
        assert_eq!(
            write_file_buffer(&memory, 0x1000, 2, true, |chunk| {
                output.extend_from_slice(chunk);
                Ok(chunk.len() as u32)
            }),
            Ok(data.len() as u32)
        );
        assert_eq!(output, data);
    }
}
