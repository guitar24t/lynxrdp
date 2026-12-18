import XCTest
@testable import LynxRDP

/// Touch ID or Face ID, as a test says it answers.
final class FakeBiometrics: Biometrics, @unchecked Sendable {
    var kind: BiometryKind? = .touchID
    var enrolment: Data? = Data([1])
    var answer = true
    private(set) var asked = 0

    func authenticate(reason: String) async -> Bool {
        asked += 1
        return answer
    }
}

@MainActor
final class AppLockTests: XCTestCase {
    private var clock = Date(timeIntervalSince1970: 1_000_000)
    private var store = MemoryPINStore()
    private var biometrics = FakeBiometrics()
    private var defaults = UserDefaults(suiteName: UUID().uuidString)!

    private func makeLock() -> AppLock {
        // Few rounds: the tests are about the rules, not the hash's cost.
        AppLock(store: store, biometrics: biometrics, defaults: defaults, rounds: 1_000) { [unowned self] in clock }
    }

    /// The app leaving and coming back, `away` seconds later.
    private func leaveAndReturn(_ lock: AppLock, away: TimeInterval) {
        lock.didResignActive()
        lock.didEnterBackground()
        clock += away
        lock.willEnterForeground()
        lock.didBecomeActive()
    }

    func testThePINIsCheckedNotStored() {
        XCTAssertTrue(PIN.isValid("1234"))
        XCTAssertTrue(PIN.isValid("12345678"))
        XCTAssertFalse(PIN.isValid("123"))
        XCTAssertFalse(PIN.isValid("123456789"))
        XCTAssertFalse(PIN.isValid("12a4"))
        XCTAssertFalse(PIN.isValid("١٢٣٤"), "digits from other scripts are not on the keypad")
        let record = PIN.record(for: "2580", rounds: 1_000)
        XCTAssertEqual(record.length, 4)
        XCTAssertTrue(PIN.matches("2580", record))
        XCTAssertFalse(PIN.matches("2581", record))
        XCTAssertFalse(record.hash.contains(Data("2580".utf8)))
        XCTAssertNotEqual(record.salt, PIN.record(for: "2580", rounds: 1_000).salt)
    }

    func testOffUnlessTurnedOn() {
        let lock = makeLock()
        XCTAssertFalse(lock.isEnabled)
        XCTAssertFalse(lock.isLocked)
        var shown: [Bool] = []
        lock.onChange = { shown.append($0) }
        leaveAndReturn(lock, away: 3600)
        XCTAssertFalse(lock.isLocked)
        XCTAssertEqual(shown, [], "nothing covers the app while there is no lock")
    }

    func testLocksOnLeavingAndOpensWithThePIN() async {
        let lock = makeLock()
        await lock.enable(pin: "2580")
        XCTAssertTrue(lock.isEnabled)
        XCTAssertFalse(lock.isLocked, "turning it on does not lock you out there and then")

        var shown: [Bool] = []
        lock.onChange = { shown.append($0) }
        leaveAndReturn(lock, away: 1)
        XCTAssertTrue(lock.isLocked)
        XCTAssertEqual(shown.last, true)
        XCTAssertTrue(shown.allSatisfy { $0 }, "covered from the moment it left: \(shown)")

        let wrong = await lock.unlock(pin: "0000")
        XCTAssertEqual(wrong, .wrong)
        XCTAssertTrue(lock.isLocked)
        let right = await lock.unlock(pin: "2580")
        XCTAssertEqual(right, .unlocked)
        XCTAssertFalse(lock.isLocked)
        XCTAssertEqual(shown.last, false)
        XCTAssertEqual(lock.record?.failures, 0, "the right PIN clears the count")
    }

    func testTheDelayLetsAQuickReturnThrough() async {
        let lock = makeLock()
        await lock.enable(pin: "2580")
        lock.delay = .oneMinute
        leaveAndReturn(lock, away: 30)
        XCTAssertFalse(lock.isLocked)
        leaveAndReturn(lock, away: 61)
        XCTAssertTrue(lock.isLocked)
        XCTAssertEqual(makeLock().delay, .oneMinute, "the delay is remembered")
    }

    func testCoveredWhileOutOfSightEvenWhenNotLocking() async {
        let lock = makeLock()
        await lock.enable(pin: "2580")
        lock.delay = .fiveMinutes
        var shown: [Bool] = []
        lock.onChange = { shown.append($0) }
        lock.didResignActive()
        XCTAssertTrue(lock.isCovered)
        lock.didEnterBackground()
        XCTAssertEqual(shown, [true, true], "covered for the app switcher's snapshot")
        lock.willEnterForeground()
        lock.didBecomeActive()
        XCTAssertFalse(lock.isLocked)
        XCTAssertEqual(shown.last, false)
    }

    func testWrongGuessesMakeYouWait() async {
        let lock = makeLock()
        await lock.enable(pin: "2580")
        lock.lock()
        for _ in 1...4 {
            let attempt = await lock.unlock(pin: "1111")
            XCTAssertEqual(attempt, .wrong)
        }
        let fifth = await lock.unlock(pin: "1111")
        XCTAssertEqual(fifth, .wait(until: clock + 30))
        let rightButEarly = await lock.unlock(pin: "2580")
        XCTAssertEqual(rightButEarly, .wait(until: clock + 30), "not even the right PIN, until then")
        XCTAssertTrue(lock.isLocked)

        clock += 31
        let sixth = await lock.unlock(pin: "1111")
        XCTAssertEqual(sixth, .wait(until: clock + 60), "and each wrong one after doubles it")

        // The count is in the store, so quitting the app does not reset it.
        let relaunched = makeLock()
        XCTAssertTrue(relaunched.isLocked)
        let afterRelaunch = await relaunched.unlock(pin: "2580")
        XCTAssertEqual(afterRelaunch, .wait(until: clock + 60))
        clock += 61
        let later = await relaunched.unlock(pin: "2580")
        XCTAssertEqual(later, .unlocked)
        XCTAssertEqual(relaunched.record?.failures, 0)
    }

