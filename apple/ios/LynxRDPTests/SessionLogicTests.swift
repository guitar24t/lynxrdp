import XCTest
@testable import LynxRDP

final class ViewportTests: XCTestCase {
    func testFitsTheWholeDesktopCentred() {
        let v = Viewport(desktop: CGSize(width: 1280, height: 800), view: CGSize(width: 390, height: 844))
        XCTAssertEqual(v.zoom, 390.0 / 1280.0, accuracy: 0.0001)
        XCTAssertEqual(v.origin.x, 0, accuracy: 0.001)
        XCTAssertEqual(v.origin.y, (844 - 800 * v.zoom) / 2, accuracy: 0.001, "centred vertically")
    }

    func testZoomKeepsThePixelUnderThePinch() {
        var v = Viewport(desktop: CGSize(width: 1280, height: 800), view: CGSize(width: 844, height: 390))
        let point = CGPoint(x: 300, y: 200)
        let before = v.toDesktop(point)
        v.zoom(by: 2, about: point)
        let after = v.toDesktop(point)
        XCTAssertEqual(before.x, after.x, accuracy: 0.5)
        XCTAssertEqual(before.y, after.y, accuracy: 0.5)
    }

    func testZoomStaysBetweenFitAndTheMaximum() {
        var v = Viewport(desktop: CGSize(width: 1280, height: 800), view: CGSize(width: 844, height: 390))
        v.zoom(by: 0.1, about: .zero)
        XCTAssertEqual(v.zoom, v.fitZoom, accuracy: 0.0001)
        v.zoom(by: 1000, about: .zero)
        XCTAssertEqual(v.zoom, Viewport.maximumZoom, accuracy: 0.0001)
    }

    func testAPannedPictureNeverLeavesAGap() {
        var v = Viewport(desktop: CGSize(width: 1280, height: 800), view: CGSize(width: 844, height: 390))
        v.zoom(by: 3, about: CGPoint(x: 422, y: 195))
        v.pan(by: CGSize(width: 10_000, height: 10_000))
        XCTAssertEqual(v.origin, .zero, "pinned to the top-left edge")
        v.pan(by: CGSize(width: -100_000, height: -100_000))
        XCTAssertEqual(v.origin.x, 844 - 1280 * v.zoom, accuracy: 0.001)
        XCTAssertEqual(v.origin.y, 390 - 800 * v.zoom, accuracy: 0.001)
    }

    func testTheViewFollowsThePointerWhenZoomedIn() {
        var v = Viewport(desktop: CGSize(width: 1280, height: 800), view: CGSize(width: 844, height: 390))
        v.zoom(by: 4, about: .zero)
        let corner = CGPoint(x: 1279, y: 799)
        v.reveal(corner, margin: 40)
        let p = v.toView(corner)
        XCTAssertLessThanOrEqual(p.x, 844)
        XCTAssertLessThanOrEqual(p.y, 390)
    }

    func testAResizeKeepsAFittedViewFitted() {
        var v = Viewport(desktop: CGSize(width: 1280, height: 800), view: CGSize(width: 844, height: 390))
        v.resize(view: CGSize(width: 390, height: 844))
        XCTAssertTrue(v.isFitted)
        v.resize(desktop: CGSize(width: 1920, height: 1080))
        XCTAssertTrue(v.isFitted)
    }
}

final class PointerTests: XCTestCase {
    func testMovementIsFinerWhenZoomedIn() {
        var v = Viewport(desktop: CGSize(width: 1280, height: 800), view: CGSize(width: 640, height: 400))
        var p = TrackpadPointer(position: CGPoint(x: 100, y: 100))
        p.move(by: CGSize(width: 10, height: 0), in: v)
        let atFit = p.position.x - 100
        v.zoom(by: 4, about: .zero)
        p.position = CGPoint(x: 100, y: 100)
        p.move(by: CGSize(width: 10, height: 0), in: v)
        XCTAssertEqual(p.position.x - 100, atFit / 4, accuracy: 0.001)
    }

    func testThePointerStaysOnTheDesktop() {
        let v = Viewport(desktop: CGSize(width: 1280, height: 800), view: CGSize(width: 640, height: 400))
        var p = TrackpadPointer()
        p.move(by: CGSize(width: -500, height: -500), in: v)
        XCTAssertEqual(p.position, .zero)
        p.move(by: CGSize(width: 100_000, height: 100_000), in: v)
        XCTAssertEqual(p.position, CGPoint(x: 1279, y: 799))
        XCTAssertEqual(p.wire.0, 1279)
        XCTAssertEqual(p.wire.1, 799)
    }

