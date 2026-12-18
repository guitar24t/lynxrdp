import CommonCrypto
import Foundation
import LocalAuthentication
import Observation
import Security

// MARK: - Biometrics

/// Which biometric this device has, named the way its owner knows it.
enum BiometryKind: Equatable, Sendable {
    case touchID, faceID, opticID

    /// What this device has enrolled and usable now, if anything.
    static var current: BiometryKind? { DeviceBiometrics().kind }

    var name: String {
        switch self {
        case .touchID: "Touch ID"
        case .faceID: "Face ID"
        case .opticID: "Optic ID"
        }
    }

    var symbol: String {
        switch self {
        case .touchID: "touchid"
        case .faceID: "faceid"
        case .opticID: "opticid"
        }
    }
}

/// The device's biometrics, behind a protocol so the lock can be tested.
protocol Biometrics: Sendable {
    /// What is enrolled and usable now, if anything.
    var kind: BiometryKind? { get }
    /// An opaque value that changes whenever the enrolled fingers or faces
    /// do.
    var enrolment: Data? { get }
    /// Ask. True if the owner answered; false if it failed or was cancelled.
    func authenticate(reason: String) async -> Bool
}

struct DeviceBiometrics: Biometrics {
    var kind: BiometryKind? {
        let context = LAContext()
        guard context.canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: nil) else { return nil }
        switch context.biometryType {
        case .touchID: return .touchID
        case .faceID: return .faceID
        case .opticID: return .opticID
        default: return nil
        }
    }

    var enrolment: Data? {
        LAContext().domainState.biometry.stateHash
    }

    func authenticate(reason: String) async -> Bool {
        let context = LAContext()
        // The app's PIN is the way in when biometrics fail, not the device
        // passcode: whoever knows the phone's passcode need not know it.
        context.localizedFallbackTitle = "Enter PIN"
        return (try? await context.evaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, localizedReason: reason)) ?? false
    }
}

// MARK: - The PIN

/// What the app keeps about its PIN: a salted, stretched hash, never the
/// PIN, and the count of wrong guesses. It is kept in the Keychain (this
/// device only, never synced), so neither restarting the app nor deleting
/// its files resets the count.
struct PINRecord: Codable, Equatable {
    var salt: Data
    var hash: Data
    var rounds: UInt32
    /// Digits in the PIN, so the lock screen can try it as soon as that many
    /// are typed, as iOS's own does.
    var length: Int
    var failures = 0
    var waitUntil: Date?
    var biometrics = false
    /// The enrolment biometrics were turned on under. Should the enrolled
    /// fingers or faces change, biometric unlock stops until the PIN is
    /// given: a finger added later must not open the app.
    var enrolment: Data?
}

enum PIN {
    /// PBKDF2-SHA256 rounds. However many, a short PIN has few possible
    /// values, which is why wrong guesses are throttled as well; the rounds
    /// make each guess at a copied record cost real time.
    static let rounds: UInt32 = 600_000
    static let lengths = 4...8

    static func isValid(_ pin: String) -> Bool {
        lengths.contains(pin.count) && pin.allSatisfy { $0.isASCII && $0.isNumber }
    }

    static func record(for pin: String, rounds: UInt32 = rounds) -> PINRecord {
        var salt = Data(count: 16)
        let status = salt.withUnsafeMutableBytes { SecRandomCopyBytes(kSecRandomDefault, 16, $0.baseAddress!) }
        precondition(status == errSecSuccess, "the system random number generator failed")
        return PINRecord(salt: salt, hash: derive(pin, salt: salt, rounds: rounds), rounds: rounds, length: pin.count)
    }

    static func matches(_ pin: String, _ record: PINRecord) -> Bool {
        let candidate = derive(pin, salt: record.salt, rounds: record.rounds)
        guard candidate.count == record.hash.count else { return false }
        // Every byte is compared, wherever the first difference is.
        return zip(candidate, record.hash).reduce(0) { $0 | ($1.0 ^ $1.1) } == 0
    }

    /// How long to wait after `failures` wrong guesses in a row: nothing for
    /// the first five, then 30 seconds, doubling each time, to at most a
    /// quarter of an hour.
    static func wait(afterFailures failures: Int) -> TimeInterval? {
        guard failures >= 5 else { return nil }
        return min(30 * pow(2, Double(min(failures - 5, 10))), 15 * 60)
    }

    static func derive(_ pin: String, salt: Data, rounds: UInt32) -> Data {
        var out = Data(count: 32)
        let password = Array(pin.utf8).map { CChar(bitPattern: $0) }
        let status = out.withUnsafeMutableBytes { outBytes in
            salt.withUnsafeBytes { saltBytes in
                CCKeyDerivationPBKDF(
                    CCPBKDFAlgorithm(kCCPBKDF2),
                    password, password.count,
                    saltBytes.bindMemory(to: UInt8.self).baseAddress, salt.count,
                    CCPseudoRandomAlgorithm(kCCPRFHmacAlgSHA256), rounds,
                    outBytes.bindMemory(to: UInt8.self).baseAddress, 32)
            }
        }
        precondition(status == kCCSuccess, "PBKDF2 failed: \(status)")
        return out
    }
}

