use crate::{install_firmware, install_ipsw, GuestSession, InstallStage};
use portquarry_runtime::Firmware;
use std::cell::RefCell;
use std::ffi::{c_char, c_void, CStr, OsStr};
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr;
use std::slice;
use std::sync::Arc;
use std::time::{Duration, Instant};

type FrameHandler = extern "C" fn(*mut c_void, *const u32, u32, u32, *mut c_void, bool);
type ImportProgress = extern "C" fn(*mut c_void, f64);
type IpswProgress = extern "C" fn(*mut c_void, u32, f64);

#[no_mangle]
extern "C" fn pq_guest_set_uikit_window_server(enabled: bool) {
    portquarry_runtime::set_uikit_window_server(enabled);
}

thread_local! {
    static SESSION: RefCell<Option<GuestSession>> = const { RefCell::new(None) };
    static GUEST_LOG: RefCell<Option<(File, File)>> = const { RefCell::new(None) };
}

#[no_mangle]
unsafe extern "C" fn pq_install_firmware(
    archive: *const c_char,
    destination: *const c_char,
    progress: Option<ImportProgress>,
    context: *mut c_void,
    error: *mut c_char,
    capacity: usize,
) -> bool {
    let result = (|| {
        let archive = path_from_c(archive)?;
        let destination = path_from_c(destination)?;
        let file = File::open(archive)?;
        let size = file.metadata()?.len();
        let mut transferred = 0u64;
        let mut last_update = Instant::now();
        let input = ProgressReader {
            file,
            progress: |read| {
                transferred = transferred.saturating_add(read as u64);
                if size != 0 && last_update.elapsed() >= Duration::from_millis(250) {
                    if let Some(callback) = progress {
                        callback(context, (transferred as f64 / size as f64).min(0.99));
                    }
                    last_update = Instant::now();
                }
            },
        };
        install_firmware(input, &destination)
    })();
    if let Err(reason) = result {
        write_error(error, capacity, reason);
        return false;
    }
    if let Some(callback) = progress {
        callback(context, 1.0);
    }
    true
}

struct ProgressReader<F> {
    file: File,
    progress: F,
}

#[no_mangle]
unsafe extern "C" fn pq_install_ipsw(
    source: *const c_char,
    key: *const c_char,
    destination: *const c_char,
    scratch: *const c_char,
    progress: Option<IpswProgress>,
    context: *mut c_void,
    error: *mut c_char,
    capacity: usize,
) -> i32 {
    let result = (|| {
        if key.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "root file system key is required",
            ));
        }
        let key = CStr::from_ptr(key).to_str().map_err(io::Error::other)?;
        let mut last_update = Instant::now();
        let mut last_stage = None;
        install_ipsw(
            &path_from_c(source)?,
            key,
            &path_from_c(destination)?,
            &path_from_c(scratch)?,
            false,
            |stage: InstallStage, done, total| {
                if last_stage == Some(stage as u32)
                    && last_update.elapsed() < Duration::from_millis(200)
                    && done != total
                {
                    return;
                }
                last_stage = Some(stage as u32);
                last_update = Instant::now();
                if let Some(callback) = progress {
                    callback(context, stage as u32, done as f64 / total.max(1) as f64);
                }
            },
        )
    })();
    if let Err(reason) = result {
        let damaged = reason
            .get_ref()
            .is_some_and(|inner| inner.is::<crate::ipsw::DamagedDownload>());
        write_error(error, capacity, reason);
        return if damaged { -2 } else { -1 };
    }
    0
}

impl<F: FnMut(usize)> Read for ProgressReader<F> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.file.read(buffer)?;
        (self.progress)(read);
        Ok(read)
    }
}

#[no_mangle]
unsafe extern "C" fn pq_guest_migrate_data(
    root: *const c_char,
    data: *const c_char,
    legacy: *const c_char,
    error: *mut c_char,
    capacity: usize,
) -> bool {
    let result = (|| {
        Firmware::read(&path_from_c(root)?)?
            .mount_user_data_with_legacy(&path_from_c(data)?, Some(&path_from_c(legacy)?))
    })();
    if let Err(reason) = result {
        write_error(error, capacity, reason);
        return false;
    }
    true
}

