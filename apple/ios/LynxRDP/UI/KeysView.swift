import SwiftUI
import UniformTypeIdentifiers

/// The app's SSH keys: make one, import one, share a public half, delete.
struct KeysView: View {
    @Environment(KeyStore.self) private var keys
    @Environment(ConnectionStore.self) private var connections
    @Environment(\.dismiss) private var dismiss
    @State private var adding: AddingKey?
    @State private var path: [StoredKey] = []

    var body: some View {
        NavigationStack(path: $path) {
            List {
                ForEach(keys.keys) { key in
                    NavigationLink(value: key) {
                        VStack(alignment: .leading, spacing: 2) {
                            Label(key.name, systemImage: key.requiresBiometry ? biometrySymbol : "key")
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
            }
            .overlay {
                if keys.keys.isEmpty {
                    ContentUnavailableView {
                        Label("No keys", systemImage: "key")
                    } description: {
                        Text("Import the key you already use from your computer, or make one here and add its public half to the computer's ~/.ssh/authorized_keys.")
                    } actions: {
                        Button("Import a Key") { adding = .importing }
                            .buttonStyle(.borderedProminent)
                        Button("Make a New Key") { adding = .generating }
                    }
                }
            }
            .navigationTitle("Keys")
            .navigationDestination(for: StoredKey.self) { key in KeyDetail(key: key) }
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Done") { dismiss() }
                }
                ToolbarItem(placement: .primaryAction) {
                    AddKeyMenu(adding: $adding)
                }
            }
            .addKeySheet($adding) { key in
                // A new key's public half is what the user wants next.
                path = [key]
            }
        }
    }
}

/// Which way of adding a key is open.
enum AddingKey: Identifiable {
    case importing, generating
    var id: Self { self }
}

/// The + menu: import a key, or make one.
struct AddKeyMenu: View {
    @Binding var adding: AddingKey?

    var body: some View {
        Menu("Add", systemImage: "plus") {
            Button("Import a Key", systemImage: "square.and.arrow.down") { adding = .importing }
            Button("Make a New Key", systemImage: "wand.and.stars") { adding = .generating }
        }
    }
}

extension View {
    /// The sheet for adding a key, calling `added` with the key once kept.
    func addKeySheet(_ adding: Binding<AddingKey?>, added: @escaping (StoredKey) -> Void) -> some View {
        sheet(item: adding) { kind in
            switch kind {
            case .importing: ImportKeyView(onAdded: added)
            case .generating: NewKeyView(onAdded: added)
            }
        }
    }
}

private var biometrySymbol: String { BiometryKind.current?.symbol ?? "lock" }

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
                FingerprintText(key.fingerprint)
            }
            if key.requiresBiometry {
                Section {
                    Label("\(BiometryKind.current?.name ?? "Touch ID or Face ID") is needed each time this key is used.",
                          systemImage: biometrySymbol)
                }
            }
        }
        .navigationTitle(key.name)
    }
}

/// The name and biometry rows both ways of adding a key share.
private struct KeyOptions: View {
    @Binding var name: String
    @Binding var requireBiometry: Bool

    var body: some View {
        LabeledContent("Name") {
            TextField("Name", text: $name, prompt: Text("Key name"))
                .multilineTextAlignment(.trailing)
                .accessibilityIdentifier("key-name")
        }
        if let kind = BiometryKind.current {
            Toggle("Require \(kind.name) to use", isOn: $requireBiometry)
        }
    }
}

/// Make an Ed25519 key here.
struct NewKeyView: View {
    var onAdded: (StoredKey) -> Void = { _ in }
    @Environment(KeyStore.self) private var keys
    @Environment(\.dismiss) private var dismiss
    @State private var name = UIDevice.current.name
    @State private var requireBiometry = false
    @State private var error: String?

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    KeyOptions(name: $name, requireBiometry: $requireBiometry)
                } footer: {
                    Text("An Ed25519 key, which every OpenSSH since 6.5 accepts. Its private half never leaves this device. Next, add its public half to ~/.ssh/authorized_keys on your computer.")
                }
                if let error {
                    Section { Text(error).foregroundStyle(.red) }
                }
            }
            .navigationTitle("New Key")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Make") {
                        do {
                            let key = try keys.generate(name: name, requireBiometry: requireBiometry)
                            dismiss()
                            onAdded(key)
                        } catch {
                            self.error = sentence(error)
                        }
                    }
                }
            }
        }
    }
}

/// Bring in a key the user already has: pasted, from a file, dropped in, or
/// typed. It is read as soon as it arrives, so the user sees at once whether
/// it is a private key, what it is, and whether it needs a passphrase --
/// and is asked for one only if it does.
struct ImportKeyView: View {
    var onAdded: (StoredKey) -> Void = { _ in }
    @Environment(KeyStore.self) private var keys
    @Environment(\.dismiss) private var dismiss

    @State private var text = ""
    @State private var facts: KeyFacts?
    @State private var problem: String?
    @State private var name = ""
    @State private var passphrase = ""
    @State private var requireBiometry = false
    @State private var choosingFile = false
    @State private var working = false
    /// The pasteboard's change count when the key was pasted, so the key can
    /// be cleared from it afterwards if nothing else has been copied since.
    @State private var pastedAt: Int?
    @FocusState private var passphraseFocused: Bool

