import SwiftUI

/// The saved connections. Tapping one connects.
struct ConnectionListView: View {
    @Environment(ConnectionStore.self) private var store
    @Environment(KeyStore.self) private var keys
    @State private var editing: Connection?
    @State private var showingKeys = false
    @State private var showingSettings = false
    @State private var session: SessionModel?
    @State private var terminal: TerminalModel?

    var body: some View {
        NavigationStack {
            List {
                ForEach(store.connections) { connection in
                    Button {
                        if connection.isTerminal {
                            terminal = TerminalModel(connection: connection, keys: keys)
                        } else {
                            session = SessionModel(connection: connection, keys: keys)
                        }
                    } label: {
                        ConnectionRow(connection: connection, key: keys.key(connection.keyID))
                    }
                    .swipeActions(edge: .trailing) {
                        Button("Delete", role: .destructive) { store.delete(connection.id) }
                        Button("Edit") { editing = connection }
                    }
                    .contextMenu {
                        Button("Edit", systemImage: "pencil") { editing = connection }
                        Button("Duplicate", systemImage: "plus.square.on.square") {
                            var copy = connection
                            copy.id = UUID()
                            copy.name = connection.title + " copy"
                            store.save(copy)
                        }
                        Button("Delete", systemImage: "trash", role: .destructive) { store.delete(connection.id) }
                    }
                }
            }
            .fullScreenCover(item: $terminal) { model in
                TerminalScreen(model: model) { terminal = nil }
            }
            .overlay {
                if store.connections.isEmpty {
                    ContentUnavailableView {
                        Label("No connections", systemImage: "desktopcomputer")
                    } description: {
                        Text("Add the computer you want to reach. LynxRDP connects over SSH to a desktop running the LynxRDP server.")
                    } actions: {
                        Button("Add a connection") { editing = Connection() }
                            .buttonStyle(.borderedProminent)
                    }
                }
            }
            .navigationTitle("LynxRDP")
            .toolbar {
                ToolbarItemGroup(placement: .topBarLeading) {
                    Button("Settings", systemImage: "gearshape") { showingSettings = true }
                        .accessibilityIdentifier("settings")
                    Button("Keys", systemImage: "key") { showingKeys = true }
                }
                ToolbarItem(placement: .primaryAction) {
                    Button("Add", systemImage: "plus") { editing = Connection() }
                }
            }
            .sheet(item: $editing) { connection in
                ConnectionEditor(connection: connection)
            }
            .sheet(isPresented: $showingKeys) {
                KeysView()
            }
            .sheet(isPresented: $showingSettings) {
                SettingsView()
            }
            .fullScreenCover(item: $session) { model in
                SessionScreen(model: model) { session = nil }
            }
        }
    }
}

private struct ConnectionRow: View {
    let connection: Connection
    let key: StoredKey?

    var body: some View {
        HStack(spacing: 12) {
            Image(systemName: connection.isTerminal ? "terminal" : "desktopcomputer")
                .font(.title2)
                .foregroundStyle(.tint)
                .frame(width: 36)
            VStack(alignment: .leading, spacing: 2) {
                Text(connection.title)
                    .font(.headline)
                    .foregroundStyle(.primary)
                Text(detail)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            }
        }
        .padding(.vertical, 4)
    }

    private var detail: String {
        var parts = ["\(connection.user)@\(connection.host)"]
        if let port = connection.sshPort, port != 22 { parts[0] += ":\(port)" }
        parts.append(key.map { "key \($0.name)" } ?? "password")
        if connection.isTerminal && connection.useRterm { parts.append("rterm") }
        return parts.joined(separator: " · ")
    }
}

extension SessionModel: Identifiable {
    nonisolated var id: ObjectIdentifier { ObjectIdentifier(self) }
}

extension TerminalModel: Identifiable {
    nonisolated var id: ObjectIdentifier { ObjectIdentifier(self) }
}
