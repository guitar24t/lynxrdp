import Foundation
import Observation

/// A saved connection: where and how to connect. Never a password or a
/// passphrase in here -- the key it uses is named by id, and its private
/// half is in the Keychain; a Windows or VNC password the user chose to
/// remember is in the Keychain too, under this connection's id.
struct Connection: Codable, Identifiable, Hashable {
    /// What a connection speaks.
    enum Kind: String, Codable, CaseIterable {
        /// A LynxRDP session on a Linux server, over SSH.
        case lynx
        /// A Windows computer's own Remote Desktop.
        case windows
        /// A VNC server: a Mac's Screen Sharing, or any other.
        case vnc
        /// A terminal on the host over SSH: its shell, or an rterm session.
        case terminal
    }

    var id = UUID()
    var name: String = ""
    var kind: Kind = .lynx
    var host: String = ""
    /// The SSH user, the Windows account, or a Mac's account (which is the
    /// SSH user too, through SSH).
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
    /// Remote Desktop's port; `nil` is 3389.
    var rdpPort: UInt16?
    /// Keep the Windows password in the Keychain, behind Touch ID or Face
    /// ID. Off unless the user turns it on.
    var rememberPassword = false
    /// Play the Windows computer's sound here.
    var sound = true
    /// The VNC server's port; `nil` is 5900.
    var vncPort: UInt16?
    /// Reach the VNC server through SSH to the host, with this connection's
    /// SSH settings and key, rather than directly, which VNC does not
    /// encrypt.
    var throughSSH = false
    /// A terminal lists the host's rterm sessions to attach to, rather than
    /// opening a plain shell.
    var useRterm = false

    init() {}

    /// Connections saved before Remote Desktop have none of its keys, and
    /// read as LynxRDP connections with its defaults.
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(UUID.self, forKey: .id)
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
        kind = try c.decodeIfPresent(Kind.self, forKey: .kind) ?? .lynx
        host = try c.decodeIfPresent(String.self, forKey: .host) ?? ""
        user = try c.decodeIfPresent(String.self, forKey: .user) ?? ""
        sshPort = try c.decodeIfPresent(UInt16.self, forKey: .sshPort)
        remotePort = try c.decodeIfPresent(UInt16.self, forKey: .remotePort)
        keyID = try c.decodeIfPresent(UUID.self, forKey: .keyID)
        sshOptions = try c.decodeIfPresent([String].self, forKey: .sshOptions) ?? []
        width = try c.decodeIfPresent(UInt16.self, forKey: .width)
        height = try c.decodeIfPresent(UInt16.self, forKey: .height)
        rdpPort = try c.decodeIfPresent(UInt16.self, forKey: .rdpPort)
        rememberPassword = try c.decodeIfPresent(Bool.self, forKey: .rememberPassword) ?? false
        sound = try c.decodeIfPresent(Bool.self, forKey: .sound) ?? true
        vncPort = try c.decodeIfPresent(UInt16.self, forKey: .vncPort)
        throughSSH = try c.decodeIfPresent(Bool.self, forKey: .throughSSH) ?? false
        useRterm = try c.decodeIfPresent(Bool.self, forKey: .useRterm) ?? false
    }

    var isWindows: Bool { kind == .windows }
    var isVnc: Bool { kind == .vnc }
    var isTerminal: Bool { kind == .terminal }
    /// Whether connecting makes an SSH connection, with this connection's
    /// SSH user, port and key.
    var usesSSH: Bool { kind == .lynx || isTerminal || (isVnc && throughSSH) }
    /// Whether the password that signs in is kept in the Keychain.
    var remembersPassword: Bool { (isWindows || isVnc) && rememberPassword }

    var title: String {
        if !name.trimmingCharacters(in: .whitespaces).isEmpty { return name }
        return user.isEmpty ? host : "\(user)@\(host)"
    }

    /// Why this cannot be saved yet, if it cannot.
    var problem: String? {
        if host.trimmingCharacters(in: .whitespaces).isEmpty { return "Enter the host." }
        if host.contains(where: \.isWhitespace) { return "The host must not contain spaces." }
        // A Windows or Mac account may be left out, and is asked for; SSH
        // needs one.
        if usesSSH && user.trimmingCharacters(in: .whitespaces).isEmpty { return "Enter the user name." }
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
        PasswordKeychain.delete(for: id)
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