    var body: some View {
        NavigationStack {
            Form {
                if let facts {
                    found(facts)
                } else {
                    source
                }
                if let problem {
                    Section {
                        Label(problem, systemImage: "exclamationmark.triangle.fill")
                            .foregroundStyle(.red)
                            .accessibilityIdentifier("import-problem")
                    }
                }
            }
            .navigationTitle("Import a Key")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Import") { importKey() }
                        .disabled(!canImport)
                }
            }
            .fileImporter(isPresented: $choosingFile, allowedContentTypes: [.data, .text]) { result in
                switch result {
                case .success(let url): take(file: url)
                case .failure(let error): problem = sentence(error)
                }
            }
            .dropDestination(for: Data.self) { items, _ in
                guard let data = items.first else { return false }
                take(data: data)
                return true
            }
        }
    }

    // MARK: Getting the key

    private var source: some View {
        Group {
            Section {
                PasteButton(payloadType: String.self) { strings in
                    Task { @MainActor in
                        pastedAt = UIPasteboard.general.changeCount
                        take(text: strings.first ?? "")
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                Button("Choose a File…", systemImage: "folder") { choosingFile = true }
            } header: {
                Text("Your private key")
            } footer: {
                Text("The key is a file in ~/.ssh on your computer, usually id_ed25519, id_ecdsa or id_rsa -- the one without \".pub\". On a Mac, copy it with\n\npbcopy < ~/.ssh/id_ed25519\n\nand tap Paste here: the Mac's clipboard reaches this device by Handoff. Or AirDrop the file, save it to Files, and choose it.")
            }
            Section("Or type or paste it here") {
                TextField("-----BEGIN OPENSSH PRIVATE KEY-----", text: $text, axis: .vertical)
                    .font(.system(.caption, design: .monospaced))
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .lineLimit(3...10)
                    .accessibilityIdentifier("key-text")
                    .onChange(of: text) { _, new in read(new, quietly: true) }
            }
        }
    }

    // MARK: What was found

    @ViewBuilder
    private func found(_ facts: KeyFacts) -> some View {
        Section {
            LabeledContent("Type", value: facts.algorithm.map(Self.describe) ?? "Shown once unlocked")
            if let fingerprint = facts.fingerprint {
                FingerprintText(fingerprint)
            }
            Button("Use a Different Key", systemImage: "arrow.uturn.backward") { startOver() }
        } header: {
            Text("Key found")
        }
        if facts.encrypted {
            Section {
                SecureField("Passphrase", text: $passphrase)
                    .textContentType(.password)
                    .focused($passphraseFocused)
                    .submitLabel(.done)
                    .onSubmit { if canImport { importKey() } }
                    .accessibilityIdentifier("passphrase")
            } header: {
                Text("Passphrase")
            } footer: {
                Text("This key is protected by a passphrase. It is used once, to read the key, and not kept: from then on the key is in this device's Keychain, which protects it.")
            }
        }
        Section {
            KeyOptions(name: $name, requireBiometry: $requireBiometry)
        }
    }

    private var canImport: Bool {
        guard let facts, !working else { return false }
        return !facts.encrypted || !passphrase.isEmpty
    }

    private func take(file url: URL) {
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        guard let data = try? Data(contentsOf: url) else {
            problem = "That file could not be read."
            return
        }
        take(data: data)
    }

    private func take(data: Data) {
        // A private key is a few kilobytes of text; anything else is not one.
        guard data.count < 64 * 1024, let string = String(data: data, encoding: .utf8) else {
            problem = "That is not a private key file: an SSH key is a short text file."
            return
        }
        take(text: string)
    }

    private func take(text new: String) {
        text = new
        read(new, quietly: false)
    }

    /// Read the text as a key. Typing is read quietly: a half-typed key is
    /// not yet an error.
    private func read(_ string: String, quietly: Bool) {
        let trimmed = string.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            problem = nil
            return
        }
        do {
            let found = try inspectKey(privateKey: trimmed)
            problem = nil
            passphrase = ""
            if name.isEmpty { name = found.comment ?? "Imported key" }
            facts = found
            passphraseFocused = found.encrypted
        } catch {
            if !quietly || trimmed.contains("-----END") || trimmed.hasPrefix("ssh-") {
                problem = sentence(error)
            }
        }
    }

    private func startOver() {
        facts = nil
        text = ""
        passphrase = ""
        name = ""
        problem = nil
        pastedAt = nil
    }

    private func importKey() {
        working = true
        defer { working = false }
        do {
            let key = try keys.importKey(
                text: text, passphrase: facts?.encrypted == true ? passphrase : nil,
                name: name, requireBiometry: requireBiometry)
            // The private key should not stay on the clipboard, where other
            // apps -- and, by Handoff, other devices -- can read it.
            if let pastedAt, UIPasteboard.general.changeCount == pastedAt {
                UIPasteboard.general.items = []
            }
            text = ""
            passphrase = ""
            dismiss()
            onAdded(key)
        } catch {
            problem = sentence(error)
            if facts?.encrypted == true { passphraseFocused = true }
        }
    }

    static func describe(_ algorithm: String) -> String {
        switch algorithm {
        case "ssh-ed25519": "Ed25519"
        case "ssh-rsa", "rsa-sha2-256", "rsa-sha2-512": "RSA"
        case let a where a.hasPrefix("ecdsa-sha2-"): "ECDSA " + a.dropFirst("ecdsa-sha2-".count).uppercased()
        default: algorithm
        }
    }
}

/// An error as a sentence: the core's messages start in lower case, to read
/// well after a colon on a terminal.
func sentence(_ error: Error) -> String {
    let text = error.localizedDescription
    guard let first = text.first else { return text }
    let capitalised = first.uppercased() + text.dropFirst()
    return capitalised.hasSuffix(".") ? capitalised : capitalised + "."
}
