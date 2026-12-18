import CryptoKit
import XCTest

/// The app lock and key import, driven as a user would. No server needed:
/// these run wherever the unit tests do, CI included.
final class AppLockAndKeysTests: XCTestCase {
    private var app: XCUIApplication!

    override func setUp() {
        continueAfterFailure = false
        app = XCUIApplication()
        // An empty app, whose PIN (if the test sets one) is forgotten when it
        // quits: see AppFiles.isScratch.
        app.launchEnvironment["LYNXRDP_DATA_DIR"] = "uitest-\(UUID().uuidString)"
        app.launch()
    }

    func testAPINLocksTheAppWhenItComesBackAndOnlyThePINOpensIt() {
        app.buttons["settings"].tap()
        flip(app.switches["require-pin"])
        XCTAssertTrue(app.staticTexts["Choose a PIN"].waitForExistence(timeout: 5))
        type("2580")
        app.buttons["pin-continue"].tap()
        XCTAssertTrue(app.staticTexts["Enter it again"].waitForExistence(timeout: 5))
        type("2581")
        app.buttons["pin-continue"].tap()
        XCTAssertTrue(app.staticTexts["Those did not match. Choose a PIN again."].waitForExistence(timeout: 5))
        type("2580")
        app.buttons["pin-continue"].tap()
        type("2580")
        app.buttons["pin-continue"].tap()
        // A simulator with Face ID enrolled is offered it.
        if app.alerts.firstMatch.waitForExistence(timeout: 3) {
            app.alerts.buttons["Not Now"].tap()
        }
        XCTAssertTrue(app.switches["require-pin"].waitForExistence(timeout: 5))
        XCTAssertEqual(app.switches["require-pin"].value as? String, "1")
        app.buttons["Done"].tap()

        XCUIDevice.shared.press(.home)
        XCTAssertTrue(app.wait(for: .runningBackground, timeout: 10) || app.wait(for: .runningBackgroundSuspended, timeout: 10))
        app.activate()

        let prompt = app.staticTexts["Enter your LynxRDP PIN"]
        XCTAssertTrue(prompt.waitForExistence(timeout: 10), "locked on coming back")
        attach("locked")
        type("1111")
        XCTAssertTrue(app.staticTexts["Wrong PIN."].waitForExistence(timeout: 10))
        XCTAssertTrue(prompt.exists, "still locked")
        type("2580")
        XCTAssertTrue(prompt.waitForNonExistence(timeout: 10), "opened by the PIN")
        XCTAssertTrue(app.navigationBars["LynxRDP"].isHittable)

        // Off again, which takes the PIN.
        app.buttons["settings"].tap()
        flip(app.switches["require-pin"])
        XCTAssertTrue(app.staticTexts["Enter your PIN"].waitForExistence(timeout: 5))
        type("2580")
        XCTAssertTrue(app.switches["require-pin"].waitForExistence(timeout: 10))
        XCTAssertEqual(app.switches["require-pin"].value as? String, "0")
    }

