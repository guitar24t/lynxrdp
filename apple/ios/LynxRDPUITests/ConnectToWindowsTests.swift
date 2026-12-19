import XCTest

/// The app, end to end, against a Remote Desktop server: add a Windows
/// connection, trust the computer's certificate, give the password, see the
/// desktop, turn the phone and have the desktop follow, disconnect.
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
        let windows = app.buttons["Windows Remote Desktop"]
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

        // The desktop follows the screen round.
        XCUIDevice.shared.orientation = .landscapeLeft
        sleep(4)
        XCTAssertFalse(app.staticTexts["Disconnected"].exists, "still connected after turning")
        save("3-landscape", shots)

        XCTAssertTrue(app.buttons["Send Ctrl+Alt+Del"].exists, "a Windows session offers Ctrl+Alt+Del")
        app.buttons["Disconnect"].tap()
        XCTAssertTrue(row.waitForExistence(timeout: 10), "back at the list")
        XCUIDevice.shared.orientation = .portrait
    }

    private func type(_ text: String, into field: XCUIElement) {
        XCTAssertTrue(field.waitForExistence(timeout: 5), "\(field) exists")
        field.tap()
        field.typeText(text)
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
