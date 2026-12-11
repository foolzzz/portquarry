use portquarry_runtime::{prepare_launch_services, DisplayFrame, Firmware, Process, TouchInbox, TouchPhase};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;

pub use portquarry_runtime::DisplayFrame as ScreenFrame;

const GUEST_BUDGET: u64 = 600_000_000;
const HOME_BUDGET: u64 = 4_000_000_000;
const WORKSPACE_LAUNCH_TRANSITION: Duration = Duration::from_millis(600);
/// An app that hasn't drawn after this much guest time fails to open, a little later than on an
/// iPhone 4, whose watchdog allows 20 seconds. Guest time doesn't depend on how fast the host runs
/// the guest, so a slow phone, or one in Low Power Mode, doesn't end apps that open in time on an
/// iPhone 4. The Android permission dialog and backgrounding, which pause the guest, don't count.
const WORKSPACE_LAUNCH_LIMIT: Duration = Duration::from_secs(25);
/// How much guest time SpringBoard gets to take over from an app after Home before the app is
/// ended. In guest time, so a slow host doesn't end apps that should stay suspended.
const WORKSPACE_HOME_LIMIT: Duration = Duration::from_secs(10);
// These two bound how long the host waits for the guest and stay in host time: the host may be
// about to be suspended itself. A lifecycle change that runs out of time is still delivered the
// next time the guest runs, and dirty preferences are saved again on the next request.
const PREFERENCES_SAVE_TIMEOUT: Duration = Duration::from_millis(300);
const LIFECYCLE_TIMEOUT: Duration = Duration::from_millis(650);
const SPRINGBOARD: &str = "/System/Library/CoreServices/SpringBoard.app/SpringBoard";

pub struct GuestSession {
    process: Process,
    touches: Arc<TouchInbox>,
    foreground: Option<Foreground>,
    // The app used last, stopped where it was until SpringBoard opens it again.
    suspended: Option<Suspended>,
    _bundles: Vec<TempDir>,
    frames: FrameSource,
    home: bool,
    // SpringBoard's guest time by which it must have taken the app's place.
    returning_home: Option<Duration>,
    // SpringBoard can draw the icons before UIKit accepts the next touch.
    settling_home: bool,
    home_frame: Option<DisplayFrame>,
    present_home_frame: bool,
    pending_shortcut: Option<Shortcut>,
}

enum FrameSource {
    UIKit,
    Display,
    Application,
}

struct Foreground {
    process: Process,
    // Opened but not drawn yet.
    starting: bool,
    launch_transition_until: Option<Instant>,
    snapshot: Option<DisplayFrame>,
    shortcut: bool,
    keep_workspace_running: bool,
    failed: bool,
}

struct Suspended {
    process: Process,
    snapshot: Option<DisplayFrame>,
}

struct Shortcut {
    identifier: String,
    network: bool,
    url: Option<String>,
}

impl GuestSession {
    pub fn open(firmware_root: &Path, executable: &Path, data: &Path) -> io::Result<Self> {
        Self::open_executable(firmware_root, executable, data, false)
    }

    pub fn open_executable(
        firmware_root: &Path,
        executable: &Path,
        data: &Path,
        network: bool,
    ) -> io::Result<Self> {
        let firmware = Self::mount_firmware(firmware_root, data, network)?;
        Self::launch(firmware, executable, Vec::new(), FrameSource::UIKit, false)
    }

    pub fn open_home(
        firmware_root: &Path,
        data: &Path,
        scratch: &Path,
        applications: &[PathBuf],
        network: bool,
    ) -> io::Result<Self> {
        Self::open_home_with_documents(firmware_root, data, scratch, applications, network, None)
    }

    pub fn open_home_with_documents(
        firmware_root: &Path,
        data: &Path,
        scratch: &Path,
        applications: &[PathBuf],
        network: bool,
        documents: Option<&Path>,
    ) -> io::Result<Self> {
        let mut firmware = Self::mount_firmware(firmware_root, data, network)?;
        let mut bundles = Vec::new();
        for application in applications {
            match Self::mount_application(&mut firmware, application, scratch, documents) {
                Ok((_, unpacked)) => bundles.extend(unpacked),
                Err(error) => eprintln!("{}: {error}", application.display()),
            }
        }
        // These are all the apps the host has: on data from before app containers they keep
        // the shared home, and apps added from now on get containers.
        firmware.finish_application_adoption()?;
        if let Some(documents) = documents {
            // Apps the host deleted while the Home screen wasn't running leave no data behind.
            match firmware.remove_missing_applications(documents) {
                Ok(removed) => {
                    for identifier in removed {
                        eprintln!("{identifier}: removed the data of the deleted app");
                    }
                }
                Err(error) => eprintln!("removing the data of deleted apps: {error}"),
            }
        }
        Self::launch(
            firmware,
            Path::new(SPRINGBOARD),
            bundles,
            FrameSource::Display,
            false,
        )
    }