    func testAKeyPastedWhileAddingAConnectionIsCheckedImportedAndChosen() throws {
        let key = TestKey(comment: "me@laptop")
        app.navigationBars.buttons["Add"].tap()
        let importButton = app.buttons["Import a Key…"]
        XCTAssertTrue(importButton.waitForExistence(timeout: 5))
        importButton.tap()

        // The commonest mistake first: the public half.
        UIPasteboard.general.string = key.publicLine
        let paste = app.buttons["Paste"]
        XCTAssertTrue(paste.waitForExistence(timeout: 5))
        paste.tap()
        let problem = app.staticTexts["import-problem"]
        XCTAssertTrue(problem.waitForExistence(timeout: 5))
        XCTAssertTrue(problem.label.contains("public key"), problem.label)

        UIPasteboard.general.string = key.privatePEM
        paste.tap()
        XCTAssertTrue(app.staticTexts["Key found"].waitForExistence(timeout: 5) ||
                      app.staticTexts["KEY FOUND"].waitForExistence(timeout: 1))
        XCTAssertTrue(app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS 'Ed25519'"))
            .firstMatch.exists, "its type is named")
        XCTAssertEqual(app.staticTexts["fingerprint"].label, key.fingerprint, "the fingerprint shown is the key's")
        XCTAssertFalse(app.secureTextFields["passphrase"].exists, "no passphrase asked of a key without one")
        XCTAssertEqual(app.textFields["key-name"].value as? String, "me@laptop", "named after its comment")
        attach("key found")
        app.buttons["Import"].tap()

        // Back in the editor, with the new key chosen for this connection.
        XCTAssertTrue(app.buttons.containing(NSPredicate(format: "label CONTAINS 'me@laptop'")).firstMatch
            .waitForExistence(timeout: 5), "the connection uses the imported key")
        XCTAssertFalse(UIPasteboard.general.hasStrings, "the private key is taken off the clipboard")
    }

    // MARK: Helpers

    private func type(_ digits: String) {
        XCTAssertTrue(app.buttons["0"].waitForExistence(timeout: 5), "the keypad is up")
        for d in digits {
            app.buttons[String(d)].tap()
        }
    }

    /// A SwiftUI toggle in a form, tapped on its switch rather than its label.
    private func flip(_ toggle: XCUIElement) {
        XCTAssertTrue(toggle.waitForExistence(timeout: 5))
        toggle.coordinate(withNormalizedOffset: CGVector(dx: 0.92, dy: 0.5)).tap()
    }

    private func attach(_ name: String) {
        let shot = XCTAttachment(screenshot: app.screenshot())
        shot.name = name
        shot.lifetime = .keepAlways
        add(shot)
    }
}

/// A throwaway Ed25519 key in OpenSSH's own format, made for each run, so no
/// private key -- even a test's -- is in the repository.
struct TestKey {
    let privatePEM: String
    let publicLine: String
    let fingerprint: String

    init(comment: String) {
        let key = Curve25519.Signing.PrivateKey()
        let pub = key.publicKey.rawRepresentation
        let blob = Self.string("ssh-ed25519") + Self.string(pub)

        var secret = Data()
        let check = UInt32.random(in: .min ... .max)
        secret += Self.uint32(check) + Self.uint32(check)
        secret += blob
        secret += Self.string(key.rawRepresentation + pub)
        secret += Self.string(Data(comment.utf8))
        var pad: UInt8 = 1
        while secret.count % 8 != 0 {
            secret.append(pad)
            pad += 1
        }

        var body = Data("openssh-key-v1\0".utf8)
        body += Self.string("none") + Self.string("none") + Self.string(Data())
        body += Self.uint32(1) + Self.string(blob) + Self.string(secret)
        let lines = stride(from: 0, to: body.base64EncodedString().count, by: 70).map { i -> String in
            let b64 = body.base64EncodedString()
            let start = b64.index(b64.startIndex, offsetBy: i)
            return String(b64[start..<(b64.index(start, offsetBy: 70, limitedBy: b64.endIndex) ?? b64.endIndex)])
        }
        privatePEM = "-----BEGIN OPENSSH PRIVATE KEY-----\n" + lines.joined(separator: "\n")
            + "\n-----END OPENSSH PRIVATE KEY-----\n"
        publicLine = "ssh-ed25519 \(blob.base64EncodedString()) \(comment)"
        fingerprint = "SHA256:" + Data(SHA256.hash(data: blob)).base64EncodedString()
            .replacingOccurrences(of: "=", with: "")
    }

    private static func uint32(_ n: UInt32) -> Data {
        withUnsafeBytes(of: n.bigEndian) { Data($0) }
    }

    private static func string(_ s: String) -> Data { string(Data(s.utf8)) }

    private static func string(_ d: Data) -> Data { uint32(UInt32(d.count)) + d }
}
