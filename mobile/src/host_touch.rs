//! The running session's touch inbox, reachable from the host's UI thread. It also takes the
//! device's motion.

use portquarry_runtime::{BatteryState, HostBattery, TouchInbox, TouchPhase};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

static INBOX: Mutex<Option<Arc<TouchInbox>>> = Mutex::new(None);
/// The host's battery as last reported, handed to every session that starts.
static BATTERY: Mutex<Option<HostBattery>> = Mutex::new(None);

pub(crate) fn connect(inbox: Option<Arc<TouchInbox>>) {
    if let (Some(inbox), Some(battery)) = (&inbox, *BATTERY.lock().unwrap_or_else(PoisonError::into_inner)) {
        inbox.post_battery(battery);
    }
    *INBOX.lock().unwrap_or_else(PoisonError::into_inner) = inbox;
}

/// The host's battery level in percent and its power source: 0 unplugged, 1 charging, 2 full.
pub(crate) fn post_battery(level: u32, state: u32) {
    let state = match state {
        1 => BatteryState::Charging,
        2 => BatteryState::Full,
        _ => BatteryState::Unplugged,
    };
    let battery = HostBattery::new(level.min(100) as u8, state);
    *BATTERY.lock().unwrap_or_else(PoisonError::into_inner) = Some(battery);
    with_inbox(|inbox| inbox.post_battery(battery));
}

/// Uses the guest's phase numbers. `finger` is the host's id for the finger. Touches without a
/// running session are dropped.
pub(crate) fn post(finger: u32, phase: u32, x: f32, y: f32, age: Duration) {
    let phase = match phase {
        1 => TouchPhase::Down,
        2 => TouchPhase::Move,
        6 => TouchPhase::Up,
        8 => TouchPhase::Cancel,
        _ => return,
    };
    if let Some(inbox) = &*INBOX.lock().unwrap_or_else(PoisonError::into_inner) {
        inbox.post(finger, phase, x, y, age);
    }
}

fn with_inbox<T>(use_inbox: impl FnOnce(&TouchInbox) -> T) -> Option<T> {
    INBOX.lock().unwrap_or_else(PoisonError::into_inner).as_deref().map(use_inbox)
}

/// An accelerometer reading in g along the guest screen: x right, y up, z out of the screen.
pub(crate) fn post_acceleration(x: f32, y: f32, z: f32) {
    with_inbox(|inbox| inbox.post_acceleration([x, y, z]));
}

/// A gyroscope reading in radians a second about the guest screen's axes, counterclockwise.
pub(crate) fn post_rotation(x: f32, y: f32, z: f32) {
    with_inbox(|inbox| inbox.post_rotation([x, y, z]));
}

/// A magnetometer reading in microtesla along the guest screen's axes.
pub(crate) fn post_magnetic_field(x: f32, y: f32, z: f32) {
    with_inbox(|inbox| inbox.post_magnetic_field([x, y, z]));
}

/// A magnetometer reading in microtesla along the guest screen's axes, with the device's own
/// magnetism taken out, for headings. Android's magnetometer already reads it that way.
#[cfg(any(target_os = "ios", target_os = "macos"))]
pub(crate) fn post_calibrated_magnetic_field(x: f32, y: f32, z: f32) {
    with_inbox(|inbox| inbox.post_calibrated_magnetic_field([x, y, z]));
}

/// Seconds between the headings the guest in front wants, or 0 when it wants none.
#[cfg(any(target_os = "ios", target_os = "macos"))]
pub(crate) fn heading_interval() -> f64 {
    with_inbox(|inbox| inbox.heading_interval()).flatten().map_or(0.0, |interval| interval.as_secs_f64())
}

/// The device's orientation relative to the guest screen, as a UIDeviceOrientation (1 to 6).
pub(crate) fn post_orientation(orientation: u32) {
    with_inbox(|inbox| inbox.post_orientation(orientation));
}

/// Seconds between the readings the guest in front wants, or 0 when it wants none.
pub(crate) fn accelerometer_interval() -> f64 {
    with_inbox(|inbox| inbox.accelerometer_interval()).flatten().map_or(0.0, |interval| interval.as_secs_f64())
}

/// Seconds between the gyroscope readings the guest in front wants, or 0 when it wants none.
pub(crate) fn gyro_interval() -> f64 {
    with_inbox(|inbox| inbox.gyro_interval()).flatten().map_or(0.0, |interval| interval.as_secs_f64())
}

/// Seconds between the magnetometer readings the guest in front wants, or 0 when it wants none.
pub(crate) fn magnetometer_interval() -> f64 {
    with_inbox(|inbox| inbox.magnetometer_interval()).flatten().map_or(0.0, |interval| interval.as_secs_f64())
}
