import Foundation
import LocalAuthentication
import Security

/// Private keys in the Keychain.
///
/// Each is a generic password item, keyed by the key's id, readable only
/// while the device is unlocked and only on this device: never synced to
/// iCloud, never restored to another phone from a backup. A key can also be
/// made to need Face ID or Touch ID each time it is used, which is the
/// Keychain's job rather than this app's -- the item is locked to the
/// current biometric enrolment, so a newly added fingerprint cannot open it.
///
/// This is how "no secrets on disk" carries over to a phone, which has no
/// `~/.ssh` to point at: the private key exists only here, and no password
/// or passphrase is ever kept anywhere.
enum Keychain {
    private static let service = "io.github.guitar24t.lynxrdp.keys"

    enum Failure: LocalizedError {
        case status(OSStatus)

        var errorDescription: String? {
            switch self {
            case .status(let s):
                let message = SecCopyErrorMessageString(s, nil) as String? ?? "error \(s)"
                return "The Keychain refused: \(message)"
            }
        }
    }

    static func store(_ secret: Data, id: UUID, requireBiometry: Bool) throws {
        var query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: id.uuidString,
            kSecAttrSynchronizable as String: false,
            kSecValueData as String: secret,
        ]
        if requireBiometry {
            var error: Unmanaged<CFError>?
            guard let access = SecAccessControlCreateWithFlags(
                nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly, .biometryCurrentSet, &error
            ) else {
                throw error!.takeRetainedValue() as Error
            }
            query[kSecAttrAccessControl as String] = access
        } else {
            query[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        }
        SecItemDelete(baseQuery(id) as CFDictionary)
        let status = SecItemAdd(query as CFDictionary, nil)
        guard status == errSecSuccess else { throw Failure.status(status) }
    }

    /// The secret, asking for Touch ID or Face ID first if the item needs it. Blocks while
    /// the system asks, so it is called off the main thread.
    static func load(id: UUID, reason: String) throws -> Data {
        var query = baseQuery(id)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        let context = LAContext()
        context.localizedReason = reason
        query[kSecUseAuthenticationContext as String] = context
        var item: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &item)
        guard status == errSecSuccess, let data = item as? Data else {
            throw Failure.status(status)
        }
        return data
    }

    static func delete(id: UUID) {
        SecItemDelete(baseQuery(id) as CFDictionary)
    }

    /// Every private key the app has kept.
    static func deleteAll() {
        SecItemDelete([
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
        ] as CFDictionary)
    }

    private static func baseQuery(_ id: UUID) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: id.uuidString,
        ]
    }
}

/// Windows passwords the user chose to remember, one per saved connection,
/// keyed by the connection's id: the one stored secret LynxRDP has, and
/// never in a file.
///
/// Like the private keys, readable only on this device while it is unlocked,
/// never synced; and where the device has Touch ID or Face ID, behind it,
/// locked to the current enrolment -- a finger added later cannot read it,
/// and then the password is simply asked for again.
enum PasswordKeychain {
    private static let service = "io.github.guitar24t.lynxrdp.passwords"

    static func store(_ password: String, for connection: UUID) {
        var query = base(connection)
        SecItemDelete(query as CFDictionary)
        query[kSecValueData as String] = Data(password.utf8)
        query[kSecAttrSynchronizable as String] = false
        if BiometryKind.current != nil,
           let access = SecAccessControlCreateWithFlags(
               nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly, .biometryCurrentSet, nil) {
            query[kSecAttrAccessControl as String] = access
        } else {
            query[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        }
        SecItemAdd(query as CFDictionary, nil)
    }

    /// The password, asking for Touch ID or Face ID first where it needs it.
    /// Blocks while the system asks; call it off the main thread. `nil`
    /// when there is none, or the user cancelled.
    static func load(for connection: UUID, reason: String) -> String? {
        var query = base(connection)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        let context = LAContext()
        context.localizedReason = reason
        query[kSecUseAuthenticationContext as String] = context
        var item: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &item) == errSecSuccess,
              let data = item as? Data else { return nil }
        return String(data: data, encoding: .utf8)
    }

    static func delete(for connection: UUID) {
        SecItemDelete(base(connection) as CFDictionary)
    }

    static func deleteAll() {
        SecItemDelete([
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
        ] as CFDictionary)
    }

    private static func base(_ id: UUID) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: id.uuidString,
        ]
    }
}
