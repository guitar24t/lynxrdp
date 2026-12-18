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
        if let scratch = ProcessInfo.processInfo.environment["LYNXRDP_DATA_DIR"], !scratch.isEmpty {
            url = FileManager.default.temporaryDirectory.appendingPathComponent(scratch, isDirectory: true)
        } else {
            url = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
                .appendingPathComponent("LynxRDP", isDirectory: true)
        }
        try? FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        return url
    }

    /// Saved connections.
    static var connections: URL { directory.appendingPathComponent("connections.json") }

    /// What the app knows about its keys: names, public halves, fingerprints.
    static var keys: URL { directory.appendingPathComponent("keys.json") }

    /// The hosts the user has trusted, in OpenSSH's format. The Rust core
    /// reads and appends to it.
    static var knownHosts: URL { directory.appendingPathComponent("known_hosts") }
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