/// Where the PIN record lives: the Keychain, or memory for tests.
protocol PINStore: AnyObject {
    func load() -> PINRecord?
    func save(_ record: PINRecord?)
}

final class KeychainPINStore: PINStore {
    private let query: [String: Any] = [
        kSecClass as String: kSecClassGenericPassword,
        kSecAttrService as String: "io.github.guitar24t.lynxrdp.lock",
        kSecAttrAccount as String: "pin",
    ]

    func load() -> PINRecord? {
        var q = query
        q[kSecReturnData as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitOne
        var item: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &item) == errSecSuccess, let data = item as? Data else {
            return nil
        }
        return try? JSONDecoder().decode(PINRecord.self, from: data)
    }

    func save(_ record: PINRecord?) {
        guard let record, let data = try? JSONEncoder().encode(record) else {
            SecItemDelete(query as CFDictionary)
            return
        }
        let update = SecItemUpdate(query as CFDictionary, [kSecValueData as String: data] as CFDictionary)
        guard update == errSecItemNotFound else { return }
        var q = query
        q[kSecValueData as String] = data
        q[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        q[kSecAttrSynchronizable as String] = false
        SecItemAdd(q as CFDictionary, nil)
    }
}

final class MemoryPINStore: PINStore {
    var record: PINRecord?
    init(_ record: PINRecord? = nil) { self.record = record }
    func load() -> PINRecord? { record }
    func save(_ record: PINRecord?) { self.record = record }
}

// MARK: - The lock

/// How long the app may be away before it locks.
enum LockDelay: Int, CaseIterable, Identifiable {
    case immediately = 0
    case oneMinute = 60
    case fiveMinutes = 300
    case fifteenMinutes = 900

    var id: Int { rawValue }

    var title: String {
        switch self {
        case .immediately: "Immediately"
        case .oneMinute: "After 1 minute"
        case .fiveMinutes: "After 5 minutes"
        case .fifteenMinutes: "After 15 minutes"
        }
    }
}

/// The optional app lock: a PIN, with Touch ID or Face ID on top if the
/// user wants. Off until turned on in Settings.
///
/// While locked, a window above all the app's others asks for the PIN (see
/// `LockCover`), and a session waits for the unlock before it reconnects.
/// While the app is not in front, the same window covers it, so the
/// snapshot iOS keeps for the app switcher shows nothing of a desktop.
@MainActor
@Observable
final class AppLock {
    enum Attempt: Equatable {
        case unlocked
        case wrong
        /// Too many wrong guesses: no more until then.
        case wait(until: Date)
    }

    private(set) var isLocked: Bool
    /// The app is not in front: keep it covered.
    private(set) var isCovered = false
    private(set) var record: PINRecord?
    var delay: LockDelay {
        didSet { defaults.set(delay.rawValue, forKey: Self.delayKey) }
    }

    var isEnabled: Bool { record != nil }
    var biometricsEnabled: Bool { record?.biometrics == true && biometrics.kind != nil }
    var biometryKind: BiometryKind? { biometrics.kind }
    var pinLength: Int? { record?.length }
    /// When the next guess may be made, if not now.
    var waitUntil: Date? {
        guard let wait = record?.waitUntil, wait > now() else { return nil }
        return wait
    }

    /// Told whether the lock window should show, whenever that may change.
    @ObservationIgnored var onChange: ((_ show: Bool) -> Void)?
    /// The biometric unlock offered on coming back, for tests to wait on.
    @ObservationIgnored private(set) var offer: Task<Void, Never>?

    @ObservationIgnored let biometrics: Biometrics
    @ObservationIgnored private let store: PINStore
    @ObservationIgnored private let defaults: UserDefaults
    @ObservationIgnored private let rounds: UInt32
    @ObservationIgnored private let now: () -> Date
    @ObservationIgnored private var leftAt: Date?
    @ObservationIgnored private var offered = false
    @ObservationIgnored private var waiting: [() -> Void] = []
    private static let delayKey = "lockDelay"

    init(store: PINStore, biometrics: Biometrics = DeviceBiometrics(), defaults: UserDefaults = .standard,
         rounds: UInt32 = PIN.rounds, now: @escaping () -> Date = Date.init) {
        self.store = store
        self.biometrics = biometrics
        self.defaults = defaults
        self.rounds = rounds
        self.now = now
        let record = store.load()
        self.record = record
        isLocked = record != nil
        delay = LockDelay(rawValue: defaults.integer(forKey: Self.delayKey)) ?? .immediately
    }

    // MARK: Turning it on and off

