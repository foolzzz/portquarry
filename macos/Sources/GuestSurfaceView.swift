import AppKit
import QuartzCore
import SwiftUI

/// AppKit CALayer-backed surface that displays 60 FPS iOS 6 frames and translates mouse,
/// trackpad scroll, and Mac hardware keyboard events into iOS 6 touches.
struct GuestSurfaceView: NSViewRepresentable {
    let send: (String, UInt32, CGPoint, TimeInterval) -> Void

    func makeNSView(context: Context) -> GuestSurfaceNSView {
        let view = GuestSurfaceNSView()
        view.send = send
        GuestSession.shared.display = view
        GuestSession.shared.directLayer = view.frames
        return view
    }

    func updateNSView(_ view: GuestSurfaceNSView, context: Context) {
        view.send = send
        GuestSession.shared.display = view
        GuestSession.shared.directLayer = view.frames
    }
}

final class GuestSurfaceNSView: NSView, GuestDisplay {
    var send: ((String, UInt32, CGPoint, TimeInterval) -> Void)?
    let frames = CALayer()
    private var primaryActive = false
    private var mirrorActive = false

    // Trackpad scroll / wheel -> finger 3 drag gesture state
    private var scrollActive = false
    private var scrollCurrent = CGPoint(x: 160, y: 240)
    private var scrollEndTimer: Timer?

    // Serial queue for hardware keyboard -> iOS 6 portrait QWERTY soft-keyboard taps
    private let keyQueue = DispatchQueue(label: "dev.portquarry.macos.key-typing", qos: .userInteractive)

    /// Top-left origin matches UIKit's 320x480 coordinate space 1:1.
    override var isFlipped: Bool { true }