    func testScrollingCarriesPartDetentsOver() {
        var s = ScrollCarry()
        XCTAssertEqual(s.detents(for: -10), 0, "less than a detent")
        XCTAssertEqual(s.detents(for: -20), 1, "dragging up scrolls down, once there is enough")
        // 6 points are left over from the 30 dragged so far; 54 more the
        // other way makes -48, exactly two detents up.
        XCTAssertEqual(s.detents(for: 54), -2)
        s.reset()
        XCTAssertEqual(s.detents(for: -23), 0)
    }
}

final class KeyMappingTests: XCTestCase {
    func testACharacterKeyFollowsTheLayout() {
        // HID 0x04 is the key labelled A on a US keyboard; on an AZERTY one
        // it types "q", and "q" is what must be sent.
        XCTAssertEqual(KeyMapping.keysym(usage: 0x04, character: "q"), UInt32(Character("q").asciiValue!))
        XCTAssertEqual(KeyMapping.keysym(usage: 0x04, character: "a"), 0x61)
    }

    func testKeysWithNoCharacterGoByTheirUsage() {
        XCTAssertEqual(KeyMapping.keysym(usage: 0x28, character: "\r"), Keysym.returnKey)
        XCTAssertEqual(KeyMapping.keysym(usage: 0x29, character: "\u{1b}"), Keysym.escape)
        XCTAssertEqual(KeyMapping.keysym(usage: 0x52, character: "UIKeyInputUpArrow"), Keysym.up)
        XCTAssertEqual(KeyMapping.keysym(usage: 0x3A, character: ""), Keysym.function(1))
        XCTAssertEqual(KeyMapping.keysym(usage: 0xE0, character: ""), Keysym.controlL)
        XCTAssertEqual(KeyMapping.keysym(usage: 0xE3, character: ""), Keysym.superL)
    }

    func testANonAsciiCharacterIsSentAsItself() {
        XCTAssertEqual(KeyMapping.keysym(usage: 0x34, character: "é"), 0xe9)
    }
}

final class ConnectionTests: XCTestCase {
    func testWhatIsMissingIsSaid() {
        var c = Connection()
        XCTAssertEqual(c.problem, "Enter the host.")
        c.host = "desk"
        XCTAssertEqual(c.problem, "Enter the user name.")
        c.user = "alice"
        XCTAssertNil(c.problem)
        c.width = 1024
        XCTAssertNotNil(c.problem, "a width needs a height")
        c.height = 300
        XCTAssertNotNil(c.problem, "too small")
        c.height = 768
        XCTAssertNil(c.problem)
    }

    func testAVncConnectionNeedsAnAccountOnlyForSSH() {
        var c = Connection()
        c.kind = .vnc
        c.host = "mac.local"
        XCTAssertNil(c.problem, "a Mac's account is asked for when needed")
        XCTAssertFalse(c.usesSSH)
        c.throughSSH = true
        XCTAssertTrue(c.usesSSH)
        XCTAssertEqual(c.problem, "Enter the user name.", "SSH needs one")
        c.rememberPassword = true
        XCTAssertTrue(c.remembersPassword)
        c.kind = .lynx
        XCTAssertFalse(c.remembersPassword, "a LynxRDP connection has no password to keep")
    }

    func testAConnectionSavedBeforeVncReadsAsItWas() throws {
        let id = UUID()
        let json = #"{"id":"\#(id.uuidString)","kind":"windows","host":"pc","user":"rob","rememberPassword":true}"#
        let c = try JSONDecoder().decode(Connection.self, from: Data(json.utf8))
        XCTAssertEqual(c.kind, .windows)
        XCTAssertNil(c.vncPort)
        XCTAssertFalse(c.throughSSH)
        XCTAssertTrue(c.remembersPassword)
    }