    /// Turn the lock on with this PIN. The app stays unlocked for now.
    func enable(pin: String) async {
        precondition(PIN.isValid(pin))
        save(await hashed(pin))
    }

    /// Change the PIN, keeping the biometric setting.
    func changePIN(to pin: String) async {
        precondition(PIN.isValid(pin))
        var new = await hashed(pin)
        new.biometrics = record?.biometrics ?? false
        new.enrolment = record?.enrolment
        save(new)
    }

    /// Turn the lock off. Settings asks for the PIN first.
    func disable() {
        save(nil)
        unlockNow()
    }

    /// Turn biometric unlock on, once the owner proves it with a scan, or
    /// off. Returns whether it changed.
    func setBiometrics(_ on: Bool) async -> Bool {
        guard var r = record else { return false }
        if on {
            guard let kind = biometrics.kind,
                  await biometrics.authenticate(reason: "Turn on \(kind.name) for LynxRDP") else { return false }
            r.biometrics = true
            r.enrolment = biometrics.enrolment
        } else {
            r.biometrics = false
            r.enrolment = nil
        }
        save(r)
        return true
    }

    // MARK: Unlocking

    func unlock(pin: String) async -> Attempt {
        await attempt(pin: pin, unlocking: true)
    }

    /// Check the PIN without unlocking, as Settings does before turning the
    /// lock off or changing the PIN. Wrong guesses count here too.
    func confirm(pin: String) async -> Attempt {
        await attempt(pin: pin, unlocking: false)
    }

    /// Unlock with biometrics. False if they are off, failed or were
    /// cancelled, or if the enrolment changed since they were turned on --
    /// which also turns them off, so the PIN is needed, and the user can turn
    /// them on again.
    @discardableResult
    func unlockWithBiometrics() async -> Bool {
        guard isLocked, biometricsEnabled, waitUntil == nil, let r = record else { return false }
        guard r.enrolment == biometrics.enrolment else {
            var off = r
            off.biometrics = false
            off.enrolment = nil
            save(off)
            return false
        }
        guard await biometrics.authenticate(reason: "Unlock LynxRDP"), isLocked, var now = record else { return false }
        now.failures = 0
        now.waitUntil = nil
        save(now)
        unlockNow()
        return true
    }

    /// Run `body` now if unlocked, or when the app next is: how a session
    /// holds back its reconnection until the user is in.
    func whenUnlocked(_ body: @escaping () -> Void) {
        if isLocked { waiting.append(body) } else { body() }
    }

    // MARK: The app coming and going

    func didResignActive() {
        guard isEnabled else { return }
        isCovered = true
        notify()
    }

    func didEnterBackground() {
        guard isEnabled else { return }
        leftAt = now()
        isCovered = true
        if delay == .immediately { lock() } else { notify() }
    }

    /// On the way back: lock now if the app was away long enough, before
    /// any scene says it is active -- a session told it is active reconnects
    /// unless the app is locked by then.
    func willEnterForeground() {
        if isEnabled, let left = leftAt, now().timeIntervalSince(left) >= TimeInterval(delay.rawValue) {
            lock()
        }
        leftAt = nil
    }

    /// Back in front: uncover, and offer biometrics once per lock -- not
    /// again after a cancel, which would bring the prompt straight back.
    func didBecomeActive() {
        willEnterForeground()
        guard isEnabled || isCovered else { return }
        isCovered = false
        notify()
        if isLocked, biometricsEnabled, !offered {
            offered = true
            offer = Task { await unlockWithBiometrics() }
        }
    }

    func lock() {
        guard isEnabled else { return }
        if !isLocked { offered = false }
        isLocked = true
        notify()
    }

    // MARK: Inside

    private func hashed(_ pin: String) async -> PINRecord {
        let rounds = self.rounds
        return await Task.detached(priority: .userInitiated) { PIN.record(for: pin, rounds: rounds) }.value
    }

    private func attempt(pin: String, unlocking: Bool) async -> Attempt {
        guard let r = record else { return .unlocked }
        if let wait = waitUntil { return .wait(until: wait) }
        // Slow on purpose: off the main thread.
        let right = await Task.detached(priority: .userInitiated) { PIN.matches(pin, r) }.value
        guard var current = record else { return .unlocked }
        if right {
            current.failures = 0
            current.waitUntil = nil
            save(current)
            if unlocking { unlockNow() }
            return .unlocked
        }
        current.failures += 1
        current.waitUntil = PIN.wait(afterFailures: current.failures).map { now().addingTimeInterval($0) }
        save(current)
        return current.waitUntil.map { .wait(until: $0) } ?? .wrong
    }

    private func save(_ r: PINRecord?) {
        record = r
        store.save(r)
    }

    private func unlockNow() {
        isLocked = false
        notify()
        let run = waiting
        waiting = []
        run.forEach { $0() }
    }

    private func notify() {
        onChange?(isLocked || isCovered)
    }
}
