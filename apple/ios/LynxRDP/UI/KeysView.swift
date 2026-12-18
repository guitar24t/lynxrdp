import SwiftUI
import UniformTypeIdentifiers

/// The app's SSH keys: make one, import one, share a public half, delete.
struct KeysView: View {
    @Environment(KeyStore.self) private var keys
    @Environment(ConnectionStore.self) private var connections
    @Environment(\.dismiss) private var dismiss
    @State private var adding: Adding?
    @State private var error: String?

    enum Adding: Identifiable {
        case generate, paste
        var id: Self { self }
    }

    var body: some View {
        NavigationStack {
            List {
                ForEach(keys.keys) { key in
                    NavigationLink(value: key) {
                        VStack(alignment: .leading, spacing: 2) {
                            Label(key.name, systemImage: key.requiresBiometry ? "faceid" : "key")
                            Text(key.fingerprint)
                                .font(.system(.caption, design: .monospaced))
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                                .truncationMode(.middle)
                        }
                    }
                }
                .onDelete { offsets in
                    for i in offsets {
                        let id = keys.keys[i].id
                        connections.forgetKey(id)
                        keys.delete(id)
                    }
                }
                if let error {
                    Text(error).foregroundStyle(.red)
                }
            }
            .overlay {
                if keys.keys.isEmpty {
                    ContentUnavailableView(
                        "No keys",
                        systemImage: "key",
                        description: Text("Make a key here and add its public half to the computer's ~/.ssh/authorized_keys, or import one you already use.")
                    )
                }
            }
            .navigationTitle("Keys")
            .navigationDestination(for: StoredKey.self) { key in KeyDetail(key: key) }
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Done") { dismiss() }
                }
                ToolbarItem(placement: .primaryAction) {
                    Menu("Add", systemImage: "plus") {
                        Button("Make a new key", systemImage: "wand.and.stars") { adding = .generate }
                        Button("Import a key", systemImage: "square.and.arrow.down") { adding = .paste }
                    }
                }
            }
            .sheet(item: $adding) { kind in
                AddKey(kind: kind)
            }
        }
    }
}

private struct KeyDetail: View {
    let key: StoredKey

    var body: some View {
        Form {
            Section {
                Text(key.publicKey)
                    .font(.system(.footnote, design: .monospaced))
                    .textSelection(.enabled)
                ShareLink(item: key.publicKey + "\n") {
                    Label("Share the public key", systemImage: "square.and.arrow.up")
                }
                Button("Copy the public key", systemImage: "doc.on.doc") {
                    UIPasteboard.general.string = key.publicKey
                }
            } header: {
                Text("Public key")
            } footer: {
                Text("Add this line to ~/.ssh/authorized_keys on each computer this key should open. It is safe to share; the private half never leaves this device's Keychain.")
            }
            Section("Fingerprint") {
                Text(key.fingerprint)
                    .font(.system(.footnote, design: .monospaced))
                    .textSelection(.enabled)
            }
            if key.requiresBiometry {
                Section {
                    Label("Face ID or Touch ID is needed each time this key is used.", systemImage: "faceid")
                }
            }
        }
        .navigationTitle(key.name)
    }
}

private struct AddKey: View {
    let kind: KeysView.Adding
    @Environment(KeyStore.self) private var keys
    @Environment(\.dismiss) private var dismiss
    @State private var name = UIDevice.current.name
    @State private var requireBiometry = false
    @State private var text = ""
    @State private var passphrase = ""
    @State private var importing = false
    @State private var error: String?
    @State private var working = false

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("Name", text: $name)
                    Toggle("Require Face ID to use", isOn: $requireBiometry)
                }
                if kind == .paste {
                    Section {
                        TextField("-----BEGIN OPENSSH PRIVATE KEY-----", text: $text, axis: .vertical)
                            .font(.system(.caption, design: .monospaced))
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                            .lineLimit(4...12)
                        Button("Choose a file…", systemImage: "folder") { importing = true }
                        SecureField("Passphrase, if it has one", text: $passphrase)
                    } header: {
                        Text("Private key")
                    } footer: {
                        Text("The key is stored decrypted in this device's Keychain, which is its protection from now on. The passphrase is not kept.")
                    }
                } else {
                    Section {
                        Text("An Ed25519 key, which every OpenSSH from version 6.5 accepts.")
                            .foregroundStyle(.secondary)
                    }
                }
                if let error {
                    Section { Text(error).foregroundStyle(.red) }
                }
            }
            .navigationTitle(kind == .paste ? "Import a key" : "New key")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(kind == .paste ? "Import" : "Make") { add() }
                        .disabled(working || (kind == .paste && text.isEmpty))
                }
            }
            .fileImporter(isPresented: $importing, allowedContentTypes: [.data, .plainText]) { result in
                guard case .success(let url) = result else { return }
                let scoped = url.startAccessingSecurityScopedResource()
                defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                if let contents = try? String(contentsOf: url, encoding: .utf8) {
                    text = contents
                } else {
                    error = "That file is not a text key file."
                }
            }
        }
    }

    private func add() {
        working = true
        defer { working = false }
        do {
            if kind == .paste {
                _ = try keys.importKey(
                    text: text, passphrase: passphrase.isEmpty ? nil : passphrase,
                    name: name, requireBiometry: requireBiometry)
            } else {
                _ = try keys.generate(name: name, requireBiometry: requireBiometry)
            }
            dismiss()
        } catch {
            self.error = error.localizedDescription
        }
    }
}
