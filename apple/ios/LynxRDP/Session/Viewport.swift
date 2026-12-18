import CoreGraphics

/// How the remote desktop sits in the view: how big, and where.
///
/// Kept apart from the view so the arithmetic can be tested without a
/// screen. Desktop coordinates are the remote screen's pixels; view
/// coordinates are UIKit points.
struct Viewport: Equatable {
    /// The remote screen, in its pixels.
    var desktop: CGSize
    /// The view showing it, in points.
    var view: CGSize
    /// Points per desktop pixel.
    var zoom: CGFloat = 1
    /// Where desktop (0, 0) is in the view.
    var origin: CGPoint = .zero

    /// The most a desktop pixel is magnified: past this, nothing more can be
    /// read, and the pointer crawls.
    static let maximumZoom: CGFloat = 4

    init(desktop: CGSize, view: CGSize) {
        self.desktop = desktop
        self.view = view
        fit()
    }

    /// The zoom at which the whole desktop fits the view.
    var fitZoom: CGFloat {
        guard desktop.width > 0, desktop.height > 0, view.width > 0, view.height > 0 else { return 1 }
        return min(view.width / desktop.width, view.height / desktop.height)
    }

    var isFitted: Bool { abs(zoom - fitZoom) < 0.0001 }

    /// Show the whole desktop, centred.
    mutating func fit() {
        zoom = fitZoom
        clamp()
    }

    /// The view has a new size, or the desktop does: keep the zoom if it is
    /// still possible, and the picture where it can be.
    mutating func resize(desktop: CGSize? = nil, view: CGSize? = nil) {
        let wasFitted = isFitted
        if let desktop { self.desktop = desktop }
        if let view { self.view = view }
        if wasFitted {
            fit()
        } else {
            zoom = min(max(zoom, fitZoom), max(Self.maximumZoom, fitZoom))
            clamp()
        }
    }

    func toDesktop(_ p: CGPoint) -> CGPoint {
        CGPoint(x: (p.x - origin.x) / zoom, y: (p.y - origin.y) / zoom)
    }

    func toView(_ d: CGPoint) -> CGPoint {
        CGPoint(x: origin.x + d.x * zoom, y: origin.y + d.y * zoom)
    }

    /// Magnify by `factor` about a point in the view, keeping the desktop
    /// pixel under it where it is -- as a pinch does.
    mutating func zoom(by factor: CGFloat, about point: CGPoint) {
        let anchor = toDesktop(point)
        zoom = min(max(zoom * factor, fitZoom), max(Self.maximumZoom, fitZoom))
        origin = CGPoint(x: point.x - anchor.x * zoom, y: point.y - anchor.y * zoom)
        clamp()
    }

    /// Move the picture by a translation in points.
    mutating func pan(by translation: CGSize) {
        origin.x += translation.width
        origin.y += translation.height
        clamp()
    }

    /// Scroll just enough that a desktop point is at least `margin` points
    /// inside the view, as the view follows the pointer.
    mutating func reveal(_ d: CGPoint, margin: CGFloat = 40) {
        let p = toView(d)
        let m = min(margin, view.width / 2, view.height / 2)
        if p.x < m { origin.x += m - p.x }
        if p.x > view.width - m { origin.x -= p.x - (view.width - m) }
        if p.y < m { origin.y += m - p.y }
        if p.y > view.height - m { origin.y -= p.y - (view.height - m) }
        clamp()
    }

    /// Keep the picture covering the view where it is bigger than the view,
    /// and centred where it is smaller.
    private mutating func clamp() {
        let w = desktop.width * zoom
        let h = desktop.height * zoom
        origin.x = w <= view.width ? (view.width - w) / 2 : min(0, max(view.width - w, origin.x))
        origin.y = h <= view.height ? (view.height - h) / 2 : min(0, max(view.height - h, origin.y))
    }
}

/// The pointer, moved like a laptop's trackpad: a finger's movement moves it
/// by that much, wherever the finger is, rather than putting it under the
/// finger. That is what makes a desktop usable on a screen this size -- the
/// pointer can reach a one-pixel target without the finger hiding it.
struct TrackpadPointer: Equatable {
    /// Where the pointer is, in desktop pixels.
    var position: CGPoint = .zero

    /// Desktop pixels moved per point of finger movement at fit zoom. Faster
    /// than one-to-one, because a phone is small and a desktop is not.
    var speed: CGFloat = 1.5

    /// Move by a finger's translation in view points. At higher zoom the same
    /// finger movement covers fewer desktop pixels, so fine positioning
    /// gets finer as the user zooms in.
    mutating func move(by translation: CGSize, in viewport: Viewport) {
        let scale = speed / max(viewport.zoom, 0.0001)
        position.x += translation.width * scale
        position.y += translation.height * scale
        clamp(to: viewport.desktop)
    }

    /// Put it at a desktop point, as an iPad trackpad or mouse does.
    mutating func place(at d: CGPoint, in desktop: CGSize) {
        position = d
        clamp(to: desktop)
    }

    mutating func clamp(to desktop: CGSize) {
        position.x = min(max(position.x, 0), max(desktop.width - 1, 0))
        position.y = min(max(position.y, 0), max(desktop.height - 1, 0))
    }

    /// The position as the protocol carries it.
    var wire: (UInt16, UInt16) {
        (UInt16(clamping: Int(position.x.rounded(.down))), UInt16(clamping: Int(position.y.rounded(.down))))
    }
}

/// Two-finger drag to wheel detents. The protocol counts whole detents, so a
/// drag's points are carried over until they make one.
struct ScrollCarry: Equatable {
    /// Points of drag per detent.
    static let step: CGFloat = 24
    private var carry: CGFloat = 0

    /// Detents to send for this much more drag. Dragging up scrolls down,
    /// as content follows the fingers.
    mutating func detents(for dragY: CGFloat) -> Int16 {
        carry -= dragY
        let whole = (carry / Self.step).rounded(.towardZero)
        carry -= whole * Self.step
        return Int16(clamping: Int(whole))
    }

    mutating func reset() { carry = 0 }
}