#[no_mangle]
unsafe extern "C" fn pq_guest_open(
    root: *const c_char,
    executable: *const c_char,
    data: *const c_char,
    network: bool,
    error: *mut c_char,
    capacity: usize,
) -> bool {
    let result = (|| {
        GuestSession::open_executable(
            &path_from_c(root)?,
            &path_from_c(executable)?,
            &path_from_c(data)?,
            network,
        )
    })();
    open_session(result, error, capacity)
}

#[no_mangle]
unsafe extern "C" fn pq_guest_open_application(
    root: *const c_char,
    application: *const c_char,
    scratch: *const c_char,
    data: *const c_char,
    network: bool,
    autoplay: bool,
    error: *mut c_char,
    capacity: usize,
) -> bool {
    let guest = (|| {
        GuestSession::open_application(
            &path_from_c(root)?,
            &path_from_c(application)?,
            &path_from_c(scratch)?,
            &path_from_c(data)?,
            network,
            autoplay,
        )
    })();
    open_session(guest, error, capacity)
}

#[no_mangle]
unsafe extern "C" fn pq_guest_open_home(
    root: *const c_char,
    data: *const c_char,
    scratch: *const c_char,
    documents: *const c_char,
    applications: *const u8,
    length: usize,
    network: bool,
    error: *mut c_char,
    capacity: usize,
) -> bool {
    let result = (|| {
        if applications.is_null() || length > 1024 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid guest application list",
            ));
        }
        let paths: Vec<String> = plist::from_bytes(slice::from_raw_parts(applications, length))
            .map_err(io::Error::other)?;
        let paths: Vec<_> = paths.into_iter().map(PathBuf::from).collect();
        GuestSession::open_home_with_documents(
            &path_from_c(root)?,
            &path_from_c(data)?,
            &path_from_c(scratch)?,
            &paths,
            network,
            Some(&path_from_c(documents)?),
        )
    })();
    open_session(result, error, capacity)
}

#[no_mangle]
unsafe extern "C" fn pq_guest_open_system_app(
    root: *const c_char,
    data: *const c_char,
    identifier: *const c_char,
    network: bool,
    url: *const c_char,
    error: *mut c_char,
    capacity: usize,
) -> bool {
    let guest = (|| {
        if identifier.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "guest application identifier is required",
            ));
        }
        let identifier = CStr::from_ptr(identifier)
            .to_str()
            .map_err(io::Error::other)?;
        let url = if url.is_null() {
            None
        } else {
            Some(CStr::from_ptr(url).to_str().map_err(io::Error::other)?)
        };
        GuestSession::open_system_app(
            &path_from_c(root)?,
            &path_from_c(data)?,
            identifier,
            network,
            url,
        )
    })();
    open_session(guest, error, capacity)
}

unsafe fn open_session(
    result: io::Result<GuestSession>,
    error: *mut c_char,
    capacity: usize,
) -> bool {
    match result {
        Ok(guest) => {
            let log = std::env::var_os("PQ_GUEST_LOG").and_then(|path| {
                // The diagnostic log keeps every session of a launch in one file.
                let append = std::env::var_os("PQ_GUEST_LOG_APPEND").is_some();
                let output = std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .append(append)
                    .truncate(!append)
                    .open(path)
                    .ok()?;
                Some((output.try_clone().ok()?, output))
            });
            GUEST_LOG.with(|current| current.replace(log));
            crate::host_touch::connect(Some(guest.touch_inbox()));
            SESSION.with(|session| session.replace(Some(guest)));
            true
        }
        Err(reason) => {
            write_error(error, capacity, reason);
            false
        }
    }
}

