import Foundation
import IOKit.ps
import IOKit.pwr_mgt

/// Bridges macOS host battery, idle sleep prevention, and virtual tilt accelerometer to the guest.
@MainActor
final class HostIntegration: ObservableObject {
    static let shared = HostIntegration()

    @Published private(set) var tiltDegrees: Double = 0

    private var sleepAssertion: IOPMAssertionID = 0
    private var hasSleepAssertion = false
    private var batteryTimer: Timer?
    private var motionTimer: Timer?
    private var motionRunning = false

    private init() {}

    func setKeepAwake(_ active: Bool, reason: String = "PortQuarry iOS 6 Session") {
        if active {
            guard !hasSleepAssertion else { return }
            var id: IOPMAssertionID = 0
            let status = IOPMAssertionCreateWithName(
                kIOPMAssertionTypePreventUserIdleDisplaySleep as CFString,
                IOPMAssertionLevel(kIOPMAssertionLevelOn),
                reason as CFString,
                &id
            )
            if status == kIOReturnSuccess {
                sleepAssertion = id
                hasSleepAssertion = true
            }
        } else if hasSleepAssertion {
            IOPMAssertionRelease(sleepAssertion)
            sleepAssertion = 0
            hasSleepAssertion = false
        }
    }

    func startMotionAndBattery() {
        guard !motionRunning else { return }
        motionRunning = true
        pq_guest_orientation(1) // UIDeviceOrientationPortrait
        postHostBattery()
        postGravity()

        batteryTimer = Timer.scheduledTimer(withTimeInterval: 10.0, repeats: true) { [weak self] _ in
            Task { @MainActor in self?.postHostBattery() }
        }
        motionTimer = Timer.scheduledTimer(withTimeInterval: 1.0 / 30.0, repeats: true) { [weak self] _ in
            Task { @MainActor in self?.tickMotion() }
        }
    }

    func stopMotionAndBattery() {
        motionRunning = false
        batteryTimer?.invalidate()
        batteryTimer = nil
        motionTimer?.invalidate()
        motionTimer = nil
        tiltDegrees = 0
    }

    func tiltLeft() {
        tiltDegrees = max(-45, tiltDegrees - 15)
        postGravity()
    }

    func tiltRight() {
        tiltDegrees = min(45, tiltDegrees + 15)
        postGravity()
    }

    func resetTilt() {
        tiltDegrees = 0
        postGravity()
    }

    private func tickMotion() {
        if pq_guest_accelerometer_interval() > 0 {
            postGravity()
        }
        if pq_guest_gyro_interval() > 0 {
            pq_guest_rotation(0, 0, 0)
        }
        if pq_guest_magnetometer_interval() > 0 {
            pq_guest_magnetic_field(0, 25, -40)
        }
        if pq_guest_heading_interval() > 0 {
            pq_guest_calibrated_magnetic_field(0, 25, -40)
        }
    }

    private func postGravity() {
        let radians = tiltDegrees * .pi / 180.0
        let x = Float(sin(radians))
        let y = Float(-cos(radians))
        let z: Float = -0.12
        pq_guest_acceleration(x, y, z)
    }

    private func postHostBattery() {
        guard let blob = IOPSCopyPowerSourcesInfo()?.takeRetainedValue(),
              let list = IOPSCopyPowerSourcesList(blob)?.takeRetainedValue() as? [CFTypeRef] else {
            pq_guest_battery(100, 2)
            return
        }
        for source in list {
            guard let info = IOPSGetPowerSourceDescription(blob, source)?.takeUnretainedValue() as? [String: Any] else {
                continue
            }
            let current = info[kIOPSCurrentCapacityKey as String] as? Int ?? 100
            let maxCap = max(1, info[kIOPSMaxCapacityKey as String] as? Int ?? 100)
            let percent = UInt32(max(0, min(100, (current * 100) / maxCap)))
            let powerState = info[kIOPSPowerSourceStateKey as String] as? String
            let isCharged = info[kIOPSIsChargedKey as String] as? Bool ?? false
            let isCharging = info[kIOPSIsChargingKey as String] as? Bool ?? false
            let stateCode: UInt32
            if isCharged || (powerState == (kIOPSACPowerValue as String) && percent >= 100) {
                stateCode = 2 // Full
            } else if isCharging || powerState == (kIOPSACPowerValue as String) {
                stateCode = 1 // Charging
            } else {
                stateCode = 0 // Unplugged
            }
            pq_guest_battery(percent, stateCode)
            return
        }
        // Desktop Macs without battery report 100% Full.
        pq_guest_battery(100, 2)
    }
}
