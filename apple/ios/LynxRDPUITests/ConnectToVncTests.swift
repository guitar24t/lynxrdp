import XCTest

/// The app, end to end, against a VNC server that is a Mac: add a VNC
/// connection, give the Mac's account and password, see the desktop, turn
/// the phone, disconnect.
///
/// Run by `test-vnc-server.sh`, which starts LynxRDP's VNC test server on
/// this Mac as a Mac -- Apple's sign-in, the account rob, a test pattern
/// with a green 32-pixel pointer -- and checks afterwards, from its log,
/// that the client signed in as rob and never asked a Mac's screen to
/// change size. Skips without `LYNXRDP_TEST_VNC_PORT`, as on CI.
/// The setting's key, as the app keeps it (`DragGesture.key`).
private enum DragSetting {
    static let key = "dragGesture"
}

final class ConnectToVncTests: XCTestCase {
    func testSignsInToAMacShowsItsScreenAndDisconnects() throws {
        let env = ProcessInfo.processInfo.environment
        guard let port = env["LYNXRDP_TEST_VNC_PORT"] else {
            throw XCTSkip("LYNXRDP_TEST_VNC_PORT names a VNC server on this Mac: see test-vnc-server.sh")
        }
        let shots = env["LYNXRDP_TEST_SCREENSHOTS"]
        continueAfterFailure = false
        XCUIDevice.shared.orientation = .portrait
        let app = XCUIApplication()
        app.launchEnvironment["LYNXRDP_DATA_DIR"] = "uitest-\(UUID().uuidString)"
        // XCTest touches again about half a second after a tap; a person, in
        // a third of that. Wide enough for XCTest, for the drag below.
        app.launchEnvironment["LYNXRDP_DOUBLE_TAP_WINDOW"] = "1.5"
        // This test's drag, whatever Settings were left at.
        app.launchArguments += ["-\(DragSetting.key)", "doubleTap"]
        app.launch()

        app.buttons["Add a connection"].tap()
        let vnc = app.buttons["VNC"]
        XCTAssertTrue(vnc.waitForExistence(timeout: 5))
        vnc.tap()
        type("127.0.0.1", into: app.textFields["host"])
        type(port, into: app.textFields["vncPort"])
        app.navigationBars.buttons["Save"].tap()
        let row = app.buttons.containing(NSPredicate(format: "label CONTAINS '127.0.0.1'")).firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: 5), "the saved connection is listed")
        row.tap()

        // A Mac: its account and password, both asked for, since the
        // connection named no account.
        let account = app.textFields["vnc-account"]
        XCTAssertTrue(account.waitForExistence(timeout: 30), "asked for the Mac's account")
        account.tap()
        account.typeText("rob")
        let password = app.secureTextFields["vnc-password"]
        password.tap()
        password.typeText("pass")
        save("1-mac-password", shots)
        app.buttons["Sign In"].tap()

        let connecting = app.staticTexts.containing(NSPredicate(format: "label BEGINSWITH 'Connecting to'")).firstMatch
        wait(for: [expectation(for: NSPredicate(format: "exists == false"), evaluatedWith: connecting)], timeout: 60)
        XCTAssertFalse(app.staticTexts["Disconnected"].exists, "the session did not fail")
        dismissSavePassword(app)
        sleep(2)
        save("2-portrait", shots)

        // The Mac's pointer, a green square of 32 pixels at a Mac's 100%:
        // 32 points across on any phone.
        let expected = 32 * UIScreen.main.scale
        let width = CGFloat(Self.greenWidth(XCUIScreen.main.screenshot()))
        XCTAssertEqual(width, expected, accuracy: 4, "the pointer is \(width) pixels across")

        // Tap, then touch again and move: a drag, the button held from the
        // second touch until it lifts. The script finds it in the server's
        // log.
        let here = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.55))
        here.tap()
        here.press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.75, dy: 0.55)))
        sleep(2)
        // Two quick taps: a double-click, its two clicks together. Then one
        // tap: a click, once the double-tap window has passed. The script
        // checks the server saw no click just before the drag -- which would
        // have made it a double-click, and a Mac's title bar zoom -- and then
        // these.
        here.doubleTap()
        sleep(3)
        here.tap()
        sleep(3)

        // A Mac's screen stays its own size, zoomed to fit the phone turned.
        XCUIDevice.shared.orientation = .landscapeLeft
        sleep(3)
        XCTAssertFalse(app.staticTexts["Disconnected"].exists, "still connected after turning")
        save("3-landscape", shots)

        XCTAssertFalse(app.buttons["Send Ctrl+Alt+Del"].exists, "a Mac has no Ctrl+Alt+Del")
        app.buttons["Disconnect"].tap()
        XCTAssertTrue(row.waitForExistence(timeout: 10), "back at the list")
        XCUIDevice.shared.orientation = .portrait
    }

    /// Press and hold, then drag, as chosen in Settings; then Settings put
    /// back as they were. The script finds the drag in the server's log.
    func testPressAndHoldDragsWhenChosenInSettings() throws {
        let env = ProcessInfo.processInfo.environment
        guard let port = env["LYNXRDP_TEST_VNC_PORT"] else {
            throw XCTSkip("LYNXRDP_TEST_VNC_PORT names a VNC server on this Mac: see test-vnc-server.sh")
        }
        continueAfterFailure = false
        XCUIDevice.shared.orientation = .portrait
        let app = XCUIApplication()
        app.launchEnvironment["LYNXRDP_DATA_DIR"] = "uitest-\(UUID().uuidString)"
        app.launch()

        choose("Press and hold, then drag", in: app)
        app.buttons["Add a connection"].tap()
        let vnc = app.buttons["VNC"]
        XCTAssertTrue(vnc.waitForExistence(timeout: 5))
        vnc.tap()
        type("127.0.0.1", into: app.textFields["host"])
        type("rob", into: app.textFields["user"])
        type(port, into: app.textFields["vncPort"])
        app.navigationBars.buttons["Save"].tap()
        let row = app.buttons.containing(NSPredicate(format: "label CONTAINS '127.0.0.1'")).firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: 5))
        row.tap()
        let password = app.secureTextFields["vnc-password"]
        XCTAssertTrue(password.waitForExistence(timeout: 30), "asked for the Mac's password")
        password.tap()
        password.typeText("pass")
        app.buttons["Sign In"].tap()
        let connecting = app.staticTexts.containing(NSPredicate(format: "label BEGINSWITH 'Connecting to'")).firstMatch
        wait(for: [expectation(for: NSPredicate(format: "exists == false"), evaluatedWith: connecting)], timeout: 60)
        dismissSavePassword(app)
        sleep(1)

        let here = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.55))
        here.press(forDuration: 0.8, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.25, dy: 0.55)))
        sleep(1)
        app.buttons["Disconnect"].tap()
        XCTAssertTrue(row.waitForExistence(timeout: 10), "back at the list")
        choose("Double-tap and drag", in: app)
    }

    /// iOS offers to save an account and password typed together, in its
    /// own sheet; that is the user's to choose, and not these tests'. It
    /// can come several seconds after signing in, and a check made while it
    /// covers the screen sees the desktop through it, so it is waited for
    /// long enough, and waited out until it has gone.
    private func dismissSavePassword(_ app: XCUIApplication) {
        let notNow = app.buttons["Not Now"]
        guard notNow.waitForExistence(timeout: 12) else { return }
        // A tap while it is still sliding in can miss it, so again until it
        // has gone.
        for _ in 0..<5 where notNow.exists {
            notNow.tap()
            let gone = XCTNSPredicateExpectation(predicate: NSPredicate(format: "exists == false"), object: notNow)
            if XCTWaiter().wait(for: [gone], timeout: 3) == .completed { return }
        }
        XCTAssertFalse(notNow.exists, "iOS's Save Password sheet went away")
    }

    /// A Mac sends no pointer shape: the app's arrow stands in, at the
    /// pointer, so it can be found and moved.
    func testAMacThatSendsNoPointerShowsAnArrow() throws {
        let env = ProcessInfo.processInfo.environment
        guard let port = env["LYNXRDP_TEST_VNC_NO_POINTER_PORT"] else {
            throw XCTSkip("LYNXRDP_TEST_VNC_NO_POINTER_PORT names a VNC server that sends no pointer: see test-vnc-server.sh")
        }
        continueAfterFailure = false
        XCUIDevice.shared.orientation = .portrait
        let app = XCUIApplication()
        app.launchEnvironment["LYNXRDP_DATA_DIR"] = "uitest-\(UUID().uuidString)"
        app.launch()
        app.buttons["Add a connection"].tap()
        let vnc = app.buttons["VNC"]
        XCTAssertTrue(vnc.waitForExistence(timeout: 5))
        vnc.tap()
        type("127.0.0.1", into: app.textFields["host"])
        type("rob", into: app.textFields["user"])
        type(port, into: app.textFields["vncPort"])
        app.navigationBars.buttons["Save"].tap()
        let row = app.buttons.containing(NSPredicate(format: "label CONTAINS '127.0.0.1'")).firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: 5))
        row.tap()
        let password = app.secureTextFields["vnc-password"]
        XCTAssertTrue(password.waitForExistence(timeout: 30), "asked for the Mac's password")
        password.tap()
        password.typeText("pass")
        app.buttons["Sign In"].tap()
        let connecting = app.staticTexts.containing(NSPredicate(format: "label BEGINSWITH 'Connecting to'")).firstMatch
        wait(for: [expectation(for: NSPredicate(format: "exists == false"), evaluatedWith: connecting)], timeout: 60)
        dismissSavePassword(app)
        sleep(2)
        let shot = XCUIScreen.main.screenshot()
        if let dir = ProcessInfo.processInfo.environment["LYNXRDP_TEST_SCREENSHOTS"] {
            try? shot.pngRepresentation.write(to: URL(fileURLWithPath: dir).appendingPathComponent("4-no-pointer.png"))
        }
        // The pointer starts in the middle of the desktop, which is in the
        // middle of the screen; the arrow's black outline runs down and to
        // the right of it, where the picture has no black at all.
        let black = Self.blackPixels(shot, nearCentre: 20 * UIScreen.main.scale)
        XCTAssertGreaterThan(black, 20, "an arrow at the pointer (\(black) black pixels)")
        app.buttons["Disconnect"].tap()
        XCTAssertTrue(row.waitForExistence(timeout: 10), "back at the list")
    }

    /// Black pixels in the square of side `2 * reach` beside the screen's
    /// centre, down and to the right of it.
    private static func blackPixels(_ shot: XCUIScreenshot, nearCentre reach: CGFloat) -> Int {
        guard let image = shot.image.cgImage else { return 0 }
        let (w, h) = (image.width, image.height)
        var pixels = [UInt8](repeating: 0, count: w * h * 4)
        let drawn = pixels.withUnsafeMutableBytes { raw -> Bool in
            guard let context = CGContext(
                data: raw.baseAddress, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                space: CGColorSpaceCreateDeviceRGB(),
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return false }
            context.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
            return true
        }
        guard drawn else { return 0 }
        let (cx, cy, r) = (w / 2, h / 2, Int(reach * 2))
        var count = 0
        for y in max(0, cy - 4)..<min(h, cy + r) {
            for x in max(0, cx - 4)..<min(w, cx + r) {
                let i = (y * w + x) * 4
                if pixels[i] < 40 && pixels[i + 1] < 40 && pixels[i + 2] < 40 { count += 1 }
            }
        }
        return count
    }

    /// Pick how touch drags, in Settings.
    private func choose(_ drag: String, in app: XCUIApplication) {
        app.buttons["settings"].tap()
        let picker = app.buttons["drag-gesture"]
        XCTAssertTrue(picker.waitForExistence(timeout: 5), "Settings has the drag choice")
        picker.tap()
        let option = app.buttons[drag]
        XCTAssertTrue(option.waitForExistence(timeout: 5), "\(drag) is offered")
        option.tap()
        XCTAssertTrue(app.staticTexts[drag].waitForExistence(timeout: 5), "\(drag) is chosen")
        app.navigationBars.buttons["Done"].tap()
    }

    private func type(_ text: String, into field: XCUIElement) {
        XCTAssertTrue(field.waitForExistence(timeout: 5), "\(field) exists")
        field.tap()
        field.typeText(text)
    }

    /// How many pixels across the screen's pure green is: the pointer.
    private static func greenWidth(_ shot: XCUIScreenshot) -> Int {
        guard let image = shot.image.cgImage else { return 0 }
        let (w, h) = (image.width, image.height)
        var pixels = [UInt8](repeating: 0, count: w * h * 4)
        let drawn = pixels.withUnsafeMutableBytes { raw -> Bool in
            guard let context = CGContext(
                data: raw.baseAddress, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                space: CGColorSpaceCreateDeviceRGB(),
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return false }
            context.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
            return true
        }
        guard drawn else { return 0 }
        var (left, right) = (w, -1)
        for y in 0..<h {
            for x in 0..<w {
                let i = (y * w + x) * 4
                if pixels[i] < 100 && pixels[i + 1] > 180 && pixels[i + 2] < 100 {
                    left = min(left, x)
                    right = max(right, x)
                }
            }
        }
        return right < left ? 0 : right - left + 1
    }

    private func save(_ name: String, _ dir: String?) {
        let shot = XCUIScreen.main.screenshot()
        let attachment = XCTAttachment(screenshot: shot)
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
        if let dir {
            try? shot.pngRepresentation.write(to: URL(fileURLWithPath: dir).appendingPathComponent("\(name).png"))
        }
    }
}