    func testATerminalIsAnSSHConnectionAndKeepsItsRtermChoice() throws {
        var c = Connection()
        c.kind = .terminal
        c.host = "box"
        XCTAssertTrue(c.usesSSH)
        XCTAssertEqual(c.problem, "Enter the user name.")
        c.user = "rob"
        c.useRterm = true
        XCTAssertNil(c.problem)
        let again = try JSONDecoder().decode(Connection.self, from: JSONEncoder().encode(c))
        XCTAssertEqual(again, c)
        // Saved before terminals: no rterm.
        let json = #"{"id":"\#(UUID().uuidString)","kind":"terminal","host":"box","user":"rob"}"#
        XCTAssertFalse(try JSONDecoder().decode(Connection.self, from: Data(json.utf8)).useRterm)
    }

    func testATerminalSaysHowItEndedAsASentence() {
        XCTAssertEqual(TerminalModel.sentence("Terminal closed: the shell ended."), "The shell ended.")
        XCTAssertEqual(
            TerminalModel.sentence("Terminal closed: detached from the rterm session main, which goes on running on box."),
            "Detached from the rterm session main, which goes on running on box.")
        XCTAssertEqual(TerminalModel.sentence("The connection was lost."), "The connection was lost.")
    }

    func testAnRtermSessionIsDescribedByWhatItHas() {
        let s = RtermSession(name: "main", status: "detached", age: "3h", size: "120x30", title: "vim")
        XCTAssertEqual(TerminalModel.detail(s), "3h · 120x30 · vim")
        let bare = RtermSession(name: "x", status: "attached", age: "1m", size: "", title: "")
        XCTAssertEqual(TerminalModel.detail(bare), "1m")
        XCTAssertNil(rtermNameProblem(name: "build-2"))
        XCTAssertNotNil(rtermNameProblem(name: "two words"))
    }

    func testConnectionsSurviveARestart() throws {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString + ".json")
        defer { try? FileManager.default.removeItem(at: url) }
        let store = ConnectionStore(url: url)
        var c = Connection()
        c.host = "desk"
        c.user = "alice"
        c.sshOptions = ["ProxyJump=bastion"]
        store.save(c)
        let again = ConnectionStore(url: url)
        XCTAssertEqual(again.connections, [c])
        again.delete(c.id)
        XCTAssertTrue(ConnectionStore(url: url).connections.isEmpty)
    }
}

final class DragGestureTests: XCTestCase {
    func testDoubleTapIsTheDragUntilAnotherIsChosen() {
        let defaults = UserDefaults(suiteName: "drag-\(UUID().uuidString)")!
        XCTAssertEqual(DragGesture.current(defaults), .doubleTap)
        defaults.set(DragGesture.hold.rawValue, forKey: DragGesture.key)
        XCTAssertEqual(DragGesture.current(defaults), .hold)
        defaults.set("something else", forKey: DragGesture.key)
        XCTAssertEqual(DragGesture.current(defaults), .doubleTap, "an unknown value is the default")
    }

    func testATapClicksOnlyOnceTheDoubleTapWindowHasPassed() {
        var drag = TapDrag()
        XCTAssertNil(drag.tapped(at: CGPoint(x: 100, y: 100), time: 10), "held back")
        XCTAssertEqual(drag.due ?? 0, 10.35, accuracy: 0.001)
        XCTAssertNil(drag.expire(now: 10.2), "not yet")
        XCTAssertEqual(drag.expire(now: 10.36), .click)
        XCTAssertNil(drag.expire(now: 11), "once")
        XCTAssertNil(drag.due)
    }

    func testTapThenTouchAndMoveIsADragWithNoClickBeforeIt() {
        // The bug this guards: a click, then the button down within the
        // double-click time, and a Mac's title bar zoomed instead of moving.
        var drag = TapDrag()
        XCTAssertNil(drag.tapped(at: CGPoint(x: 100, y: 100), time: 10))
        XCTAssertNil(drag.touchLanded(at: CGPoint(x: 120, y: 110), time: 10.2))
        XCTAssertNil(drag.due, "nothing owed while the second touch decides")
        XCTAssertEqual(drag.moved(), .press)
        XCTAssertTrue(drag.isDragging)
        XCTAssertNil(drag.moved(), "once")
        XCTAssertNil(drag.tapped(at: CGPoint(x: 125, y: 110), time: 10.5), "a small drag UIKit also calls a tap")
        XCTAssertEqual(drag.lifted(), .release)
        XCTAssertNil(drag.expire(now: 20), "and no click afterwards")
        XCTAssertFalse(drag.isDragging)
    }

