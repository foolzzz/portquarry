import AppKit
import QuartzCore
import SwiftUI

/// AppKit CALayer-backed surface that displays 60 FPS iOS 6 frames and translates mouse events to touches.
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

    /// Top-left origin matches UIKit's 320x480 coordinate space 1:1.
    override var isFlipped: Bool { true }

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

    func show(_ frame: CGImage?) {
        guard frame == nil || !GuestSession.presentsDirectly else { return }
        GuestSession.present(frame, on: frames)
    }

    override func mouseDown(with event: NSEvent) {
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

    private func mirrored(_ point: CGPoint) -> CGPoint {
        CGPoint(x: bounds.width - point.x, y: bounds.height - point.y)
    }
}