#[no_mangle]
unsafe extern "C" fn pq_guest_open_shortcut(
    identifier: *const c_char,
    network: bool,
    url: *const c_char,
    error: *mut c_char,
    capacity: usize,
) -> bool {
    let result = (|| {
        if identifier.is_null() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "guest app identifier is required"));
        }
        let identifier = CStr::from_ptr(identifier).to_str().map_err(io::Error::other)?;
        let url = if url.is_null() { None } else { Some(CStr::from_ptr(url).to_str().map_err(io::Error::other)?) };
        SESSION.with(|session| {
            session.borrow_mut().as_mut()
                .ok_or_else(|| io::Error::other("no active guest session"))?
                .open_shortcut(identifier, network, url)
        })
    })();
    match result {
        Ok(true) => true,
        Ok(false) => {
            write_error(error, capacity, io::Error::other("no running Home screen"));
            false
        }
        Err(reason) => {
            write_error(error, capacity, reason);
            false
        }
    }
}

#[no_mangle]
unsafe extern "C" fn pq_guest_release_frame(owner: *mut c_void) {
    if !owner.is_null() {
        drop(Arc::from_raw(owner.cast::<Vec<u32>>()));
    }
}

#[no_mangle]
unsafe extern "C" fn pq_guest_render(
    timeout_ms: u32,
    frame: Option<FrameHandler>,
    context: *mut c_void,
    error: *mut c_char,
    capacity: usize,
) -> i32 {
    let Some(frame) = frame else {
        write_error(
            error,
            capacity,
            io::Error::new(io::ErrorKind::InvalidInput, "frame callback required"),
        );
        return -1;
    };
    let result: io::Result<_> = SESSION.with(|session| {
        let mut session = session.borrow_mut();
        let guest = session
            .as_mut()
            .ok_or_else(|| io::Error::other("no active guest session"))?;
        let timeout = Duration::from_millis(u64::from(timeout_ms.clamp(1, 45_000)));
        let rendered = GUEST_LOG.with(|log| match log.borrow_mut().as_mut() {
            Some((stdout, stderr)) => guest.render_with_output(timeout, stdout, stderr),
            None => guest.render(timeout),
        })?;
        Ok(rendered.map(|pixels| (pixels, guest.jit_active())))
    });
    match result {
        Ok(Some((pixels, jit_active))) => {
            let data = pixels.argb.as_ptr();
            let owner = Arc::into_raw(pixels.argb).cast_mut().cast();
            frame(context, data, pixels.width, pixels.height, owner, jit_active);
            1
        }
        Ok(None) => 0,
        Err(reason) => {
            write_error(error, capacity, reason);
            -1
        }
    }
}

#[no_mangle]
extern "C" fn pq_guest_touch(finger: u32, phase: u32, x: f32, y: f32, age_millis: u64) {
    crate::host_touch::post(finger, phase, x, y, Duration::from_millis(age_millis));
}

#[no_mangle]
extern "C" fn pq_guest_acceleration(x: f32, y: f32, z: f32) {
    crate::host_touch::post_acceleration(x, y, z);
}

#[no_mangle]
extern "C" fn pq_guest_rotation(x: f32, y: f32, z: f32) {
    crate::host_touch::post_rotation(x, y, z);
}

#[no_mangle]
extern "C" fn pq_guest_gyro_interval() -> f64 {
    crate::host_touch::gyro_interval()
}

#[no_mangle]
extern "C" fn pq_guest_magnetic_field(x: f32, y: f32, z: f32) {
    crate::host_touch::post_magnetic_field(x, y, z);
}

#[no_mangle]
extern "C" fn pq_guest_magnetometer_interval() -> f64 {
    crate::host_touch::magnetometer_interval()
}

#[no_mangle]
extern "C" fn pq_guest_calibrated_magnetic_field(x: f32, y: f32, z: f32) {
    crate::host_touch::post_calibrated_magnetic_field(x, y, z);
}

#[no_mangle]
extern "C" fn pq_guest_heading_interval() -> f64 {
    crate::host_touch::heading_interval()
}

