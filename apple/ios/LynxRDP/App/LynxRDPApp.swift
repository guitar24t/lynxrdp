import SwiftUI

/// LynxRDP for iPhone and iPad: a connection list, the keys it connects
/// with, and full-screen sessions. The remote desktop itself, the SSH
/// client and the protocol are the Rust core's (crates/mobile); this app is
/// the view over them.
@main
struct LynxRDPApp: App {
    @State private var app = AppModel()

    var body: some Scene {
        WindowGroup {
            ConnectionListView()
                .environment(app.connections)
                .environment(app.keys)
                .environment(app.lock)
        }
    }
}

/// What the whole app shares: its stores, its lock, and the window the lock
/// shows in.
@MainActor
final class AppModel {
    let connections: ConnectionStore
    let keys: KeyStore
    let lock: AppLock
    private var cover: LockCover?

    init() {
        AppFiles.forgetPreviousInstall()
        connections = ConnectionStore()
        keys = KeyStore()
        lock = AppLock(store: AppFiles.isScratch ? MemoryPINStore() : KeychainPINStore())
        cover = LockCover(lock: lock) { [unowned self] in
            AnyView(LockScreen(onErase: { self.eraseEverything() }).environment(self.lock))
        }
    }

    /// For a forgotten PIN: everything the app keeps goes -- keys,
    /// connections, trusted hosts and the PIN -- and it starts afresh. What
    /// it protected is gone with it, so nothing is given away.
    func eraseEverything() {
        keys.deleteAll()
        PasswordKeychain.deleteAll()
        connections.deleteAll()
        try? FileManager.default.removeItem(at: AppFiles.rdpPins)
        try? FileManager.default.removeItem(at: AppFiles.knownHosts)
        lock.disable()
    }
}

/// The lock's window: above every other window of each of the app's scenes,
/// so it covers a session's full-screen desktop and any sheet as well as the
/// connection list. It shows the PIN pad while the app is locked, and a
/// plain cover while the app is not in front.
@MainActor
final class LockCover {
    private let lock: AppLock
    private let content: () -> AnyView
    private var windows: [ObjectIdentifier: UIWindow] = [:]
    private var showing: Bool
    private var observers: [NSObjectProtocol] = []

    init(lock: AppLock, content: @escaping () -> AnyView) {
        self.lock = lock
        self.content = content
        showing = lock.isLocked
        lock.onChange = { [weak self] show in self?.show(show) }

        let center = NotificationCenter.default
        func on(_ name: Notification.Name, _ body: @escaping @MainActor (Notification) -> Void) {
            observers.append(center.addObserver(forName: name, object: nil, queue: .main) { note in
                MainActor.assumeIsolated { body(note) }
            })
        }
        on(UIApplication.willResignActiveNotification) { [weak lock] _ in lock?.didResignActive() }
        on(UIApplication.didEnterBackgroundNotification) { [weak lock] _ in lock?.didEnterBackground() }
        on(UIApplication.willEnterForegroundNotification) { [weak lock] _ in lock?.willEnterForeground() }
        on(UIApplication.didBecomeActiveNotification) { [weak lock] _ in lock?.didBecomeActive() }
        // A scene that arrives while locked -- the first, at launch, or a
        // second iPad window -- is covered before it draws.
        on(UIScene.willConnectNotification) { [weak self] note in
            guard let self, let scene = note.object as? UIWindowScene else { return }
            self.apply(to: scene)
        }
        on(UIScene.didDisconnectNotification) { [weak self] note in
            guard let scene = note.object as? UIScene else { return }
            self?.windows[ObjectIdentifier(scene)] = nil
        }
    }

    private func show(_ show: Bool) {
        showing = show
        for case let scene as UIWindowScene in UIApplication.shared.connectedScenes {
            apply(to: scene)
        }
    }

    private func apply(to scene: UIWindowScene) {
        let id = ObjectIdentifier(scene)
        if showing {
            let window = windows[id] ?? makeWindow(scene)
            windows[id] = window
            window.isHidden = false
            if lock.isLocked, !window.isKeyWindow {
                // Typing goes to the PIN pad, not to a field or desktop
                // underneath; and the keyboard, which would draw above
                // this window, goes away.
                UIApplication.shared.sendAction(#selector(UIResponder.resignFirstResponder), to: nil, from: nil, for: nil)
                window.makeKey()
            }
        } else if let window = windows[id], !window.isHidden {
            let wasKey = window.isKeyWindow
            window.isHidden = true
            if wasKey {
                scene.windows.last { $0 !== window && !$0.isHidden }?.makeKey()
            }
        }
    }

    private func makeWindow(_ scene: UIWindowScene) -> UIWindow {
        let window = UIWindow(windowScene: scene)
        window.windowLevel = .alert + 1
        let host = UIHostingController(rootView: content())
        host.view.backgroundColor = .systemBackground
        window.rootViewController = host
        return window
    }
}