    pub fn open_system_app(
        firmware_root: &Path,
        data: &Path,
        identifier: &str,
        network: bool,
        url: Option<&str>,
    ) -> io::Result<Self> {
        let firmware = Self::mount_firmware(firmware_root, data, network)?;
        let executable = firmware.application_executable(identifier)?;
        let mut session =
            Self::launch(firmware, &executable, Vec::new(), FrameSource::UIKit, false)?;
        if let Some(url) = url {
            session.process.queue_open_url(url)?;
        }
        Ok(session)
    }

    pub fn open_application(
        firmware_root: &Path,
        application: &Path,
        scratch: &Path,
        data: &Path,
        network: bool,
        autoplay: bool,
    ) -> io::Result<Self> {
        let mut firmware = Self::mount_firmware(firmware_root, data, network)?;
        let (executable, unpacked) =
            Self::mount_application(&mut firmware, application, scratch, None)?;
        Self::launch_application(firmware, &executable, unpacked, autoplay)
    }

    #[cfg(target_os = "android")]
    pub(crate) fn open_application_file(
        firmware_root: &Path,
        archive: std::fs::File,
        scratch: &Path,
        data: &Path,
        network: bool,
    ) -> io::Result<Self> {
        let mut firmware = Self::mount_firmware(firmware_root, data, network)?;
        let (directory, bundle) = crate::bundle::unpack_file(archive, scratch)?;
        let executable = firmware.mount_application(&bundle)?;
        Self::launch_application(firmware, &executable, Some(directory), false)
    }

    fn launch_application(
        firmware: Firmware,
        executable: &Path,
        unpacked: Option<TempDir>,
        autoplay: bool,
    ) -> io::Result<Self> {
        let frames = if executable.file_name().is_some_and(|name| name == "BuzzBee") {
            FrameSource::Display
        } else {
            FrameSource::Application
        };
        Self::launch(
            firmware,
            executable,
            unpacked.into_iter().collect(),
            frames,
            autoplay,
        )
    }

    fn mount_application(
        firmware: &mut Firmware,
        application: &Path,
        scratch: &Path,
        documents: Option<&Path>,
    ) -> io::Result<(PathBuf, Option<TempDir>)> {
        let (unpacked, bundle) = if application.is_dir() {
            (None, application.to_owned())
        } else {
            let (unpacked, bundle) = crate::bundle::unpack(application, scratch)?;
            (Some(unpacked), bundle)
        };
        let executable = match documents {
            Some(documents) => firmware.mount_managed_application(&bundle, application, documents)?,
            None => firmware.mount_application(&bundle)?,
        };
        Ok((executable, unpacked))
    }

    fn mount_firmware(firmware_root: &Path, data: &Path, network: bool) -> io::Result<Firmware> {
        let mut firmware = Firmware::read(firmware_root)?;
        firmware.mount_user_data(data)?;
        if network {
            firmware.enable_network();
        }
        Ok(firmware)
    }

    fn launch(
        firmware: Firmware,
        executable: &Path,
        bundles: Vec<TempDir>,
        frames: FrameSource,
        autoplay: bool,
    ) -> io::Result<Self> {
        let home = executable == Path::new(SPRINGBOARD);
        let process = Self::start(firmware, executable, autoplay)?;
        Ok(Self {
            process,
            touches: Arc::default(),
            foreground: None,
            suspended: None,
            frames,
            _bundles: bundles,
            home,
            returning_home: None,
            settling_home: false,
            home_frame: None,
            present_home_frame: false,
            pending_shortcut: None,
        })
    }

    fn start(firmware: Firmware, executable: &Path, autoplay: bool) -> io::Result<Process> {
        let home = executable == Path::new(SPRINGBOARD);
        let firmware = if home {
            prepare_launch_services(firmware, false)?
        } else {
            firmware
        };
        let image = firmware.executable(executable)?;
        let entry = image
            .entry
            .ok_or_else(|| io::Error::other("guest executable has no entry point"))?;
        let program = executable.as_os_str().as_encoded_bytes();
        let args: &[&[u8]] = if home {
            &[program]
        } else {
            &[program, b"-RegisterForSystemEvents", b"YES"]
        };
        let environment: &[&[u8]] = if autoplay {
            &[b"BUZZBEE_AUTOPLAY=1"]
        } else {
            &[]
        };
        let mut process = Process::load_from_firmware(firmware, &image, args, environment)?;
        process.start_ios6_window_server(
            entry,
            120_000_000,
            &mut io::sink(),
            &mut io::sink(),
            false,
        )?;
        Ok(process)
    }

