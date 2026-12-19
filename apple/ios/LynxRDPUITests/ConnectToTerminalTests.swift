import XCTest

/// Terminals, end to end, against a real SSH server with rterm: a shell
/// that runs a command and ends, and an rterm session that is started, left
/// and attached to again with its screen as it was.
///
/// Needs a server, so it is told which one through the environment and
/// skips without it (CI has none): `test-server-vm.sh test` runs it against
/// the VM, which has rterm installed.
final class ConnectToTerminalTests: XCTestCase {
    private struct Server {
        let host: String
        let port: String
        let user: String
        let password: String
        let shots: String?
    }

    private var app: XCUIApplication!

    private func server() throws -> Server {
        let env = ProcessInfo.processInfo.environment
        guard let host = env["LYNXRDP_TEST_HOST"], let user = env["LYNXRDP_TEST_USER"],
              let password = env["LYNXRDP_TEST_PASSWORD"] else {
            throw XCTSkip("LYNXRDP_TEST_HOST, LYNXRDP_TEST_USER and LYNXRDP_TEST_PASSWORD name a server to test against")
        }
        return Server(host: host, port: env["LYNXRDP_TEST_PORT"] ?? "", user: user,
                      password: password, shots: env["LYNXRDP_TEST_SCREENSHOTS"])
    }

    func testAShellRunsACommandAndSaysWhenItEnds() throws {
        let server = try server()
        continueAfterFailure = false
        launch()
        let row = add(server, rterm: false)
        row.tap()
        signIn(server, trusting: true)

        let terminal = self.terminal()
        XCTAssertTrue(shows(terminal, "$"), "a prompt: \(text(terminal))")
        terminal.typeText("echo marker-$((6*7))\n")
        XCTAssertTrue(shows(terminal, "marker-42"), text(terminal))
        save("terminal-1-shell", server)

        terminal.typeText("exit\n")
        XCTAssertTrue(app.staticTexts["Session ended"].waitForExistence(timeout: 20), "the shell ended")
        XCTAssertTrue(app.staticTexts["The shell ended."].exists)
        app.buttons["Close"].tap()
        XCTAssertTrue(row.waitForExistence(timeout: 10), "back at the list")
    }

    func testAnRtermSessionIsLeftRunningAndAttachedToAgain() throws {
        let server = try server()
        continueAfterFailure = false
        launch()
        let row = add(server, rterm: true)
        row.tap()
        signIn(server, trusting: true)

        // A session of this run's own, whatever the host has already.
        let name = "uitest-\(Int.random(in: 1000...9999))"
        let field = app.textFields["rterm-name"]
        XCTAssertTrue(field.waitForExistence(timeout: 30), "asked which rterm session")
        save("terminal-2-picker", server)
        field.tap()
        field.typeText(name)
        app.buttons["rterm-new"].tap()

        var terminal = self.terminal()
        XCTAssertTrue(shows(terminal, "$"), "a prompt: \(text(terminal))")
        terminal.typeText("echo marker-$((6*7))\n")
        XCTAssertTrue(shows(terminal, "marker-42"), text(terminal))
        XCTAssertTrue(app.staticTexts["\(server.host) — rterm \(name)"].exists ||
                      app.staticTexts.containing(NSPredicate(format: "label ENDSWITH %@", "rterm \(name)")).firstMatch.exists,
                      "the bar names the session")
        save("terminal-3-attached", server)

        // Leave it, and come back: listed, and its screen as it was.
        app.buttons["Disconnect"].tap()
        XCTAssertTrue(row.waitForExistence(timeout: 10), "back at the list")
        row.tap()
        signIn(server, trusting: false)
        let listed = app.buttons["rterm-\(name)"]
        XCTAssertTrue(listed.waitForExistence(timeout: 30), "the session is listed")
        save("terminal-4-listed", server)
        listed.tap()
        terminal = self.terminal()
        XCTAssertTrue(shows(terminal, "marker-42"), "the screen it had: \(text(terminal))")

        // Ending its shell ends the session.
        terminal.typeText("exit\n")
        XCTAssertTrue(app.staticTexts["Session ended"].waitForExistence(timeout: 20), "the session ended")
        save("terminal-5-ended", server)
        app.buttons["Close"].tap()
    }

    // MARK: Steps

    private func launch() {
        app = XCUIApplication()
        // A fresh, empty app every run: no saved connection, no known host.
        app.launchEnvironment["LYNXRDP_DATA_DIR"] = "uitest-\(UUID().uuidString)"
        // Without a blinking caret, so the app goes idle between steps.
        app.launchEnvironment["LYNXRDP_STEADY_CURSOR"] = "1"
        app.launch()
    }

    /// Add a terminal connection to `server`; returns its row in the list.
    private func add(_ server: Server, rterm: Bool) -> XCUIElement {
        app.buttons["Add a connection"].tap()
        let kind = app.buttons["Terminal"]
        XCTAssertTrue(kind.waitForExistence(timeout: 5))
        kind.tap()
        type(server.host, into: app.textFields["host"])
        type(server.user, into: app.textFields["user"])
        if !server.port.isEmpty {
            type(server.port, into: app.textFields["sshPort"])
        }
        if rterm {
            let toggle = app.switches["useRterm"]
            if !toggle.isHittable { app.swipeUp() }
            XCTAssertTrue(toggle.waitForExistence(timeout: 5))
            toggle.coordinate(withNormalizedOffset: CGVector(dx: 0.92, dy: 0.5)).tap()
            XCTAssertEqual(toggle.value as? String, "1")
        }
        app.navigationBars.buttons["Save"].tap()
        let row = app.buttons.containing(NSPredicate(format: "label CONTAINS %@", server.host)).firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: 5), "the saved connection is listed")
        return row
    }

    /// Trust the new host if asked to, and give the password.
    private func signIn(_ server: Server, trusting: Bool) {
        if trusting {
            let trust = app.buttons["Trust"]
            XCTAssertTrue(trust.waitForExistence(timeout: 30), "asked to trust the new host")
            trust.tap()
        }
        let password = app.secureTextFields["Answer"]
        XCTAssertTrue(password.waitForExistence(timeout: 30), "asked for the password")
        password.typeText(server.password)
        app.buttons["Continue"].tap()
    }

    private func terminal() -> XCUIElement {
        let terminal = app.descendants(matching: .any).matching(identifier: "terminal").firstMatch
        XCTAssertTrue(terminal.waitForExistence(timeout: 30), "the terminal")
        return terminal
    }

    private func text(_ terminal: XCUIElement) -> String {
        (terminal.value as? String) ?? ""
    }

    /// Wait for the terminal's screen to show `want`.
    private func shows(_ terminal: XCUIElement, _ want: String) -> Bool {
        let deadline = Date().addingTimeInterval(30)
        while Date() < deadline {
            if text(terminal).contains(want) { return true }
            Thread.sleep(forTimeInterval: 0.5)
        }
        return false
    }

    private func type(_ text: String, into field: XCUIElement) {
        XCTAssertTrue(field.waitForExistence(timeout: 5), "\(field) exists")
        field.tap()
        field.typeText(text)
    }

    /// Attach a screenshot to the result, and write it out if asked to.
    private func save(_ name: String, _ server: Server) {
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
