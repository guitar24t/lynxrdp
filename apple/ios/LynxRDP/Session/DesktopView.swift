import QuartzCore
import UIKit

/// The remote desktop on screen, and everything the user does to it.
///
/// Touch works like a laptop trackpad, because a finger on a phone hides
/// exactly the pixel it means: a one-finger drag moves the pointer, a tap
/// clicks where the pointer is, a two-finger tap right-clicks, a tap and then
/// a touch that moves drags with the button held -- or a press and hold then
/// drag, as chosen in Settings (`DragGesture`) -- a two-finger drag scrolls,
/// and a pinch zooms, with the view following the pointer when zoomed in. An iPad
/// trackpad or mouse points directly instead. A hardware keyboard sends keys
/// as they are pressed and released; the software keyboard sends what it
/// types, with a bar above it for the keys it lacks.
final class DesktopView: UIView, UIGestureRecognizerDelegate {
    override class var layerClass: AnyClass { CAMetalLayer.self }
    private var metalLayer: CAMetalLayer { layer as! CAMetalLayer }

    var renderer: Renderer? {
        didSet { metalLayer.device = renderer?.device }
    }
    /// Where input goes; `nil` while not connected.
    var desktop: () -> RemoteDesktop? = { nil }

    private(set) var viewport = Viewport(desktop: .zero, view: .zero)
    private var pointer = TrackpadPointer()
    private var scroll = ScrollCarry()
    private var displayLink: CADisplayLink?
    private var dragging = false
    private var lastLongPress: CGPoint = .zero
    /// Press and hold, then drag.
    private let hold = UILongPressGestureRecognizer()
    /// Tap, then touch again and drag: what a tap and the touch after it
    /// send. Timed here rather than by UIKit's multi-tap, whose window is
    /// fixed.
    private var tapDrag = TapDrag()
    /// Sends the click a tap held back, once the double-tap window passes.
    private var owedClick: Timer?
    /// The touch double-tap and drag is following: whether it has moved,
    /// and whether another finger joined it.
    private var touchDown: (moved: Bool, multi: Bool)?
    private var dragGesture = DragGesture.doubleTap
    private var settingsChanged: NSObjectProtocol?
    private var lastPinchCentre: CGPoint = .zero
    private let keyboard = KeyboardProxy()

    /// Modifiers latched from the accessory bar, applied to the next key.
    private(set) var latched: Set<UInt32> = [] {
        didSet { keyboard.bar.show(latched: latched) }
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .black
        isMultipleTouchEnabled = true
        metalLayer.pixelFormat = .bgra8Unorm
        metalLayer.framebufferOnly = true
        keyboard.owner = self
        addSubview(keyboard)
        addGestures()
    }

    required init?(coder: NSCoder) { fatalError("not used from a storyboard") }

    // MARK: Layout and drawing

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window != nil {
            let link = CADisplayLink(target: self, selector: #selector(tick))
            link.add(to: .main, forMode: .common)
            displayLink = link
            becomeFirstResponder()
            applyDragGesture()
            settingsChanged = NotificationCenter.default.addObserver(
                forName: UserDefaults.didChangeNotification, object: nil, queue: .main
            ) { [weak self] _ in self?.applyDragGesture() }
        } else {
            displayLink?.invalidate()
            displayLink = nil
            settingsChanged.map(NotificationCenter.default.removeObserver)
            settingsChanged = nil
        }
    }

    /// The drag gesture chosen in Settings, and only that one.
    private func applyDragGesture() {
        dragGesture = DragGesture.current()
        hold.isEnabled = dragGesture == .hold
        if let window = ProcessInfo.processInfo.environment["LYNXRDP_DOUBLE_TAP_WINDOW"].flatMap(Double.init) {
            // UI tests: XCTest touches again more slowly than a person does.
            tapDrag.window = window
        }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let scale = window?.screen.scale ?? UIScreen.main.scale
        metalLayer.contentsScale = scale
        metalLayer.drawableSize = CGSize(width: bounds.width * scale, height: bounds.height * scale)
        viewport.resize(view: bounds.size)
        renderer?.invalidate()
    }

