import CoreGraphics
import Foundation

/// How a finger drags on the desktop -- holds the button down and moves the
/// pointer with it -- as chosen in Settings.
enum DragGesture: String, CaseIterable, Identifiable {
    /// Tap, then touch again and move: the button is held from the second
    /// touch until it lifts, as trackpads and most remote desktop apps do.
    /// A quick second tap is a double-click.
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

/// Double-tap and drag's timing: a touch that lands soon enough after a
/// tap, and near enough to it, starts a drag.
struct TapDrag {
    /// How soon after the tap, in seconds: a double-tap's.
    var window: TimeInterval = 0.35
    /// How near it, in points: a fingertip.
    var reach: CGFloat = 44
    private var last: (time: TimeInterval, at: CGPoint)?

    /// A tap ended at `point`, at system uptime `time`.
    mutating func tapped(at point: CGPoint, time: TimeInterval) {
        last = (time, point)
    }

    /// Whether a touch landing at `point` at `time` starts a drag. It uses
    /// the tap up: a third touch is a tap of its own.
    mutating func touchLanded(at point: CGPoint, time: TimeInterval) -> Bool {
        guard let tap = last else { return false }
        last = nil
        let near = hypot(point.x - tap.at.x, point.y - tap.at.y) <= reach
        return near && time >= tap.time && time - tap.time <= window
    }
}