    /// SpringBoard ends itself to come back in another language, as launchd would restart it on
    /// a phone. The apps end with it. The new one runs on the same firmware, so it finds the
    /// imported apps that are mounted there.
    fn relaunch_springboard(&mut self) -> io::Result<()> {
        let firmware = self
            .process
            .firmware()
            .cloned()
            .ok_or_else(|| io::Error::other("SpringBoard has no firmware"))?;
        self.foreground = None;
        self.suspended = None;
        self.returning_home = None;
        self.pending_shortcut = None;
        self.home_frame = None;
        self.present_home_frame = false;
        self.settling_home = false;
        self.process = Self::start(firmware, Path::new(SPRINGBOARD), false)?;
        Ok(())
    }

    fn springboard_exited(&self) -> bool {
        self.home && self.process.has_exited()
    }

    pub fn touch(&mut self, phase: TouchPhase, x: f32, y: f32) -> bool {
        self.input_process().queue_touch(phase, x, y)
    }

    /// The host's UI thread posts touches here while the session runs on its own thread.
    pub fn touch_inbox(&self) -> Arc<TouchInbox> {
        Arc::clone(&self.touches)
    }

    /// Only the guest in front takes the host's touches.
    fn route_touches(&mut self) {
        let workspace_in_front = self.returning_home.is_some() || self.foreground.is_none();
        let touches = &self.touches;
        self.process.listen_for_touches(workspace_in_front.then_some(touches));
        if let Some(app) = self.foreground.as_mut() {
            app.process.listen_for_touches((!workspace_in_front).then_some(touches));
        }
    }

    /// Hands over what the host posted before an event that must come after it.
    fn receive_touches(&mut self) {
        self.route_touches();
        self.input_process().receive_touches();
    }

    fn input_process(&mut self) -> &mut Process {
        if self.returning_home.is_none() {
            if let Some(app) = self.foreground.as_mut() {
                return &mut app.process;
            }
        }
        &mut self.process
    }

    pub fn wants_camera(&self) -> bool {
        self.returning_home.is_none()
            && self
                .foreground
                .as_ref()
                .map(|app| &app.process)
                .unwrap_or(&self.process)
                .wants_camera()
    }

    #[cfg(any(target_os = "ios", target_os = "android", target_os = "macos"))]
    pub(crate) fn set_sound(&mut self, enabled: bool) {
        self.process.set_sound(enabled);
        if let Some(app) = &mut self.foreground {
            app.process
                .set_sound(enabled && self.returning_home.is_none());
        }
    }

    pub fn camera_frame(&mut self, pixels: Option<&[u8]>) -> bool {
        let process = self
            .foreground
            .as_mut()
            .map(|app| &mut app.process)
            .unwrap_or(&mut self.process);
        if let Some(pixels) = pixels {
            process.offer_camera_frame(pixels)
        } else {
            process.clear_camera_frame();
            true
        }
    }

    pub fn return_home(&mut self) -> io::Result<bool> {
        if self.springboard_exited() {
            self.relaunch_springboard()?;
            return Ok(true);
        }
        self.receive_touches();
        self.pending_shortcut = None;
        self.leave_foreground()
    }

    pub fn save_preferences(&mut self) {
        let process = self
            .foreground
            .as_mut()
            .map_or(&mut self.process, |app| &mut app.process);
        if let Err(error) = process.save_preferences(PREFERENCES_SAVE_TIMEOUT) {
            Self::log_application_error(&format!("Saving guest preferences: {error}"));
        }
    }

    pub fn set_foreground(&mut self, foreground: bool) {
        self.set_foreground_with_output(foreground, &mut io::sink(), &mut io::sink());
    }

    pub(crate) fn set_foreground_with_output(
        &mut self, foreground: bool, stdout: &mut dyn Write, stderr: &mut dyn Write,
    ) {
        self.receive_touches();
        let process = self.foreground.as_mut()
            .map_or(&mut self.process, |app| &mut app.process);
        if let Err(error) = process.set_application_foreground(foreground, LIFECYCLE_TIMEOUT, stdout, stderr) {
            Self::log_application_error(&format!("Guest lifecycle: {error}"));
        }
    }

