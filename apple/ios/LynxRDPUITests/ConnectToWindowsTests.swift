import XCTest

/// The app, end to end, against a Remote Desktop server: add a Windows
/// connection, trust the computer's certificate, give the password, see the
/// desktop, have the keyboard go over it, turn the phone and have the
/// desktop follow, disconnect.
///
/// Run by `test-rdp-server.sh`, which starts IronRDP's test server on the
/// Mac (a test pattern: the left half red, the right half blue) and checks
/// afterwards, from the server's log, that the desktop was asked for at each
/// orientation's size. Skips without `LYNXRDP_TEST_RDP_PORT`, as on CI.
final class ConnectToWindowsTests: XCTestCase {
    func testConnectsShowsTheDesktopFollowsTheScreenAndDisconnects() throws {
        let env = ProcessInfo.processInfo.environment
        guard let port = env["LYNXRDP_TEST_RDP_PORT"] else {
            throw XCTSkip("LYNXRDP_TEST_RDP_PORT names a Remote Desktop server on this Mac: see test-rdp-server.sh")
        }
        let shots = env["LYNXRDP_TEST_SCREENSHOTS"]
        continueAfterFailure = false
        XCUIDevice.shared.orientation = .portrait
        let app = XCUIApplication()
        app.launchEnvironment["LYNXRDP_DATA_DIR"] = "uitest-\(UUID().uuidString)"
        app.launch()

        app.buttons["Add a connection"].tap()
        let windows = app.buttons["Windows"]
        XCTAssertTrue(windows.waitForExistence(timeout: 5))
        windows.tap()
        type("127.0.0.1", into: app.textFields["host"])
        type("user", into: app.textFields["user"])
        type(port, into: app.textFields["rdpPort"])
        app.navigationBars.buttons["Save"].tap()
        let row = app.buttons.containing(NSPredicate(format: "label CONTAINS '127.0.0.1'")).firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: 5), "the saved connection is listed")
        row.tap()

        // A computer this app has never seen: its certificate, then a choice.
        let trust = app.buttons["Trust"]
        XCTAssertTrue(trust.waitForExistence(timeout: 30), "asked to trust the computer's certificate")
        let thumbprint = app.staticTexts["thumbprint"]
        XCTAssertTrue(thumbprint.exists, "the thumbprint is shown, to compare on the computer")
        XCTAssertEqual(thumbprint.label.count, 40, thumbprint.label)
        save("1-certificate", shots)
        trust.tap()

        // Then the password: after the certificate, never before.
        let password = app.secureTextFields["windows-password"]
        XCTAssertTrue(password.waitForExistence(timeout: 30), "asked for the Windows password")
        password.tap()
        password.typeText("pass")
        app.buttons["Sign In"].tap()

        let connecting = app.staticTexts.containing(NSPredicate(format: "label BEGINSWITH 'Connecting to'")).firstMatch
        wait(for: [expectation(for: NSPredicate(format: "exists == false"), evaluatedWith: connecting)], timeout: 60)
        XCTAssertFalse(app.staticTexts["Disconnected"].exists, "the session did not fail")
        sleep(3)
        save("2-portrait", shots)

        // The pointer: the server's is a green square of 64 pixels, the size
        // Windows sends at 200%, which this phone's desktop is at. Undoing
        // that, it is drawn as 32 points, the size the Mac shows it -- not
        // as 64, a point for each pixel, twice the size it should be.
        let expected = 32 * UIScreen.main.scale
        let width = CGFloat(Self.greenWidth(XCUIScreen.main.screenshot()))
        XCTAssertEqual(width, expected, accuracy: 4, "the pointer is \(width) pixels across")

        // The keyboard goes over the desktop, which keeps its size: the
        // script finds no other size asked for in the server's log.
        showAndHideKeyboard(app, "3-portrait-keyboard", shots)

        // The desktop follows the screen round.
        XCUIDevice.shared.orientation = .landscapeLeft
        sleep(4)
        XCTAssertFalse(app.staticTexts["Disconnected"].exists, "still connected after turning")
        save("4-landscape", shots)
        showAndHideKeyboard(app, "5-landscape-keyboard", shots)

        XCTAssertTrue(app.buttons["Send Ctrl+Alt+Del"].exists, "a Windows session offers Ctrl+Alt+Del")
        app.buttons["Disconnect"].tap()
        XCTAssertTrue(row.waitForExistence(timeout: 10), "back at the list")
        XCUIDevice.shared.orientation = .portrait
    }

    /// Bring the software keyboard up and put it away, staying longer each
    /// way than the app waits before it asks for another desktop size.
    private func showAndHideKeyboard(_ app: XCUIApplication, _ name: String, _ shots: String?) {
        let toggle = app.buttons["Keyboard"]
        toggle.tap()
        let keyboard = app.keyboards.firstMatch
        XCTAssertTrue(keyboard.waitForExistence(timeout: 5), "the keyboard is up")
        sleep(3)
        save(name, shots)
        toggle.tap()
        wait(for: [expectation(for: NSPredicate(format: "exists == false"), evaluatedWith: keyboard)], timeout: 5)
        sleep(2)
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
