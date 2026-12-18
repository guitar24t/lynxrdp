import SwiftUI

/// LynxRDP for iPhone and iPad: a connection list, the keys it connects
/// with, and full-screen sessions. The remote desktop itself, the SSH
/// client and the protocol are the Rust core's (crates/mobile); this app is
/// the view over them.
@main
struct LynxRDPApp: App {
    @State private var connections = ConnectionStore()
    @State private var keys = KeyStore()

    var body: some Scene {
        WindowGroup {
            ConnectionListView()
                .environment(connections)
                .environment(keys)
        }
    }
}