    override var acceptsFirstResponder: Bool { true }

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        layer?.backgroundColor = NSColor.black.cgColor
        frames.contentsGravity = .resize
        frames.isOpaque = true
        layer?.addSublayer(frames)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) is not used")
    }

    override func layout() {
        super.layout()
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        frames.frame = bounds
        CATransaction.commit()
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.window?.makeFirstResponder(self)
        }
    }

    func show(_ frame: CGImage?) {
        guard frame == nil || !GuestSession.presentsDirectly else { return }
        GuestSession.present(frame, on: frames)
    }

    // MARK: Mouse -> Single / Option-Mirrored Multi-Touch

    override func mouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        let point = convert(event.locationInWindow, from: nil)
        primaryActive = true
        send?("down", 1, point, event.timestamp)
        if event.modifierFlags.contains(.option) {
            mirrorActive = true
            send?("down", 2, mirrored(point), event.timestamp)
        }
    }

    override func mouseDragged(with event: NSEvent) {
        guard primaryActive else { return }
        let point = convert(event.locationInWindow, from: nil)
        send?("move", 1, point, event.timestamp)
        if mirrorActive {
            send?("move", 2, mirrored(point), event.timestamp)
        }
    }

    override func mouseUp(with event: NSEvent) {
        guard primaryActive else { return }
        let point = convert(event.locationInWindow, from: nil)
        primaryActive = false
        send?("up", 1, point, event.timestamp)
        if mirrorActive {
            mirrorActive = false
            send?("up", 2, mirrored(point), event.timestamp)
        }
    }

    // MARK: Trackpad Two-Finger Scroll / Mouse Wheel -> Swipe Drag (Finger 3)

    override func scrollWheel(with event: NSEvent) {
        let enabled = UserDefaults.standard.object(forKey: "trackpadScrollSwipe") as? Bool ?? true
        guard enabled, bounds.width > 0, bounds.height > 0 else {
            super.scrollWheel(with: event)
            return
        }
        // Ignore momentum phase so iOS 6's own UIScrollView deceleration handles inertia naturally.
        if event.momentumPhase != [] { return }

        let scaleX = bounds.width / 320.0
        let scaleY = bounds.height / 480.0
        let mult: CGFloat = event.hasPreciseScrollingDeltas ? 1.0 : 12.0
        let dx = event.scrollingDeltaX * mult / max(scaleX, 0.1)
        let dy = event.scrollingDeltaY * mult / max(scaleY, 0.1)

        if event.phase == .began || (!scrollActive && event.phase != .ended && event.phase != .cancelled) {
            scrollEndTimer?.invalidate()
            scrollEndTimer = nil
            let local = convert(event.locationInWindow, from: nil)
            let gx = min(280, max(40, local.x / max(scaleX, 0.1)))
            let gy = min(380, max(110, local.y / max(scaleY, 0.1)))
            scrollCurrent = CGPoint(x: gx, y: gy)
            scrollActive = true
            GuestSession.shared.touch("down", finger: 3, x: scrollCurrent.x, y: scrollCurrent.y, at: event.timestamp)
        }

        if scrollActive && (dx != 0 || dy != 0) {
            scrollCurrent.x = min(315, max(5, scrollCurrent.x + dx))
            scrollCurrent.y = min(475, max(5, scrollCurrent.y + dy))
            GuestSession.shared.touch("move", finger: 3, x: scrollCurrent.x, y: scrollCurrent.y, at: event.timestamp)
        }

        if event.phase == .ended || event.phase == .cancelled {
            finishScroll(phase: event.phase == .cancelled ? "cancel" : "up", at: event.timestamp)
        } else if event.phase == [] {
            // Discrete mouse wheel without trackpad gesture phases: auto-release after 150ms.
            scrollEndTimer?.invalidate()
            scrollEndTimer = Timer.scheduledTimer(withTimeInterval: 0.15, repeats: false) { [weak self] _ in
                guard let self else { return }
                self.finishScroll(phase: "up", at: ProcessInfo.processInfo.systemUptime)
            }
        }
    }

    private func finishScroll(phase: String, at time: TimeInterval) {
        scrollEndTimer?.invalidate()
        scrollEndTimer = nil
        guard scrollActive else { return }
        scrollActive = false
        GuestSession.shared.touch(phase, finger: 3, x: scrollCurrent.x, y: scrollCurrent.y, at: time)
    }

    // MARK: Mac Hardware Keyboard -> iOS 6 Portrait Soft-Keyboard Taps

    override func keyDown(with event: NSEvent) {
        let enabled = UserDefaults.standard.object(forKey: "hardwareKeyboardTyping") as? Bool ?? true
        let flags = event.modifierFlags.intersection([.command, .control, .option])
        guard enabled, flags.isEmpty else {
            super.keyDown(with: event)
            return
        }

        // Escape triggers the Home button.
        if event.keyCode == 53 {
            Task { @MainActor in GuestSession.shared.pressHomeFromKeyboard() }
            return
        }

        // Backspace / Delete
        if event.keyCode == 51 {
            enqueueTaps([(298, 403)])
            return
        }

        // Return / Enter
        if event.keyCode == 36 || event.keyCode == 76 {
            enqueueTaps([(280, 455)])
            return
        }

        guard let chars = event.characters, !chars.isEmpty else {
            super.keyDown(with: event)
            return
        }

        var taps: [(CGFloat, CGFloat)] = []
        for ch in chars {
            if ch == " " {
                taps.append((160, 455))
            } else if let point = Self.lowercaseLetterPoint(ch) {
                taps.append(point)
            } else if ch.isUppercase, let lower = ch.lowercased().first, let point = Self.lowercaseLetterPoint(lower) {
                taps.append((22, 403)) // Shift
                taps.append(point)
            } else if let digitPoint = Self.digitPoint(ch) {
                taps.append((36, 455)) // 123
                taps.append(digitPoint)
                taps.append((36, 455)) // ABC
            }
        }
        guard !taps.isEmpty else {
            super.keyDown(with: event)
            return
        }
        enqueueTaps(taps)
    }

    private func enqueueTaps(_ taps: [(CGFloat, CGFloat)]) {
        keyQueue.async {
            for (x, y) in taps {
                let now = ProcessInfo.processInfo.systemUptime
                GuestSession.shared.touch("down", finger: 4, x: x, y: y, at: now)
                Thread.sleep(forTimeInterval: 0.035)
                GuestSession.shared.touch("up", finger: 4, x: x, y: y, at: ProcessInfo.processInfo.systemUptime)
                Thread.sleep(forTimeInterval: 0.055)
            }
        }
    }

    /// Verified iPhone 4 GSM iOS 6.0 (10A403) portrait QWERTY keyboard coordinates (320x480 pt).
    private static func lowercaseLetterPoint(_ ch: Character) -> (CGFloat, CGFloat)? {
        let row1: [Character] = ["q", "w", "e", "r", "t", "y", "u", "i", "o", "p"]
        if let idx = row1.firstIndex(of: ch) {
            return (CGFloat(16 + 32 * idx), 295)
        }
        let row2: [Character] = ["a", "s", "d", "f", "g", "h", "j", "k", "l"]
        if let idx = row2.firstIndex(of: ch) {
            return (CGFloat(32 + 32 * idx), 349)
        }
        let row3: [Character] = ["z", "x", "c", "v", "b", "n", "m"]
        if let idx = row3.firstIndex(of: ch) {
            return (CGFloat(64 + 32 * idx), 403)
        }
        return nil
    }

    private static func digitPoint(_ ch: Character) -> (CGFloat, CGFloat)? {
        let digits: [Character] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"]
        guard let idx = digits.firstIndex(of: ch) else { return nil }
        return (CGFloat(16 + 32 * idx), 295)
    }

    private func mirrored(_ point: CGPoint) -> CGPoint {
        CGPoint(x: bounds.width - point.x, y: bounds.height - point.y)
    }
}