#[no_mangle]
extern "C" fn pq_guest_orientation(orientation: u32) {
    crate::host_touch::post_orientation(orientation);
}

#[no_mangle]
extern "C" fn pq_guest_battery(level: u32, state: u32) {
    crate::host_touch::post_battery(level, state);
}

#[no_mangle]
extern "C" fn pq_guest_accelerometer_interval() -> f64 {
    crate::host_touch::accelerometer_interval()
}

#[no_mangle]
extern "C" fn pq_guest_set_bitmap_acceleration(enabled: bool) {
    portquarry_runtime::set_bitmap_acceleration(enabled);
}

#[no_mangle]
extern "C" fn pq_guest_set_sound(enabled: bool) {
    SESSION.with(|session| {
        if let Some(guest) = session.borrow_mut().as_mut() {
            guest.set_sound(enabled);
        }
    });
}

#[no_mangle]
extern "C" fn pq_guest_set_foreground(foreground: bool) {
    SESSION.with(|session| {
        if let Some(guest) = session.borrow_mut().as_mut() {
            GUEST_LOG.with(|log| match log.borrow_mut().as_mut() {
                Some((stdout, stderr)) => guest.set_foreground_with_output(foreground, stdout, stderr),
                None => guest.set_foreground(foreground),
            });
        }
    });
}

#[no_mangle]
extern "C" fn pq_guest_release_suspended() {
    SESSION.with(|session| {
        if let Some(guest) = session.borrow_mut().as_mut() {
            guest.release_suspended();
        }
    });
}

#[no_mangle]
extern "C" fn pq_guest_wants_camera() -> bool {
    SESSION.with(|session| {
        session
            .borrow()
            .as_ref()
            .is_some_and(GuestSession::wants_camera)
    })
}

#[no_mangle]
unsafe extern "C" fn pq_guest_camera_frame(pixels: *const u8, count: usize) -> bool {
    if !pixels.is_null() && count != portquarry_runtime::CAMERA_FRAME_BYTES {
        return false;
    }
    let pixels = if pixels.is_null() {
        None
    } else {
        Some(slice::from_raw_parts(pixels, count))
    };
    SESSION.with(|session| {
        session
            .borrow_mut()
            .as_mut()
            .is_some_and(|guest| guest.camera_frame(pixels))
    })
}

#[no_mangle]
extern "C" fn pq_guest_return_home() -> bool {
    SESSION.with(|session| {
        session
            .borrow_mut()
            .as_mut()
            .is_some_and(|guest| match guest.return_home() {
                Ok(returned) => returned,
                Err(error) => {
                    eprintln!("workspace: {error}");
                    false
                }
            })
    })
}

#[no_mangle]
unsafe extern "C" fn pq_guest_take_application_removal(path: *mut c_char, capacity: usize) -> bool {
    if path.is_null() || capacity == 0 {
        return false;
    }
    SESSION.with(|session| {
        let Some(source) = session.borrow_mut().as_mut().and_then(GuestSession::take_application_removal)
        else {
            return false;
        };
        let bytes = source.as_os_str().as_bytes();
        if bytes.len() >= capacity {
            return false;
        }
        ptr::copy_nonoverlapping(bytes.as_ptr(), path.cast(), bytes.len());
        path.add(bytes.len()).write(0);
        true
    })
}

/// Adds an imported app to the running Home screen. Fails when the guest is not the Home screen.
#[no_mangle]
unsafe extern "C" fn pq_guest_install_application(
    application: *const c_char,
    scratch: *const c_char,
    documents: *const c_char,
    error: *mut c_char,
    capacity: usize,
) -> bool {
    let result = SESSION.with(|session| {
        let mut session = session.borrow_mut();
        let guest = session
            .as_mut()
            .ok_or_else(|| io::Error::other("no guest is running"))?;
        guest.install_application(
            &path_from_c(application)?,
            &path_from_c(scratch)?,
            Some(&path_from_c(documents)?),
        )
    });
    match result {
        Ok(_) => true,
        Err(reason) => {
            write_error(error, capacity, reason);
            false
        }
    }
}