    /// The remote screen changed size.
    func desktopResized(_ size: CGSize) {
        let first = viewport.desktop == .zero
        viewport.resize(desktop: size)
        if first {
            viewport.fit()
            pointer.place(at: CGPoint(x: size.width / 2, y: size.height / 2), in: size)
        } else {
            pointer.clamp(to: size)
        }
        renderer?.invalidate()
    }

    /// Show the whole desktop.
    func fitToScreen() {
        viewport.fit()
        renderer?.invalidate()
    }

    @objc private func tick() {
        renderer?.drawIfNeeded(
            in: metalLayer, viewport: viewport, scale: metalLayer.contentsScale,
            pointerAt: viewport.desktop == .zero ? nil : pointer.position)
    }

    // MARK: Pointer

    private func sendPointer() {
        let (x, y) = pointer.wire
        desktop()?.pointerMove(x: x, y: y)
        viewport.reveal(pointer.position)
        renderer?.invalidate()
    }

    /// Tell the computer where the pointer is: before a button, because a
    /// pointer placed by the app and not yet moved has not been sent, and
    /// VNC clicks wherever it was last told the pointer is.
    private func sendPointerPosition() {
        let (x, y) = pointer.wire
        desktop()?.pointerMove(x: x, y: y)
    }

    private func click(_ button: UInt8) {
        guard let d = desktop() else { return }
        sendPointerPosition()
        withLatched {
            d.pointerButton(button: button, down: true)
            d.pointerButton(button: button, down: false)
        }
    }

