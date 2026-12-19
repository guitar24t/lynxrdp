import SwiftUI

/// Add or change a saved connection.
struct ConnectionEditor: View {
    @Environment(ConnectionStore.self) private var store
    @Environment(KeyStore.self) private var keys
    @Environment(\.dismiss) private var dismiss

    @State private var connection: Connection
    @State private var sshPort: String
    @State private var remotePort: String
    @State private var rdpPort: String
    @State private var vncPort: String
    /// What the last "forget" did.
    @State private var note: String?
    @State private var width: String
    @State private var height: String
    @State private var options: String
    @State private var error: String?
    @State private var showingKeys = false
    @State private var adding: AddingKey?

    init(connection: Connection) {
        _connection = State(initialValue: connection)
        _sshPort = State(initialValue: connection.sshPort.map(String.init) ?? "")
        _rdpPort = State(initialValue: connection.rdpPort.map(String.init) ?? "")
        _vncPort = State(initialValue: connection.vncPort.map(String.init) ?? "")
        _remotePort = State(initialValue: connection.remotePort.map(String.init) ?? "")
        _width = State(initialValue: connection.width.map(String.init) ?? "")
        _height = State(initialValue: connection.height.map(String.init) ?? "")
        _options = State(initialValue: connection.sshOptions.joined(separator: "\n"))
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Picker("Kind", selection: $connection.kind) {
                        Text("LynxRDP").tag(Connection.Kind.lynx)
                        Text("Windows").tag(Connection.Kind.windows)
                        Text("VNC").tag(Connection.Kind.vnc)
                        Text("Terminal").tag(Connection.Kind.terminal)
                    }
                    .pickerStyle(.segmented)
                    .accessibilityIdentifier("kind")
                } footer: {
                    Text(connection.isWindows
                        ? "A Windows computer's own Remote Desktop, on your network or over a VPN. Turn it on in the computer's Settings > System > Remote Desktop. Sign in as Windows knows you: an account name, DOMAIN\\user, or a Microsoft account's e-mail address, with its password rather than the PIN."
                        : connection.isVnc
                        ? "A Mac's Screen Sharing -- turn it on in the Mac's Settings > General > Sharing, and sign in with your Mac account -- or any VNC server, with its VNC password."
                        : connection.isTerminal
                        ? "A terminal on any computer you can reach over SSH: its shell, or an rterm session that goes on running when you disconnect. Nothing needs installing there, except rterm for its sessions."
                        : "A desktop on a Linux server running LynxRDP, reached over SSH.")
                }
                Section {
                    TextField("Name (optional)", text: $connection.name)
                    TextField("Host", text: $connection.host)
                        .accessibilityIdentifier("host")
                        .textContentType(.URL)
                        .keyboardType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    TextField(userTitle, text: $connection.user)
                        .accessibilityIdentifier("user")
                        .textContentType(.username)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    if connection.isWindows {
                        TextField("Port", text: $rdpPort, prompt: Text("3389"))
                            .accessibilityIdentifier("rdpPort")
                            .keyboardType(.numberPad)
                    } else if connection.isVnc {
                        TextField("VNC port", text: $vncPort, prompt: Text("5900"))
                            .accessibilityIdentifier("vncPort")
                            .keyboardType(.numberPad)
                    } else {
                        TextField("SSH port", text: $sshPort, prompt: Text("22"))
                            .accessibilityIdentifier("sshPort")
                            .keyboardType(.numberPad)
                    }
                }
                if connection.isWindows {
                    windowsSections
                } else if connection.isVnc {
                    vncSections
                } else if connection.isTerminal {
                    keySection
                    Section {
                        Toggle("Use rterm sessions", isOn: $connection.useRterm)
                            .accessibilityIdentifier("useRterm")
                    } footer: {
                        Text("Connecting lists the computer's rterm sessions to attach to, or starts one. A session keeps running when you disconnect, and connecting again picks it up as it was. Ctrl-\\ detaches.")
                    }
                } else {
                    keySection
                }
                Section("Advanced") {
                    if !connection.isTerminal {
                        HStack {
                            TextField("Width", text: $width)
                            Text("×")
                            TextField("Height", text: $height)
                        }
                        .keyboardType(.numberPad)
                    }
                    if connection.kind == .lynx {
                        TextField("LynxRDP port", text: $remotePort, prompt: Text("3390"))
                            .keyboardType(.numberPad)
                    }
                    if connection.usesSSH {
                        TextField("SSH options, one per line", text: $options, axis: .vertical)
                            .font(.system(.body, design: .monospaced))
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                            .lineLimit(2...6)
                    }
                }
                if let error {
                    Section { Text(error).foregroundStyle(.red) }
                }
            }
            .navigationTitle(connection.host.isEmpty ? "New connection" : connection.title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save") { save() }
                }
            }
            .sheet(isPresented: $showingKeys) { KeysView() }
            // A key added here is the one this connection uses.
            .addKeySheet($adding) { key in connection.keyID = key.id }
        }
    }

    private var windowsSections: some View {
        Group {
            Section {
                Toggle(rememberTitle, isOn: $connection.rememberPassword)
                    .accessibilityIdentifier("rememberPassword")
                Toggle("Play the computer's sound", isOn: $connection.sound)
            } footer: {
                Text("A remembered password is kept in this device's Keychain\(BiometryKind.current.map { ", behind \($0.name)," } ?? ""), for this connection only. Otherwise it is asked for each time.")
            }
            Section {
                Button("Forget This Computer's Certificate", systemImage: "checkmark.shield") {
                    forgetCertificate()
                }
                .disabled(connection.host.trimmingCharacters(in: .whitespaces).isEmpty)
            } footer: {
                Text(note ?? "The first connection shows the computer's certificate and asks whether to trust it; a different one later is refused. If Windows renewed it, forget it here to be asked again.")
            }
        }
    }

    private var userTitle: String {
        switch connection.kind {
        case .windows: "Windows account (optional)"
        case .vnc: connection.throughSSH ? "Mac or SSH account" : "Mac account (optional)"
        case .lynx, .terminal: "User"
        }
    }

    private var vncSections: some View {
        Group {
            Section {
                Toggle("Through SSH", isOn: $connection.throughSSH)
                    .accessibilityIdentifier("throughSSH")
                if connection.throughSSH {
                    TextField("SSH port", text: $sshPort, prompt: Text("22"))
                        .accessibilityIdentifier("sshPort")
                        .keyboardType(.numberPad)
                }
            } footer: {
                Text("VNC itself is not encrypted, and nothing proves which computer answered. Through SSH it is, and the computer's host key is checked: a Mac needs Remote Login on too, in Settings > General > Sharing.")
            }
            if connection.throughSSH {
                keySection
            }
            Section {
                Toggle(rememberTitle, isOn: $connection.rememberPassword)
                    .accessibilityIdentifier("rememberPassword")
            } footer: {
                Text("A remembered password is kept in this device's Keychain\(BiometryKind.current.map { ", behind \($0.name)," } ?? ""), for this connection only. Otherwise it is asked for each time.")
            }
        }
    }

    private var rememberTitle: String {
        BiometryKind.current.map { "Remember the password (\($0.name))" } ?? "Remember the password"
    }

    private func forgetCertificate() {
        do {
            let forgot = try LynxRDP.forgetCertificate(
                pinsPath: AppFiles.rdpPins.path, host: connection.host, port: UInt16(rdpPort))
            note = forgot
                ? "Forgotten: the next connection shows the computer's certificate and asks again."
                : "No certificate was trusted for this computer yet."
        } catch {
            note = error.localizedDescription
        }
    }

    private var keySection: some View {
                Section {
                    Picker("Key", selection: $connection.keyID) {
                        Text("None: ask for a password").tag(UUID?.none)
                        ForEach(keys.keys) { key in
                            Text(key.name).tag(UUID?.some(key.id))
                        }
                    }
                    Button("Import a Key…", systemImage: "square.and.arrow.down") { adding = .importing }
                    Button("Make a New Key…", systemImage: "wand.and.stars") { adding = .generating }
                    if !keys.keys.isEmpty {
                        Button("Manage Keys…", systemImage: "key") { showingKeys = true }
                    }
                } footer: {
                    Text("Import the key you already use for this computer, or make one and put its public half in ~/.ssh/authorized_keys there. Without a key, LynxRDP asks for the password each time and never stores it.")
                }
    }

    private func save() {
        var c = connection
        c.host = c.host.trimmingCharacters(in: .whitespaces)
        c.user = c.user.trimmingCharacters(in: .whitespaces)
        do {
            c.sshPort = try port(sshPort, "SSH port")
            c.remotePort = try port(remotePort, "LynxRDP port")
            c.rdpPort = try port(rdpPort, "port")
            c.vncPort = try port(vncPort, "VNC port")
            c.width = try number(width, "width")
            c.height = try number(height, "height")
        } catch let e as Problem {
            error = e.message
            return
        } catch {
            return
        }
        c.sshOptions = options
            .split(whereSeparator: \.isNewline)
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .map { $0.hasPrefix("-o") ? String($0.dropFirst(2)).trimmingCharacters(in: .whitespaces) : $0 }
            .filter { !$0.isEmpty }
        if let problem = c.problem {
            error = problem
            return
        }
        // Not remembering any more means forgetting what was remembered.
        if !c.remembersPassword {
            PasswordKeychain.delete(for: c.id)
        }
        store.save(c)
        dismiss()
    }

    private struct Problem: Error { let message: String }

    private func port(_ text: String, _ what: String) throws -> UInt16? {
        let t = text.trimmingCharacters(in: .whitespaces)
        if t.isEmpty { return nil }
        guard let n = UInt16(t), n > 0 else { throw Problem(message: "The \(what) must be a number from 1 to 65535.") }
        return n
    }

    private func number(_ text: String, _ what: String) throws -> UInt16? {
        let t = text.trimmingCharacters(in: .whitespaces)
        if t.isEmpty { return nil }
        guard let n = UInt16(t) else { throw Problem(message: "The \(what) must be a whole number.") }
        return n
    }
}