    /// The imported app whose delete button was tapped on the Home screen, once.
    pub fn take_application_removal(&mut self) -> Option<PathBuf> {
        self.process.take_application_removal()
    }

    fn leave_foreground(&mut self) -> io::Result<bool> {
        if self.returning_home.is_none() {
            if let Some(app) = self.foreground.as_mut() {
                // The finger may still be down. Its release goes to SpringBoard.
                app.process.cancel_touch();
                self.set_foreground(false);
            }
        }
        let Some(app) = self.foreground.as_mut() else {
            #[cfg(target_os = "android")]
            if self.process.coalescing_workspace_home() {
                return Ok(self.home);
            }
            if self.home {
                self.process.press_home_button(None);
            }
            return Ok(self.home);
        };
        if app.shortcut {
            self.foreground = None;
            self.present_home_frame = true;
            return Ok(true);
        }
        if app.starting {
            self.process
                .finish_workspace_launch(&mut app.process, false)?;
            self.foreground = None;
            return Ok(true);
        }
        if self.returning_home.is_none() {
            app.process.set_sound(false);
            #[cfg(target_os = "android")]
            self.process.press_single_workspace_home(app.snapshot.clone());
            #[cfg(not(target_os = "android"))]
            self.process.press_home_button(app.snapshot.clone());
            self.returning_home = Some(self.process.guest_time() + WORKSPACE_HOME_LIMIT);
            self.settling_home = true;
        }
        Ok(true)
    }

    /// Adds an imported .ipa or .app to the running Home screen without restarting it.
    /// `documents` lets the guest remove it again, as for apps present at startup.
    /// Returns the bundle identifier.
    pub fn install_application(
        &mut self,
        application: &Path,
        scratch: &Path,
        documents: Option<&Path>,
    ) -> io::Result<String> {
        if !self.home {
            return Err(io::Error::other("applications can only be added to the Home screen"));
        }
        let (unpacked, bundle) = if application.is_dir() {
            (None, application.to_owned())
        } else {
            let (unpacked, bundle) = crate::bundle::unpack(application, scratch)?;
            (Some(unpacked), bundle)
        };
        let managed = documents.map(|documents| (application, documents));
        let identifier = self.process.install_application(&bundle, managed)?;
        self._bundles.extend(unpacked);
        Ok(identifier)
    }

    /// Takes an imported application off the running Home screen.
    pub fn uninstall_application(&mut self, identifier: &str) -> io::Result<bool> {
        if !self.home {
            return Ok(false);
        }
        self.process.uninstall_application(identifier)
    }

    /// Takes the application imported from `source` off the running Home screen.
    pub fn uninstall_imported_application(&mut self, source: &Path) -> io::Result<bool> {
        if !self.home {
            return Ok(false);
        }
        self.process.uninstall_imported_application(source)
    }

    pub fn open_shortcut(&mut self, identifier: &str, network: bool, url: Option<&str>) -> io::Result<bool> {
        if !self.home {
            return Ok(false);
        }
        if self.foreground.as_ref().is_some_and(|app| !app.shortcut) {
            self.leave_foreground()?;
        }
        let shortcut = Shortcut { identifier: identifier.to_owned(), network, url: url.map(str::to_owned) };
        if self.returning_home.is_some() {
            self.pending_shortcut = Some(shortcut);
        } else {
            if self.foreground.is_some() {
                self.set_foreground(false);
            }
            let keep_workspace_running = self
                .foreground
                .as_ref()
                .is_some_and(|app| app.keep_workspace_running);
            self.launch_shortcut(shortcut, keep_workspace_running)?;
        }
        Ok(true)
    }

    fn launch_shortcut(&mut self, shortcut: Shortcut, keep_workspace_running: bool) -> io::Result<()> {
        self.suspended = None;
        let process = self.process.open_system_shortcut(&shortcut.identifier, shortcut.network, shortcut.url.as_deref())?;
        self.foreground = Some(Foreground {
            process,
            starting: true,
            launch_transition_until: None,
            snapshot: None,
            shortcut: true,
            keep_workspace_running,
            failed: false,
        });
        self.present_home_frame = false;
        Ok(())
    }

    #[cfg(any(target_os = "ios", target_os = "macos"))]
    pub(crate) fn jit_active(&self) -> bool {
        let visible_app = self.foreground.as_ref().filter(|app| {
            !app.starting && self.returning_home.is_none()
        });
        visible_app.map_or(&self.process, |app| &app.process).jit_active()
    }