    private func addGestures() {
        let direct = [NSNumber(value: UITouch.TouchType.direct.rawValue)]
        let indirect = [NSNumber(value: UITouch.TouchType.indirectPointer.rawValue)]

        let move = UIPanGestureRecognizer(target: self, action: #selector(movePointer(_:)))
        move.minimumNumberOfTouches = 1
        move.maximumNumberOfTouches = 1
        move.allowedTouchTypes = direct
        // The view keeps hearing a moving finger, so a tap-and-drag ends
        // when it lifts rather than when the pan takes it over.
        move.cancelsTouchesInView = false

        let tap = UITapGestureRecognizer(target: self, action: #selector(leftClick(_:)))
        tap.allowedTouchTypes = direct
        // Double-tap and drag follows the touches themselves: a tap must
        // reach the view as an end, not a cancel.
        tap.cancelsTouchesInView = false

        let twoTap = UITapGestureRecognizer(target: self, action: #selector(rightClick(_:)))
        twoTap.numberOfTouchesRequired = 2
        twoTap.allowedTouchTypes = direct

        hold.addTarget(self, action: #selector(holdAndDrag(_:)))
        hold.minimumPressDuration = 0.35
        hold.allowedTouchTypes = direct

        let wheel = UIPanGestureRecognizer(target: self, action: #selector(twoFingerScroll(_:)))
        wheel.minimumNumberOfTouches = 2
        wheel.maximumNumberOfTouches = 2
        wheel.allowedTouchTypes = direct

        let pinch = UIPinchGestureRecognizer(target: self, action: #selector(pinch(_:)))
        pinch.allowedTouchTypes = direct

        // An iPad trackpad or mouse: where it points is where the pointer is.
        let hover = UIHoverGestureRecognizer(target: self, action: #selector(hover(_:)))
        let pointerClick = UITapGestureRecognizer(target: self, action: #selector(pointerClick(_:)))
        pointerClick.allowedTouchTypes = indirect
        pointerClick.buttonMaskRequired = .primary
        let pointerRightClick = UITapGestureRecognizer(target: self, action: #selector(pointerRightClick(_:)))
        pointerRightClick.allowedTouchTypes = indirect
        pointerRightClick.buttonMaskRequired = .secondary
        let pointerDrag = UIPanGestureRecognizer(target: self, action: #selector(pointerDrag(_:)))
        pointerDrag.allowedTouchTypes = indirect
        let pointerScroll = UIPanGestureRecognizer(target: self, action: #selector(pointerScroll(_:)))
        pointerScroll.allowedScrollTypesMask = .all
        pointerScroll.allowedTouchTypes = []

        for g in [move, tap, twoTap, hold, wheel, pinch, hover, pointerClick, pointerRightClick,
                  pointerDrag, pointerScroll] as [UIGestureRecognizer] {
            g.delegate = self
            // ...and as it happens, not held back while a recogniser makes
            // up its mind: the next touch can land before then.
            g.delaysTouchesEnded = false
            addGestureRecognizer(g)
        }
        tap.require(toFail: twoTap)
    }

    func gestureRecognizer(_ g: UIGestureRecognizer,
                           shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool {
        // A pinch moves the view as it zooms; a long press reports its own
        // movement. Neither should stop the other recognisers seeing touches.
        true
    }

    @objc private func movePointer(_ g: UIPanGestureRecognizer) {
        guard !dragging else { return }
        // The touch after a tap, moving: the button goes down where the
        // pointer is before it moves.
        if dragGesture == .doubleTap, g.state == .began || g.state == .changed {
            touchDown?.moved = true
            perform(tapDrag.moved())
        }
        let t = g.translation(in: self)
        g.setTranslation(.zero, in: self)
        pointer.move(by: CGSize(width: t.x, height: t.y), in: viewport)
        sendPointer()
    }

    @objc private func leftClick(_ g: UITapGestureRecognizer) {
        // Double-tap and drag tells taps itself, from the touches, in the
        // order they happen: this recogniser hears of a tap only once the
        // two-finger tap has failed, which for a quick double tap is after
        // the second touch has landed.
        guard g.state == .ended, !dragging, dragGesture != .doubleTap else { return }
        click(1)
    }

    /// Send what double-tap and drag decided.
    private func perform(_ action: TapDrag.Action?) {
        guard let action, let d = desktop() else { return }
        switch action {
        case .click:
            click(1)
        case .doubleClick:
            click(1)
            click(1)
        case .press:
            sendPointerPosition()
            d.pointerButton(button: 1, down: true)
        case .release:
            d.pointerButton(button: 1, down: false)
        }
    }

    /// Click when the double-tap window passes, if the tap's click is still
    /// owed then.
    private func scheduleOwedClick() {
        owedClick?.invalidate()
        guard let due = tapDrag.due else { return }
        let delay = max(due - ProcessInfo.processInfo.systemUptime, 0)
        owedClick = Timer.scheduledTimer(withTimeInterval: delay, repeats: false) { [weak self] _ in
            guard let self else { return }
            self.perform(self.tapDrag.expire(now: ProcessInfo.processInfo.systemUptime))
        }
    }

    // A touch that lands soon after a tap, and near it, is the one that
    // decides: a drag if it moves, a double-click if it taps.
    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        super.touchesBegan(touches, with: event)
        guard dragGesture == .doubleTap else { return }
        let fingers = event?.allTouches?.filter { $0.type == .direct } ?? touches
        if fingers.count > 1 {
            touchDown?.multi = true
            return
        }
        guard let touch = touches.first, touch.type == .direct else { return }
        touchDown = (moved: false, multi: false)
        perform(tapDrag.touchLanded(at: touch.location(in: self), time: touch.timestamp))
        scheduleOwedClick()
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        super.touchesEnded(touches, with: event)
        touchLifted(touches, event, cancelled: false)
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        super.touchesCancelled(touches, with: event)
        touchLifted(touches, event, cancelled: true)
    }

    /// The last finger lifted: a tap if it neither moved nor had company.
    private func touchLifted(_ touches: Set<UITouch>, _ event: UIEvent?, cancelled: Bool) {
        guard dragGesture == .doubleTap, let down = touchDown else { return }
        let stillDown = event?.allTouches?.contains {
            $0.type == .direct && !touches.contains($0) && $0.phase != .ended && $0.phase != .cancelled
        } ?? false
        guard !stillDown else { return }
        touchDown = nil
        if !cancelled, !down.moved, !down.multi, let touch = touches.first {
            perform(tapDrag.tapped(at: touch.location(in: self), time: touch.timestamp))
        } else {
            perform(tapDrag.lifted())
        }
        scheduleOwedClick()
    }

    @objc private func rightClick(_ g: UITapGestureRecognizer) {
        if g.state == .ended { click(3) }
    }

    @objc private func holdAndDrag(_ g: UILongPressGestureRecognizer) {
        let p = g.location(in: self)
        switch g.state {
        case .began:
            dragging = true
            lastLongPress = p
            // Held long enough to start a drag: say so.
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
            sendPointerPosition()
            desktop()?.pointerButton(button: 1, down: true)
        case .changed:
            pointer.move(by: CGSize(width: p.x - lastLongPress.x, height: p.y - lastLongPress.y), in: viewport)
            lastLongPress = p
            sendPointer()
        default:
            if dragging {
                desktop()?.pointerButton(button: 1, down: false)
            }
            dragging = false
        }
    }

    @objc private func twoFingerScroll(_ g: UIPanGestureRecognizer) {
        switch g.state {
        case .began:
            scroll.reset()
        case .changed:
            let t = g.translation(in: self)
            g.setTranslation(.zero, in: self)
            let detents = scroll.detents(for: t.y)
            if detents != 0 { desktop()?.scroll(dx: 0, dy: detents) }
        default:
            scroll.reset()
        }
    }

    @objc private func pinch(_ g: UIPinchGestureRecognizer) {
        let centre = g.location(in: self)
        switch g.state {
        case .began:
            lastPinchCentre = centre
        case .changed:
            viewport.pan(by: CGSize(width: centre.x - lastPinchCentre.x, height: centre.y - lastPinchCentre.y))
            viewport.zoom(by: g.scale, about: centre)
            g.scale = 1
            lastPinchCentre = centre
            renderer?.invalidate()
        default:
            break
        }
    }

    @objc private func hover(_ g: UIHoverGestureRecognizer) {
        guard g.state == .began || g.state == .changed else { return }
        pointer.place(at: viewport.toDesktop(g.location(in: self)), in: viewport.desktop)
        let (x, y) = pointer.wire
        desktop()?.pointerMove(x: x, y: y)
        renderer?.invalidate()
    }

    @objc private func pointerClick(_ g: UITapGestureRecognizer) {
        guard g.state == .ended else { return }
        hoverTo(g.location(in: self))
        click(1)
    }

    @objc private func pointerRightClick(_ g: UITapGestureRecognizer) {
        guard g.state == .ended else { return }
        hoverTo(g.location(in: self))
        click(3)
    }

    @objc private func pointerDrag(_ g: UIPanGestureRecognizer) {
        hoverTo(g.location(in: self))
        switch g.state {
        case .began: desktop()?.pointerButton(button: 1, down: true)
        case .changed: break
        default: desktop()?.pointerButton(button: 1, down: false)
        }
    }

    @objc private func pointerScroll(_ g: UIPanGestureRecognizer) {
        switch g.state {
        case .began:
            scroll.reset()
        case .changed:
            let t = g.translation(in: self)
            g.setTranslation(.zero, in: self)
            let detents = scroll.detents(for: t.y)
            if detents != 0 { desktop()?.scroll(dx: 0, dy: detents) }
        default:
            scroll.reset()
        }
    }

    private func hoverTo(_ p: CGPoint) {
        pointer.place(at: viewport.toDesktop(p), in: viewport.desktop)
        let (x, y) = pointer.wire
        desktop()?.pointerMove(x: x, y: y)
        renderer?.invalidate()
    }

    // MARK: Keyboard

    override var canBecomeFirstResponder: Bool { true }

    /// Show or hide the software keyboard.
    func toggleSoftwareKeyboard() {
        if keyboard.isFirstResponder {
            becomeFirstResponder()
        } else {
            keyboard.becomeFirstResponder()
        }
    }

    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        if !handle(presses, down: true) { super.pressesBegan(presses, with: event) }
    }

    override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        if !handle(presses, down: false) { super.pressesEnded(presses, with: event) }
    }

    override func pressesCancelled(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        if !handle(presses, down: false) { super.pressesCancelled(presses, with: event) }
    }

    /// Hardware keys, down and up as they happen. Returns whether any press
    /// was a key, so the rest go to UIKit.
    fileprivate func handle(_ presses: Set<UIPress>, down: Bool) -> Bool {
        var any = false
        for press in presses {
            guard let key = press.key, let desktop = desktop() else { continue }
            // The physical key goes too: Remote Desktop sends it, so Windows
            // applies its own layout, and a key with no keysym still counts.
            let keysym = KeyMapping.keysym(for: key)
            if keysym == nil && !desktop.isWindows() { continue }
            any = true
            desktop.keyUsage(usage: UInt32(key.keyCode.rawValue), keysym: keysym ?? 0, down: down)
        }
        return any
    }

    /// A key from the accessory bar: pressed and released, under whatever
    /// modifiers are latched.
    fileprivate func tap(_ keysym: UInt32) {
        guard let d = desktop() else { return }
        withLatched {
            d.key(keysym: keysym, down: true)
            d.key(keysym: keysym, down: false)
        }
    }

    /// Text from the software keyboard. Under a latched modifier each
    /// character is a key, so Ctrl then "c" is Ctrl+C; otherwise it is typed.
    fileprivate func type(_ text: String) {
        guard let d = desktop() else { return }
        if text == "\n" {
            tap(Keysym.returnKey)
        } else if latched.isEmpty {
            d.typeText(text: text)
        } else {
            for c in text {
                if let ks = keysymForCharacter(text: String(c)) { tap(ks) }
            }
        }
    }

    fileprivate func toggleLatch(_ modifier: UInt32) {
        if latched.contains(modifier) { latched.remove(modifier) } else { latched.insert(modifier) }
    }

    private func withLatched(_ body: () -> Void) {
        guard let d = desktop() else { return }
        let mods = latched.sorted()
        for m in mods { d.key(keysym: m, down: true) }
        body()
        for m in mods.reversed() { d.key(keysym: m, down: false) }
        if !mods.isEmpty { latched = [] }
    }
}

/// The software keyboard's input, kept apart from `DesktopView` so that
/// becoming first responder for a hardware keyboard does not raise the
/// software one on a phone.
private final class KeyboardProxy: UIView, UIKeyInput {
    weak var owner: DesktopView?
    let bar = AccessoryBar()

    override init(frame: CGRect) {
        super.init(frame: .zero)
        bar.proxy = self
    }

    required init?(coder: NSCoder) { fatalError("not used from a storyboard") }

    override var canBecomeFirstResponder: Bool { true }
    override var inputAccessoryView: UIView? { bar }

    var hasText: Bool { true }
    var autocorrectionType: UITextAutocorrectionType { get { .no } set {} }
    var autocapitalizationType: UITextAutocapitalizationType { get { .none } set {} }
    var spellCheckingType: UITextSpellCheckingType { get { .no } set {} }
    var smartQuotesType: UITextSmartQuotesType { get { .no } set {} }
    var smartDashesType: UITextSmartDashesType { get { .no } set {} }
    var keyboardType: UIKeyboardType { get { .asciiCapable } set {} }

    func insertText(_ text: String) { owner?.type(text) }
    func deleteBackward() { owner?.tap(Keysym.backspace) }

    // A hardware keyboard used while the software one is up still sends
    // real key presses.
    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        if owner?.handle(presses, down: true) != true { super.pressesBegan(presses, with: event) }
    }

    override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        if owner?.handle(presses, down: false) != true { super.pressesEnded(presses, with: event) }
    }

    fileprivate func tap(_ keysym: UInt32) { owner?.tap(keysym) }
    fileprivate func latch(_ keysym: UInt32) { owner?.toggleLatch(keysym) }
    fileprivate func dismiss() { owner?.becomeFirstResponder() }
}

/// The keys a phone keyboard has not got.
private final class AccessoryBar: UIInputView {
    weak var proxy: KeyboardProxy?
    private var modifierButtons: [UInt32: UIButton] = [:]

    init() {
        super.init(frame: CGRect(x: 0, y: 0, width: 0, height: 44), inputViewStyle: .keyboard)
        allowsSelfSizing = true
        let stack = UIStackView()
        stack.axis = .horizontal
        stack.spacing = 6
        stack.translatesAutoresizingMaskIntoConstraints = false
        let scroller = UIScrollView()
        scroller.showsHorizontalScrollIndicator = false
        scroller.translatesAutoresizingMaskIntoConstraints = false
        scroller.addSubview(stack)
        addSubview(scroller)
        NSLayoutConstraint.activate([
            scroller.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 6),
            scroller.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -6),
            scroller.topAnchor.constraint(equalTo: topAnchor, constant: 4),
            scroller.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -4),
            scroller.heightAnchor.constraint(equalToConstant: 36),
            stack.leadingAnchor.constraint(equalTo: scroller.contentLayoutGuide.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: scroller.contentLayoutGuide.trailingAnchor),
            stack.topAnchor.constraint(equalTo: scroller.contentLayoutGuide.topAnchor),
            stack.bottomAnchor.constraint(equalTo: scroller.contentLayoutGuide.bottomAnchor),
            stack.heightAnchor.constraint(equalTo: scroller.frameLayoutGuide.heightAnchor),
        ])

        func key(_ title: String, _ keysym: UInt32) -> UIButton {
            button(title) { [weak self] in self?.proxy?.tap(keysym) }
        }
        func modifier(_ title: String, _ keysym: UInt32) -> UIButton {
            let b = button(title) { [weak self] in self?.proxy?.latch(keysym) }
            modifierButtons[keysym] = b
            return b
        }
        stack.addArrangedSubview(key("esc", Keysym.escape))
        stack.addArrangedSubview(key("tab", Keysym.tab))
        stack.addArrangedSubview(modifier("ctrl", Keysym.controlL))
        stack.addArrangedSubview(modifier("alt", Keysym.altL))
        stack.addArrangedSubview(modifier("⌘", Keysym.superL))
        stack.addArrangedSubview(modifier("⇧", Keysym.shiftL))
        stack.addArrangedSubview(key("←", Keysym.left))
        stack.addArrangedSubview(key("↑", Keysym.up))
        stack.addArrangedSubview(key("↓", Keysym.down))
        stack.addArrangedSubview(key("→", Keysym.right))
        let fn = button("F1–F12") {}
        fn.menu = UIMenu(children: (1...12).map { n in
            UIAction(title: "F\(n)") { [weak self] _ in self?.proxy?.tap(Keysym.function(UInt32(n))) }
        })
        fn.showsMenuAsPrimaryAction = true
        stack.addArrangedSubview(fn)
        stack.addArrangedSubview(button("⌨︎↓") { [weak self] in self?.proxy?.dismiss() })
    }

    required init?(coder: NSCoder) { fatalError("not used from a storyboard") }

    func show(latched: Set<UInt32>) {
        for (keysym, b) in modifierButtons {
            b.configuration?.baseBackgroundColor = latched.contains(keysym) ? .tintColor : .secondarySystemFill
            b.configuration?.baseForegroundColor = latched.contains(keysym) ? .white : .label
        }
    }

    private func button(_ title: String, action: @escaping () -> Void) -> UIButton {
        var config = UIButton.Configuration.filled()
        config.title = title
        config.baseBackgroundColor = .secondarySystemFill
        config.baseForegroundColor = .label
        config.cornerStyle = .medium
        config.contentInsets = NSDirectionalEdgeInsets(top: 4, leading: 10, bottom: 4, trailing: 10)
        let b = UIButton(configuration: config, primaryAction: UIAction { _ in action() })
        b.titleLabel?.font = .monospacedSystemFont(ofSize: 15, weight: .medium)
        return b
    }
}
