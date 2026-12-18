import Foundation
import Observation

/// A saved connection: where and how to connect. Never a password or a
/// passphrase -- the key it uses is named by id, and its private half is in
/// the Keychain.
struct Connection: Codable, Identifiable, Hashable {
    var id = UUID()
    var name: String = ""
    var host: String = ""
    var user: String = ""
    var sshPort: UInt16?
    /// The LynxRDP port on the server's loopback interface.
    var remotePort: UInt16?
    var keyID: UUID?
    /// `Keyword=value` SSH options, as the desktop's saved connections take.
    var sshOptions: [String] = []
    /// The desktop size to ask for; `nil` picks one for this device.
    var width: UInt16?
    var height: UInt16?

    var title: String {
        if !name.trimmingCharacters(in: .whitespaces).isEmpty { return name }
        return user.isEmpty ? host : "\(user)@\(host)"
    }

    /// Why this cannot be saved yet, if it cannot.
    var problem: String? {
        if host.trimmingCharacters(in: .whitespaces).isEmpty { return "Enter the host." }
        if host.contains(where: \.isWhitespace) { return "The host must not contain spaces." }
        if user.trimmingCharacters(in: .whitespaces).isEmpty { return "Enter the user name." }
        if (width == nil) != (height == nil) { return "Give both a width and a height, or neither." }
        if let w = width, let h = height, w < 640 || h < 480 {
            return "The desktop must be at least 640x480."
        }
        return nil
    }
}

/// The saved connections, kept in `connections.json`.
@Observable
final class ConnectionStore {
    private(set) var connections: [Connection]
    private let url: URL

    init(url: URL = AppFiles.connections) {
        self.url = url
        connections = JSONFile.read([Connection].self, from: url) ?? []
    }

    func save(_ connection: Connection) {
        if let i = connections.firstIndex(where: { $0.id == connection.id }) {
            connections[i] = connection
        } else {
            connections.append(connection)
        }
        persist()
    }

    func delete(_ id: Connection.ID) {
        connections.removeAll { $0.id == id }
        persist()
    }

    func deleteAll() {
        connections = []
        persist()
    }

    /// Forget a deleted key wherever a connection used it.
    func forgetKey(_ keyID: UUID) {
        for i in connections.indices where connections[i].keyID == keyID {
            connections[i].keyID = nil
        }
        persist()
    }

    private func persist() {
        do {
            try JSONFile.write(connections, to: url)
        } catch {
            NSLog("LynxRDP: could not save connections: \(error)")
        }
    }
}