    func testTwoTapsAreADoubleClick() {
        var drag = TapDrag()
        XCTAssertNil(drag.tapped(at: CGPoint(x: 100, y: 100), time: 10))
        XCTAssertNil(drag.touchLanded(at: CGPoint(x: 102, y: 101), time: 10.15))
        XCTAssertEqual(drag.tapped(at: CGPoint(x: 102, y: 101), time: 10.2), .doubleClick)
        XCTAssertNil(drag.lifted(), "the lift the tap recogniser already heard")
        XCTAssertNil(drag.expire(now: 20))
    }

    func testATouchTooLateOrTooFarIsNotTheSecondOfATap() {
        var drag = TapDrag()
        XCTAssertNil(drag.tapped(at: CGPoint(x: 100, y: 100), time: 10))
        XCTAssertEqual(drag.touchLanded(at: CGPoint(x: 100, y: 100), time: 10.5), .click, "too late: the click first")
        XCTAssertNil(drag.moved(), "then just a pointer move")
        XCTAssertNil(drag.lifted())
        XCTAssertNil(drag.tapped(at: CGPoint(x: 100, y: 100), time: 20))
        XCTAssertEqual(drag.touchLanded(at: CGPoint(x: 200, y: 100), time: 20.1), .click, "too far")
        XCTAssertNil(drag.touchLanded(at: .zero, time: 30), "no tap before it")
    }

    func testASecondTouchThatNeitherMovesNorTapsStillClicksOnce() {
        var drag = TapDrag()
        XCTAssertNil(drag.tapped(at: CGPoint(x: 100, y: 100), time: 10))
        XCTAssertNil(drag.touchLanded(at: CGPoint(x: 100, y: 100), time: 10.1))
        XCTAssertEqual(drag.lifted(), .click)
        XCTAssertNil(drag.expire(now: 20))
    }
}

final class PointerSizeTests: XCTestCase {
    func testALynxDesktopsPointerIsAPointAPixelUntilZoomedIn() {
        XCTAssertEqual(Renderer.pointerPointsPerPixel(zoom: 0.31, desktopScale: 100), 1)
        XCTAssertEqual(Renderer.pointerPointsPerPixel(zoom: 2, desktopScale: 100), 2)
    }

    func testWindowsScalingIsUndoneSoItsPointerIsTheSizeTheMacShows() {
        // A phone shows a 200% desktop at a third of a point a pixel; the
        // 64-pixel pointer is 32 points, not 64.
        XCTAssertEqual(Renderer.pointerPointsPerPixel(zoom: 1.0 / 3, desktopScale: 200), 0.5)
        XCTAssertEqual(Renderer.pointerPointsPerPixel(zoom: 0.5, desktopScale: 150), Float(2.0 / 3), accuracy: 0.0001)
        // Zoomed in, it grows with the desktop.
        XCTAssertEqual(Renderer.pointerPointsPerPixel(zoom: 1.5, desktopScale: 200), 1.5)
    }
}

final class WindowsDesktopTests: XCTestCase {
    func testAnIPadGetsItsPixelsAtItsOwnScale() {
        let d = WindowsDesktop.size(points: CGSize(width: 1180, height: 820), scale: 2, pad: true)
        XCTAssertEqual(d.width, 2360)
        XCTAssertEqual(d.height, 1640)
        XCTAssertEqual(d.scale, 200)
    }

    func testAPhoneFollowsItsOrientationAtTwoThirdsOfItsScale() {
        let landscape = WindowsDesktop.size(points: CGSize(width: 874, height: 402), scale: 3, pad: false)
        XCTAssertEqual(landscape.width, 2622)
        XCTAssertEqual(landscape.height, 1206)
        XCTAssertEqual(landscape.scale, 200, "a 3x phone: about 1311 by 603 at 200%")
        let portrait = WindowsDesktop.size(points: CGSize(width: 402, height: 874), scale: 3, pad: false)
        XCTAssertEqual(portrait.width, 1206)
        XCTAssertEqual(portrait.height, 2622)
        let older = WindowsDesktop.size(points: CGSize(width: 667, height: 375), scale: 2, pad: false)
        XCTAssertEqual(older.scale, 125, "a 2x phone, at the nearest step to 133%")
    }

    func testAWidthIsEvenAndWithinWindowsLimits() {
        let d = WindowsDesktop.size(points: CGSize(width: 500.5, height: 50), scale: 1, pad: true)
        XCTAssertEqual(d.width % 2, 0)
        XCTAssertEqual(d.height, 200, "at least 200")
    }
}
