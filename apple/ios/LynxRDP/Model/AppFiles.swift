import Foundation

/// Where the app keeps what it keeps. Everything is in the app's own
/// Application Support directory, which iOS keeps private to the app and
/// backs up; nothing here is a secret -- private keys live in the Keychain
/// (`Keychain.swift`), and passwords are never stored at all.
enum AppFiles {
    /// The directory, created on first use.
    ///
    /// `LYNXRDP_DATA_DIR` in the environment moves it into the app's
    /// temporary directory under that name instead, which is how the UI
    /// tests start from an empty app without touching what the app keeps.
    static var directory: URL {
        let url: URL
        if let scratch {
            url = FileManager.default.temporaryDirectory.appendingPathComponent(scratch, isDirectory: true)
        } else {
            url = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
                .appendingPathComponent("LynxRDP", isDirectory: true)
        }
        try? FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        return url
    }

    /// The UI tests' directory name, when they run the app.
    private static var scratch: String? {
        ProcessInfo.processInfo.environment["LYNXRDP_DATA_DIR"].flatMap { $0.isEmpty ? nil : $0 }
    }

    /// Running under the UI tests, which must neither see nor change what
    /// the app keeps in the Keychain -- its keys, or a PIN that would lock
    /// the test out.
    static var isScratch: Bool { scratch != nil }

    /// iOS deletes an app's files with the app but keeps its Keychain items,
    /// so a reinstalled app would inherit the last install's PIN (and lock
    /// its new owner out) and its private keys (unreachable, their names
    /// having gone with keys.json). The first launch of an install forgets
    /// them. An app updated from a version that did not mark its first
    /// launch has its files, and is left alone.
    static func forgetPreviousInstall(defaults: UserDefaults = .standard) {
        let mark = "installed"
        guard !isScratch, !defaults.bool(forKey: mark) else { return }
        defaults.set(true, forKey: mark)
        let fm = FileManager.default
        guard !fm.fileExists(atPath: keys.path), !fm.fileExists(atPath: connections.path) else { return }
        Keychain.deleteAll()
        PasswordKeychain.deleteAll()
        KeychainPINStore().save(nil)
    }

    /// Saved connections.
    static var connections: URL { directory.appendingPathComponent("connections.json") }

    /// What the app knows about its keys: names, public halves, fingerprints.
    static var keys: URL { directory.appendingPathComponent("keys.json") }

    /// The hosts the user has trusted, in OpenSSH's format. The Rust core
    /// reads and appends to it.
    static var knownHosts: URL { directory.appendingPathComponent("known_hosts") }

    /// Windows computers' Remote Desktop certificates, trusted on first use.
    static var rdpPins: URL { directory.appendingPathComponent("rdp_hosts") }
}

/// Read and write a Codable value as JSON, atomically, so a crash mid-write
/// never leaves half a file.
enum JSONFile {
    static func read<T: Decodable>(_ type: T.Type, from url: URL) -> T? {
        guard let data = try? Data(contentsOf: url) else { return nil }
        return try? JSONDecoder().decode(type, from: data)
    }

    static func write<T: Encodable>(_ value: T, to url: URL) throws {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        try encoder.encode(value).write(to: url, options: [.atomic, .completeFileProtection])
    }
}
