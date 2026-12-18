import XCTest

/// Touch ID or Face ID unlocking the app, for real, in the simulator.
///
/// The simulator's biometrics are enrolled and answered from the Mac, which
/// a test inside the simulator cannot do itself; `test-biometry.sh` does it
/// around this test and tells it so with `LYNXRDP_TEST_BIOMETRY`. Without
/// that the test skips, as on CI. The test says when to answer by putting a
/// word on the simulator's pasteboard, which the script watches: answered
/// any sooner, an unlock could come before the test had seen the lock, and
/// a pass would prove nothing.
final class BiometricUnlockTests: XCTestCase {
    func testBiometricsUnlockTheAppWithoutThePIN() throws {
        let env = ProcessInfo.processInfo.environment
        guard env["LYNXRDP_TEST_BIOMETRY"] == "1" else {
            throw XCTSkip("Run by test-biometry.sh, which enrols and answers the simulator's biometrics.")
        }
        continueAfterFailure = false
        let app = XCUIApplication()
        app.launchEnvironment["LYNXRDP_DATA_DIR"] = "uitest-\(UUID().uuidString)"
        app.launch()

        app.buttons["settings"].tap()
        let requirePIN = app.switches["require-pin"]
        XCTAssertTrue(requirePIN.waitForExistence(timeout: 5))
        requirePIN.coordinate(withNormalizedOffset: CGVector(dx: 0.92, dy: 0.5)).tap()
        for _ in 0..<2 {
            XCTAssertTrue(app.buttons["0"].waitForExistence(timeout: 5))
            for d in "2580" { app.buttons[String(d)].tap() }
            app.buttons["pin-continue"].tap()
        }

        // Offered once the PIN is set, by whatever this device has.
        let offer = app.alerts.firstMatch
        XCTAssertTrue(offer.waitForExistence(timeout: 5), "biometrics are offered on an enrolled device")
        let use = offer.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Use '")).firstMatch
        let kind = String(use.label.dropFirst("Use ".count))
        use.tap()
        allowBiometrics(app)
        let toggle = app.switches["Unlock with \(kind)"]
        XCTAssertTrue(toggle.waitForExistence(timeout: 5))
        XCTAssertEqual(toggle.value as? String, "0", "not on until the scan matches")
        answer()
        XCTAssertTrue(waitFor(toggle, value: "1", timeout: 20), "turned on, once the scan matched")
        let done = app.navigationBars["Settings"].buttons["Done"]
        XCTAssertTrue(done.waitForExistence(timeout: 5))
        done.tap()
        XCTAssertTrue(done.waitForNonExistence(timeout: 5), "Settings closed")

        XCUIDevice.shared.press(.home)
        sleep(2)
        app.activate()
        // Locked, with biometrics offered at once and not yet answered.
        let prompt = app.staticTexts["Enter your LynxRDP PIN"]
        XCTAssertTrue(prompt.waitForExistence(timeout: 10), "locked on coming back")
        sleep(2)
        XCTAssertTrue(prompt.exists, "and stays locked until the scan")
        let shot = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        shot.name = "biometric prompt"
        shot.lifetime = .keepAlways
        add(shot)
        answer()
        XCTAssertTrue(prompt.waitForNonExistence(timeout: 20), "unlocked by \(kind), no PIN typed")
        XCTAssertTrue(app.navigationBars["LynxRDP"].waitForExistence(timeout: 5))
        XCTAssertTrue(app.navigationBars["LynxRDP"].isHittable)
    }

    /// Ask test-biometry.sh to answer the prompt showing with a match.
    private func answer() {
        UIPasteboard.general.string = "lynxrdp-biometry-match"
    }

    /// The first use asks the user whether the app may use Face ID at all.
    private func allowBiometrics(_ app: XCUIApplication) {
        let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
        for alerts in [app.alerts, springboard.alerts] {
            let allow = alerts.buttons.matching(NSPredicate(format: "label IN {'OK', 'Allow'}")).firstMatch
            if allow.waitForExistence(timeout: 3) {
                allow.tap()
                return
            }
        }
    }

    private func waitFor(_ element: XCUIElement, value: String, timeout: TimeInterval) -> Bool {
        let done = XCTNSPredicateExpectation(predicate: NSPredicate(format: "value == %@", value), object: element)
        return XCTWaiter().wait(for: [done], timeout: timeout) == .completed
    }
}