    func testTheWaitIsCapped() {
        XCTAssertNil(PIN.wait(afterFailures: 4))
        XCTAssertEqual(PIN.wait(afterFailures: 5), 30)
        XCTAssertEqual(PIN.wait(afterFailures: 7), 120)
        XCTAssertEqual(PIN.wait(afterFailures: 100), 15 * 60)
    }

    func testStartsLockedAfterARelaunch() async {
        await makeLock().enable(pin: "2580")
        XCTAssertTrue(makeLock().isLocked)
    }

    func testASessionReconnectsOnlyOnceUnlocked() async {
        let lock = makeLock()
        var ran = 0
        lock.whenUnlocked { ran += 1 }
        XCTAssertEqual(ran, 1, "with no lock, at once")

        await lock.enable(pin: "2580")
        leaveAndReturn(lock, away: 1)
        lock.whenUnlocked { ran += 1 }
        XCTAssertEqual(ran, 1, "held while locked")
        _ = await lock.unlock(pin: "0000")
        XCTAssertEqual(ran, 1)
        _ = await lock.unlock(pin: "2580")
        XCTAssertEqual(ran, 2, "and run on the unlock")
    }

    func testBiometricsAreOfferedOncePerLock() async {
        let lock = makeLock()
        await lock.enable(pin: "2580")
        let on = await lock.setBiometrics(true)
        XCTAssertTrue(on)
        XCTAssertEqual(biometrics.asked, 1, "turning them on takes a scan")
        XCTAssertTrue(lock.biometricsEnabled)

        biometrics.answer = false
        leaveAndReturn(lock, away: 1)
        await lock.offer?.value
        XCTAssertEqual(biometrics.asked, 2, "offered on coming back")
        XCTAssertTrue(lock.isLocked, "cancelled")

        // The prompt itself takes the app out of active and back.
        lock.didResignActive()
        lock.didBecomeActive()
        await lock.offer?.value
        XCTAssertEqual(biometrics.asked, 2, "not offered again straight after a cancel")

        biometrics.answer = true
        let unlocked = await lock.unlockWithBiometrics()
        XCTAssertTrue(unlocked, "the button still works")
        XCTAssertFalse(lock.isLocked)

        leaveAndReturn(lock, away: 1)
        await lock.offer?.value
        XCTAssertEqual(biometrics.asked, 4, "offered again after the next lock")
        XCTAssertFalse(lock.isLocked)
    }

    func testANewFingerprintTurnsBiometricsOff() async {
        let lock = makeLock()
        await lock.enable(pin: "2580")
        _ = await lock.setBiometrics(true)
        lock.lock()
        biometrics.enrolment = Data([2])
        let unlocked = await lock.unlockWithBiometrics()
        XCTAssertFalse(unlocked)
        XCTAssertTrue(lock.isLocked)
        XCTAssertEqual(biometrics.asked, 1, "not even asked")
        XCTAssertFalse(lock.biometricsEnabled, "off until turned on again, with the PIN")
        let withPIN = await lock.unlock(pin: "2580")
        XCTAssertEqual(withPIN, .unlocked)
    }

    func testBiometricsWaitOutTheThrottleToo() async {
        let lock = makeLock()
        await lock.enable(pin: "2580")
        _ = await lock.setBiometrics(true)
        lock.lock()
        for _ in 1...5 { _ = await lock.unlock(pin: "1111") }
        let unlocked = await lock.unlockWithBiometrics()
        XCTAssertFalse(unlocked)
    }

    func testChangingThePINKeepsBiometrics() async {
        let lock = makeLock()
        await lock.enable(pin: "2580")
        _ = await lock.setBiometrics(true)
        let confirmed = await lock.confirm(pin: "2580")
        XCTAssertEqual(confirmed, .unlocked)
        await lock.changePIN(to: "135790")
        XCTAssertTrue(lock.biometricsEnabled)
        XCTAssertEqual(lock.pinLength, 6)
        lock.lock()
        let old = await lock.unlock(pin: "2580")
        XCTAssertEqual(old, .wrong)
        let new = await lock.unlock(pin: "135790")
        XCTAssertEqual(new, .unlocked)
    }

    func testTurningItOffForgetsThePIN() async {
        let lock = makeLock()
        await lock.enable(pin: "2580")
        lock.lock()
        lock.disable()
        XCTAssertFalse(lock.isLocked)
        XCTAssertNil(store.record)
        XCTAssertFalse(makeLock().isLocked)
    }

    func testNoDeviceBiometricsMeansNoneOffered() async {
        biometrics.kind = nil
        let lock = makeLock()
        await lock.enable(pin: "2580")
        let on = await lock.setBiometrics(true)
        XCTAssertFalse(on)
        XCTAssertNil(lock.biometryKind)
        leaveAndReturn(lock, away: 1)
        XCTAssertNil(lock.offer)
        XCTAssertEqual(biometrics.asked, 0)
    }
}
