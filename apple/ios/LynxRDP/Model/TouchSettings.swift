import CoreGraphics
import Foundation

/// How a finger drags on the desktop -- holds the button down and moves the
/// pointer with it -- as chosen in Settings.
enum DragGesture: String, CaseIterable, Identifiable {
    /// Tap, then touch again and move: the button is held from the second
    /// touch until it lifts, as trackpads and most remote desktop apps do.
    /// A quick second tap is a double-click; a single tap clicks once the
    /// double-tap window has passed (`TapDrag`).
    case doubleTap
    /// Press and hold a moment, then move.
    case hold

    var id: Self { self }

    var title: String {
        switch self {
        case .doubleTap: "Double-tap and drag"
        case .hold: "Press and hold, then drag"
        }
    }

    /// Where the choice is kept.
    static let key = "dragGesture"

    /// The choice, or double-tap and drag until one is made.
    static func current(_ defaults: UserDefaults = .standard) -> DragGesture {
        defaults.string(forKey: key).flatMap(DragGesture.init(rawValue:)) ?? .doubleTap
    }
}

/// Double-tap and drag, as a trackpad does it: what a tap, and the touch
/// after it, send.
///
/// A tap's click waits for the double-tap window rather than going at once.
/// Sent at once, the touch after it would press the button within the
/// computer's double-click time, and the drag would start as a double-click:
/// a window's title bar zooms or maximizes instead of moving, a file opens
/// instead of moving. So the first tap is held back, and then:
///
/// * nothing follows in time: it is a click;
/// * a touch lands near it in time and moves: the button goes down where the
///   pointer is, alone, and up when the touch lifts -- a drag;
/// * that touch is a tap: a double-click;
/// * a touch lands too late, or too far away: the click is owed first.
struct TapDrag {
    /// What to send.
    enum Action: Equatable {
        case click
        case doubleClick
        /// The button down, where the pointer is.
        case press
        case release
    }

    /// How soon after the tap, in seconds: a double-tap's.
    var window: TimeInterval = 0.35
    /// How near it, in points: a fingertip.
    var reach: CGFloat = 44
    /// The tap whose click is held back.
    private var owed: (time: TimeInterval, at: CGPoint)?
    private enum Second { case none, landed, dragging }
    /// The touch after it.
    private var second = Second.none

    /// Whether the button is down for a drag.
    var isDragging: Bool { second == .dragging }

    /// When the click held back is due, if one is and nothing has followed.
    var due: TimeInterval? {
        guard second == .none, let tap = owed else { return nil }
        return tap.time + window
    }

    /// A tap ended at `point`, at system uptime `time`.
    mutating func tapped(at point: CGPoint, time: TimeInterval) -> Action? {
        switch second {
        case .landed:
            // The second touch was a tap.
            second = .none
            owed = nil
            return .doubleClick
        case .dragging:
            // A drag that moved too little for UIKit not to call it a tap
            // too: the lift releases it.
            return nil
        case .none:
            let earlier = owed.map { _ in Action.click }
            owed = (time, point)
            return earlier
        }
    }

    /// The window passed: the click held back, if it is due.
    mutating func expire(now: TimeInterval) -> Action? {
        guard let due, now >= due else { return nil }
        owed = nil
        return .click
    }

    /// A single touch landed at `point` at `time`.
    mutating func touchLanded(at point: CGPoint, time: TimeInterval) -> Action? {
        guard second == .none, let tap = owed else { return nil }
        let near = hypot(point.x - tap.at.x, point.y - tap.at.y) <= reach
        if near && time >= tap.time && time - tap.time <= window {
            second = .landed
            return nil
        }
        owed = nil
        return .click
    }

    /// The touch moved: a drag starts, if it is the one after a tap.
    mutating func moved() -> Action? {
        guard second == .landed else { return nil }
        second = .dragging
        owed = nil
        return .press
    }

    /// The touch lifted, or was cancelled, without being a tap.
    mutating func lifted() -> Action? {
        switch second {
        case .dragging:
            second = .none
            return .release
        case .landed:
            // Neither a drag nor a tap: still the first tap's click.
            second = .none
            owed = nil
            return .click
        case .none:
            return nil
        }
    }
}
