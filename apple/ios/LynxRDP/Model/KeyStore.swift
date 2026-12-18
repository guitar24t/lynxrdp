import Foundation
import Observation

/// What the app shows about a key. The private half is not here; it is in
/// the Keychain under `id`.
struct StoredKey: Codable, Identifiable, Hashable {
    var id = UUID()
    var name: String
    /// The `authorized_keys` line to put on servers.
    var publicKey: String
    var fingerprint: String
    var requiresBiometry: Bool
}

/// The app's SSH keys: their descriptions in `keys.json`, their private
/// halves in the Keychain. Making and reading keys is the Rust core's
/// (`generateKey`, `importKey`), so the format is exactly what every SSH tool
/// reads.
@Observable
final class KeyStore {
    private(set) var keys: [StoredKey]
    private let url: URL

    init(url: URL = AppFiles.keys) {
        self.url = url
        keys = JSONFile.read([StoredKey].self, from: url) ?? []
    }

    /// Make an Ed25519 key and keep it.
    func generate(name: String, requireBiometry: Bool) throws -> StoredKey {
        let made = try generateKey(comment: comment(for: name))
        return try keep(made, name: name, requireBiometry: requireBiometry)
    }

    /// Keep an imported key, decrypted with `passphrase` if it needs one. The
    /// Keychain is its protection from here on; the passphrase is not kept.
    func importKey(text: String, passphrase: String?, name: String, requireBiometry: Bool) throws -> StoredKey {
        let read = try LynxRDP.importKey(privateKey: text, passphrase: passphrase)
        return try keep(read, name: name, requireBiometry: requireBiometry)
    }

    /// Every key, private halves included.
    func deleteAll() {
        Keychain.deleteAll()
        keys = []
        persist()
    }

    func delete(_ id: StoredKey.ID) {
        Keychain.delete(id: id)
        keys.removeAll { $0.id == id }
        persist()
    }

    /// The private key, for one connection. Blocks while Touch ID or Face ID
    /// asks, if the key needs it, so it is called off the main thread.
    func privateKey(_ id: StoredKey.ID) throws -> String {
        let name = keys.first { $0.id == id }?.name ?? "your key"
        let data = try Keychain.load(id: id, reason: "Use \(name) to connect")
        guard let text = String(data: data, encoding: .utf8) else {
            throw Keychain.Failure.status(errSecDecode)
        }
        return text
    }

    func key(_ id: StoredKey.ID?) -> StoredKey? {
        guard let id else { return nil }
        return keys.first { $0.id == id }
    }

    private func keep(_ key: GeneratedKey, name: String, requireBiometry: Bool) throws -> StoredKey {
        let stored = StoredKey(
            name: name.isEmpty ? "Key" : name,
            publicKey: key.publicKey,
            fingerprint: key.fingerprint,
            requiresBiometry: requireBiometry
        )
        try Keychain.store(Data(key.privateKey.utf8), id: stored.id, requireBiometry: requireBiometry)
        keys.append(stored)
        persist()
        return stored
    }

    private func comment(for name: String) -> String {
        let device = name.isEmpty ? "key" : name.replacingOccurrences(of: " ", with: "-")
        return "lynxrdp-ios-\(device)"
    }

    private func persist() {
        do {
            try JSONFile.write(keys, to: url)
        } catch {
            NSLog("LynxRDP: could not save keys: \(error)")
        }
    }
}
