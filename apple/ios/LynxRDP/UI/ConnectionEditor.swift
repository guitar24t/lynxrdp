import SwiftUI

/// Add or change a saved connection.
struct ConnectionEditor: View {
    @Environment(ConnectionStore.self) private var store
    @Environment(KeyStore.self) private var keys
    @Environment(\.dismiss) private var dismiss

    @State private var connection: Connection
    @State private var sshPort: String
    @State private var remotePort: String
    @State private var width: String
    @State private var height: String
    @State private var options: String
    @State private var error: String?
    @State private var showingKeys = false
    @State private var adding: AddingKey?

    init(connection: Connection) {
        _connection = State(initialValue: connection)
        _sshPort = State(initialValue: connection.sshPort.map(String.init) ?? "")
        _remotePort = State(initialValue: connection.remotePort.map(String.init) ?? "")
        _width = State(initialValue: connection.width.map(String.init) ?? "")
        _height = State(initialValue: connection.height.map(String.init) ?? "")
        _options = State(initialValue: connection.sshOptions.joined(separator: "\n"))
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("Name (optional)", text: $connection.name)
                    TextField("Host", text: $connection.host)
                        .accessibilityIdentifier("host")
                        .textContentType(.URL)
                        .keyboardType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    TextField("User", text: $connection.user)
                        .accessibilityIdentifier("user")
                        .textContentType(.username)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    TextField("SSH port", text: $sshPort, prompt: Text("22"))
                        .accessibilityIdentifier("sshPort")
                        .keyboardType(.numberPad)
                }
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
                Section("Advanced") {
                    HStack {
                        TextField("Width", text: $width)
                        Text("×")
                        TextField("Height", text: $height)
                    }
                    .keyboardType(.numberPad)
                    TextField("LynxRDP port", text: $remotePort, prompt: Text("3390"))
                        .keyboardType(.numberPad)
                    TextField("SSH options, one per line", text: $options, axis: .vertical)
                        .font(.system(.body, design: .monospaced))
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .lineLimit(2...6)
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

    private func save() {
        var c = connection
        c.host = c.host.trimmingCharacters(in: .whitespaces)
        c.user = c.user.trimmingCharacters(in: .whitespaces)
        do {
            c.sshPort = try port(sshPort, "SSH port")
            c.remotePort = try port(remotePort, "LynxRDP port")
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