/// Takes the app imported from `application` off the running Home screen.
#[no_mangle]
unsafe extern "C" fn pq_guest_uninstall_application(application: *const c_char) -> bool {
    let Ok(application) = path_from_c(application) else {
        return false;
    };
    SESSION.with(|session| {
        session.borrow_mut().as_mut().is_some_and(|guest| {
            guest
                .uninstall_imported_application(&application)
                .unwrap_or_else(|error| {
                    eprintln!("uninstall: {error}");
                    false
                })
        })
    })
}

#[no_mangle]
extern "C" fn pq_guest_close() {
    crate::host_touch::connect(None);
    SESSION.with(|session| session.replace(None));
    GUEST_LOG.with(|log| log.replace(None));
}

unsafe fn write_error(output: *mut c_char, capacity: usize, reason: io::Error) {
    if capacity == 0 || output.is_null() {
        return;
    }
    let reason = reason.to_string();
    let mut length = reason.len().min(capacity - 1);
    while !reason.is_char_boundary(length) {
        length -= 1;
    }
    ptr::copy_nonoverlapping(reason.as_ptr(), output.cast(), length);
    output.add(length).write(0);
}

unsafe fn path_from_c(path: *const c_char) -> io::Result<PathBuf> {
    if path.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is required",
        ));
    }
    Ok(PathBuf::from(OsStr::from_bytes(
        CStr::from_ptr(path).to_bytes(),
    )))
}

/// Sends the app's standard output and error to the diagnostic log at `path`.
#[no_mangle]
unsafe extern "C" fn pq_diagnostics_start(path: *const c_char) -> bool {
    path_from_c(path).is_ok_and(|path| crate::diagnostics::start(&path).is_ok())
}

/// Gives standard output and error back to the system log.
#[no_mangle]
unsafe extern "C" fn pq_diagnostics_stop() {
    crate::diagnostics::stop();
}

/// Runs a 100-iteration ARMv7 loop (>32 hot threshold) to verify interpreter and AArch64 JIT execution.
/// Returns 2 when native JIT compiled and ran, 1 when interpreter ran without JIT, 0 on error.
#[cfg(target_os = "macos")]
#[no_mangle]
pub extern "C" fn pq_macos_jit_self_test() -> i32 {
    use pqcpu::cpu::{Cpu, Stop};
    const CODE: u32 = 0x1_0000;
    // mov r0, #0 ; mov r1, #100 ; loop: add r0, r0, #1 ; subs r1, r1, #1 ; bne loop ; svc #0x80
    let program: [u32; 6] = [
        0xe3a0_0000,
        0xe3a0_1064,
        0xe280_0001,
        0xe251_1001,
        0x1aff_fffc,
        0xef00_0080,
    ];
    let bytes: Vec<u8> = program.iter().flat_map(|w| w.to_le_bytes()).collect();
    let mut cpu = Cpu::new();
    if !cpu.mem.map(CODE, 0x1000, 5) || !cpu.mem.write_raw(CODE, &bytes) {
        return 0;
    }
    cpu.st.r[15] = CODE;
    let stop = cpu.run(10_000, u32::MAX);
    if stop != Stop::Svc || cpu.st.r[0] != 100 {
        return 0;
    }
    if cpu.jit_active() {
        2
    } else {
        1
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use super::pq_macos_jit_self_test;

    #[test]
    fn macos_jit_self_test_runs() {
        let code = pq_macos_jit_self_test();
        if cfg!(all(feature = "macos-jit", target_arch = "aarch64"))
            && std::env::var_os("PQ_JIT").as_deref() != Some(std::ffi::OsStr::new("0"))
        {
            assert_eq!(code, 2, "expected AArch64 JIT to compile and execute on macOS");
        } else {
            assert_eq!(code, 1, "expected ARMv7 interpreter fallback to succeed");
        }
    }
}