    pub fn render(&mut self, timeout: Duration) -> io::Result<Option<ScreenFrame>> {
        self.render_with_output(timeout, &mut io::sink(), &mut io::sink())
    }

    /// Like `render`, with the guest's standard output and error written to the given streams.
    pub fn render_with_output(
        &mut self,
        timeout: Duration,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
    ) -> io::Result<Option<ScreenFrame>> {
        if self.springboard_exited() {
            self.relaunch_springboard()?;
            return Ok(None);
        }
        match self.render_frame(timeout, stdout, stderr) {
            Err(_) if self.springboard_exited() => {
                self.relaunch_springboard()?;
                Ok(None)
            }
            result => result,
        }
    }

    fn render_frame(
        &mut self,
        timeout: Duration,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
    ) -> io::Result<Option<ScreenFrame>> {
        if self.returning_home.is_none() {
            if let Some(shortcut) = self.pending_shortcut.take() {
                if let Err(error) = self.launch_shortcut(shortcut, true) {
                    Self::log_application_error(&error.to_string());
                }
            }
        }
        self.route_touches();
        if std::mem::take(&mut self.present_home_frame) && !self.settling_home {
            if let Some(frame) = &self.home_frame {
                return Ok(Some(frame.clone()));
            }
        }
        let budget = if self.home { HOME_BUDGET } else { GUEST_BUDGET };
        if let Some(deadline) = self.returning_home {
            let capture_transition = self.pending_shortcut.is_none();
            let frame = if capture_transition {
                Self::capture_workspace_frame(&mut self.process, timeout, stdout, stderr)?
            } else {
                self.process.advance_workspace(budget, timeout, stdout, stderr)?;
                None
            };
            if !self.process.workspace_application_active() {
                self.suspend_foreground();
                self.returning_home = None;
                // After the handoff, present the zoom frames. Only the settled desktop is cached.
                return Ok(frame.and_then(|frame| self.present_workspace_frame(frame)));
            } else if self.process.guest_time() >= deadline {
                self.process.close_workspace_application()?;
                self.foreground = None;
                self.returning_home = None;
            }
            // SpringBoard can draw a desktop frame before it handles the Home event.
            return Ok(None);
        }
        if let Some(app) = self.foreground.as_mut() {
            if let Some(deadline) = app.launch_transition_until {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    app.launch_transition_until = None;
                    let snapshot = app.snapshot.clone();
                    // An app that was suspended hears that it is back. For a new one this does nothing.
                    self.set_foreground_with_output(true, stdout, stderr);
                    return Ok(snapshot);
                }
                return Self::capture_workspace_frame(
                    &mut self.process,
                    timeout.min(remaining),
                    stdout,
                    stderr,
                );
            }
        }
        let rendering_app = self.foreground.is_some();
        let rendering_home = self.home && self.foreground.is_none();
        let output = if let Some(app) = self.foreground.as_mut() {
            // SpringBoard's deactivation reply can arrive before its animation has run.
            // Keep advancing that transition behind a shortcut opened during the handoff.
            let workspace_slice = timeout.min(Duration::from_millis(2));
            if app.keep_workspace_running && self.settling_home {
                // Capture the first usable desktop frame even while the shortcut covers it.
                // By the time the user closes the shortcut SpringBoard may be idle.
                match self.process.run_to_display_frame(HOME_BUDGET, workspace_slice, stdout, stderr, false) {
                    Ok(frame) if !self.process.uikit_blocks_interaction() => {
                        self.home_frame = Some(frame);
                        self.settling_home = false;
                    }
                    Ok(_) => (),
                    Err(error) if error.kind() == io::ErrorKind::TimedOut => (),
                    Err(error) => return Err(error),
                }
            } else if app.keep_workspace_running || (!app.shortcut && !app.starting) {
                self.process.advance_workspace(
                    HOME_BUDGET,
                    workspace_slice,
                    stdout,
                    stderr,
                )?;
            }
            let capture = if app.process.is_imported_application() {
                Process::run_to_application_frame
            } else {
                Process::run_to_uikit_frame
            };
            self.process.share_status_clock(&mut app.process);
            let frame = capture(
                &mut app.process,
                GUEST_BUDGET,
                timeout,
                stdout,
                stderr,
                false,
            );
            self.process.hear_system_notifications(&mut app.process);
            match &frame {
                Ok(frame) => {
                    if std::mem::take(&mut app.starting) {
                        self.process
                            .finish_workspace_launch(&mut app.process, true)?;
                        if !app.shortcut {
                            // The launch acknowledgement starts SpringBoard's zoom. Hold the
                            // app's first frame while the original compositor draws it.
                            app.snapshot = Some(frame.clone());
                            app.launch_transition_until =
                                Some(Instant::now() + WORKSPACE_LAUNCH_TRANSITION);
                            return Ok(None);
                        }
                    }
                }
                Err(error)
                    if error.kind() == io::ErrorKind::TimedOut
                        && (!app.starting || app.process.guest_time() < WORKSPACE_LAUNCH_LIMIT) => {}
                Err(error) => {
                    Self::log_application_error(&error.to_string());
                    app.failed = true;
                    self.return_home()?;
                    return Ok(None);
                }
            }
            frame
        } else {
            let capture = match self.frames {
                FrameSource::UIKit => Process::run_to_uikit_frame,
                FrameSource::Display => Process::run_to_display_frame,
                FrameSource::Application => Process::run_to_application_frame,
            };
            capture(&mut self.process, budget, timeout, stdout, stderr, false)
        };
        if let Some(bundle) = self.process.take_workspace_termination() {
            // Closed in the multitasking bar: the next launch starts it afresh.
            if self.suspended.as_ref().is_some_and(|app| app.process.workspace_bundle() == Some(bundle.as_str())) {
                self.suspended = None;
            }
        }
        if self.foreground.is_none() && self.process.workspace_launch_pending() {
            self.resume_suspended()?;
        }
        if self.foreground.is_none() {
            let mut diagnostics = Vec::new();
            self.foreground = self
                .process
                .open_workspace_application(&mut diagnostics)?
                .map(|process| Foreground {
                    process,
                    starting: true,
                    launch_transition_until: None,
                    snapshot: None,
                    shortcut: false,
                    keep_workspace_running: false,
                    failed: false,
                });
            if !diagnostics.is_empty() {
                let message = String::from_utf8_lossy(&diagnostics);
                Self::log_application_error(message.trim_end());
            }
        }
        match output {
            Ok(frame) => {
                if rendering_app {
                    let app = self.foreground.as_mut().unwrap();
                    if !app.shortcut {
                        app.snapshot = Some(frame.clone());
                    }
                } else if rendering_home && self.foreground.is_none() {
                    return Ok(self.present_workspace_frame(frame));
                }
                Ok(Some(frame))
            }
            Err(error) if error.kind() == io::ErrorKind::TimedOut => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn suspend_foreground(&mut self) {
        self.suspended = self.foreground.take()
            .filter(|app| !app.failed && app.process.can_be_suspended())
            .map(|mut app| {
                app.process.listen_for_touches(None);
                Suspended { process: app.process, snapshot: app.snapshot }
            });
    }

    /// SpringBoard opens an app: bring the suspended one back, or make room for another.
    fn resume_suspended(&mut self) -> io::Result<()> {
        let Some(mut app) = self.suspended.take() else {
            return Ok(());
        };
        if self.process.resume_workspace_application(&mut app.process)? {
            self.foreground = Some(Foreground {
                process: app.process,
                starting: false,
                launch_transition_until: Some(Instant::now() + WORKSPACE_LAUNCH_TRANSITION),
                snapshot: app.snapshot,
                shortcut: false,
                keep_workspace_running: false,
                failed: false,
            });
        }
        Ok(())
    }

    /// Ends the suspended app when the host is short of memory. It starts afresh the next time.
    pub fn release_suspended(&mut self) {
        self.suspended = None;
    }

    fn capture_workspace_frame(
        process: &mut Process,
        timeout: Duration,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
    ) -> io::Result<Option<DisplayFrame>> {
        match process.run_to_display_frame(HOME_BUDGET, timeout, stdout, stderr, false) {
            Ok(frame) => Ok(Some(frame)),
            Err(error) if error.kind() == io::ErrorKind::TimedOut => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn present_workspace_frame(&mut self, frame: DisplayFrame) -> Option<DisplayFrame> {
        if self.settling_home && self.process.uikit_blocks_interaction() {
            return Some(frame);
        }
        self.settling_home = false;
        self.home_frame = Some(frame.clone());
        Some(frame)
    }

    fn log_application_error(message: &str) {
        #[cfg(target_os = "android")]
        crate::jni::log_guest_error(message);
        #[cfg(not(target_os = "android"))]
        eprintln!("{message}");
    }
}
