import XCTest

/// The app, end to end, against a real LynxRDP server: add a connection,
/// trust the new host, give the password, see the desktop, move the
/// pointer, disconnect.
///
/// Needs a server, so it is told which one through the environment and
/// skips without it (CI has none). See README.md beside this file.
final class ConnectToServerTests: XCTestCase {
    private struct Server {
        let host: String
        let port: String
        let user: String
        let password: String
        /// Where to write screenshots, if anywhere.
        let shots: String?
        /// The server's host key fingerprint, `SHA256:...`, to check the one
        /// shown against.
        let fingerprint: String?
    }

    private func server() throws -> Server {
        let env = ProcessInfo.processInfo.environment
        guard let host = env["LYNXRDP_TEST_HOST"], let user = env["LYNXRDP_TEST_USER"],
              let password = env["LYNXRDP_TEST_PASSWORD"] else {
            throw XCTSkip("LYNXRDP_TEST_HOST, LYNXRDP_TEST_USER and LYNXRDP_TEST_PASSWORD name a server to test against")
        }
        return Server(host: host, port: env["LYNXRDP_TEST_PORT"] ?? "", user: user,
                      password: password, shots: env["LYNXRDP_TEST_SCREENSHOTS"],
                      fingerprint: env["LYNXRDP_TEST_FINGERPRINT"])
    }

    func testConnectsShowsTheDesktopAndDisconnects() throws {
        let server = try server()
        continueAfterFailure = false
        let app = XCUIApplication()
        // A fresh, empty app every run: no saved connection, no known host.
        app.launchEnvironment["LYNXRDP_DATA_DIR"] = "uitest-\(UUID().uuidString)"
        app.launch()

        app.buttons["Add a connection"].tap()
        type(server.host, into: app.textFields["host"])
        type(server.user, into: app.textFields["user"])
        if !server.port.isEmpty {
            type(server.port, into: app.textFields["sshPort"])
        }
        app.navigationBars.buttons["Save"].tap()

        let row = app.buttons.containing(NSPredicate(format: "label CONTAINS %@", server.host)).firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: 5), "the saved connection is listed")
        row.tap()

        // A host this app has never seen: its fingerprint, then a choice.
        let trust = app.buttons["Trust"]
        XCTAssertTrue(trust.waitForExistence(timeout: 30), "asked to trust the new host")
        let shown = app.staticTexts["fingerprint"]
        XCTAssertTrue(shown.exists, "the fingerprint is shown")
        XCTAssertTrue(shown.label.hasPrefix("SHA256:"), shown.label)
        if let expected = server.fingerprint {
            XCTAssertEqual(shown.label, expected, "the fingerprint shown is the server's")
        }
        save(app, "1-trust", server)
        trust.tap()

        let password = app.secureTextFields["Answer"]
        XCTAssertTrue(password.waitForExistence(timeout: 30), "asked for the password")
        password.typeText(server.password)
        app.buttons["Continue"].tap()

        // Connected: the "Connecting" card goes, and no failure card comes.
        let connecting = app.staticTexts.containing(NSPredicate(format: "label BEGINSWITH 'Connecting to'")).firstMatch
        let gone = expectation(for: NSPredicate(format: "exists == false"), evaluatedWith: connecting)
        wait(for: [gone], timeout: 60)
        XCTAssertFalse(app.staticTexts["Disconnected"].exists, "the session did not fail")
        // Long enough for the desktop to finish drawing its first screen.
        sleep(8)
        XCTAssertFalse(app.staticTexts["Disconnected"].exists, "and it stayed up")
        save(app, "2-desktop", server)

        // A drag moves the pointer, trackpad-style.
        let middle = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.6))
        middle.press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.2, dy: 0.3)))
        sleep(1)
        save(app, "3-pointer-moved", server)

        app.buttons["Disconnect"].tap()
        XCTAssertTrue(row.waitForExistence(timeout: 10), "back at the list")
    }

    private func type(_ text: String, into field: XCUIElement) {
        XCTAssertTrue(field.waitForExistence(timeout: 5), "\(field) exists")
        field.tap()
        field.typeText(text)
    }

    /// Attach a screenshot to the result, and write it out if asked to.
    private func save(_ app: XCUIApplication, _ name: String, _ server: Server) {
        let shot = XCUIScreen.main.screenshot()
        let attachment = XCTAttachment(screenshot: shot)
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
        if let dir = server.shots {
            try? shot.pngRepresentation.write(to: URL(fileURLWithPath: dir).appendingPathComponent("\(name).png"))
        }
    }
}
