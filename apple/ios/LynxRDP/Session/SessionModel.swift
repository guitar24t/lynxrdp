import Foundation
import Observation
import UIKit

/// One session's state, for the UI: connecting, connected, or over and why.
/// Main-actor bound: the UI reads it, and the core's events reach it only by
/// hopping to the main thread.
@MainActor
@Observable
final class SessionModel {
    enum State: Equatable {
        case connecting
        case connected
        /// Closed, by the user or the server; `reason` says which.
        case ended(String)
        /// Could not connect, or lost the link.
        case failed(String)
    }

    let connection: Connection
    private(set) var state: State = .connecting
    /// The remote screen's size, in its pixels.
    private(set) var desktopSize: CGSize = .zero
    /// Seconds the link has been silent, while that is worth saying.
    private(set) var stalledSeconds: UInt32 = 0
    private(set) var roundTrip: UInt32?
    private(set) var notice: String?

    let prompts = PromptCenter()
    let renderer = Renderer()
    @ObservationIgnored private(set) var desktop: RemoteDesktop?
    @ObservationIgnored private lazy var bridge = SessionBridge(model: self, renderer: renderer)
    private let keyName: String?

    init(connection: Connection, keys: KeyStore) {
        self.connection = connection
        keyName = keys.key(connection.keyID)?.name
    }

    var isLive: Bool { state == .connected || state == .connecting }

    /// Connect, asking for a desktop of `size` pixels. Returns at once; the
    /// work, prompts included, happens off the main thread.
    func connect(size: (UInt16, UInt16)) {
        state = .connecting
        stalledSeconds = 0
        let connection = self.connection
        let keyName = self.keyName ?? "your key"
        let bridge = self.bridge
        let questions = AppQuestions(center: prompts)
        Task.detached(priority: .userInitiated) {
            do {
                var identity: Identity?
                if let keyID = connection.keyID {
                    // May ask for Face ID, so not on the main thread.
                    let data = try Keychain.load(id: keyID, reason: "Use \(keyName) to connect")
                    identity = Identity(privateKey: String(decoding: data, as: UTF8.self), passphrase: nil)
                }
                let settings = ConnectionSettings(
                    host: connection.host,
                    user: connection.user,
                    sshPort: connection.sshPort,
                    remotePort: connection.remotePort,
                    sshOptions: connection.sshOptions,
                    width: size.0,
                    height: size.1,
                    knownHostsPath: AppFiles.knownHosts.path
                )
                let desktop = try RemoteDesktop.connect(
                    settings: settings, identity: identity, questions: questions, events: bridge)
                bridge.attach(desktop)
                await MainActor.run {
                    self.desktop = desktop
                    if self.state == .connecting { self.state = .connected }
                }
            } catch MobileError.Cancelled {
                await MainActor.run { self.state = .ended("Cancelled.") }
            } catch {
                await MainActor.run { self.state = .failed(error.localizedDescription) }
            }
        }
    }

    /// Leave the desktop running on the server and close the connection.
    func disconnect() {
        prompts.cancelAll()
        bridge.detach()
        let desktop = self.desktop
        self.desktop = nil
        if state == .connected || state == .connecting {
            state = .ended("Disconnected. The desktop is still running.")
        }
        // Closing waits for the event thread; not on the main thread.
        DispatchQueue.global(qos: .userInitiated).async { desktop?.disconnect() }
    }

    func dismissNotice() { notice = nil }

    // Called by the bridge, on the main thread.
    fileprivate func resized(_ size: CGSize) { desktopSize = size }
    fileprivate func stalled(_ seconds: UInt32) { stalledSeconds = seconds }
    fileprivate func measured(_ millis: UInt32) { roundTrip = millis }
    fileprivate func told(_ text: String) { notice = text }
    fileprivate func ended(_ reason: String) {
        desktop = nil
        switch state {
        case .connecting, .connected: state = .failed(reason)
        default: break
        }
    }
}

/// The core's `SessionEvents`. Called on the core's event thread: pixels go
/// straight into the renderer there, everything for the UI hops to the main
/// thread.
final class SessionBridge: SessionEvents, @unchecked Sendable {
    private weak var model: SessionModel?
    private let renderer: Renderer?
    private let lock = NSLock()
    private var desktop: RemoteDesktop?
    /// A frame arrived before `connect` had returned the desktop to us, as
    /// the first one always does: copy the whole screen once we have it.
    private var copyAllOnAttach = false

    init(model: SessionModel, renderer: Renderer?) {
        self.model = model
        self.renderer = renderer
    }

    func attach(_ desktop: RemoteDesktop) {
        lock.lock()
        self.desktop = desktop
        let all = copyAllOnAttach
        copyAllOnAttach = false
        lock.unlock()
        if all { copyAll(from: desktop) }
    }

    func detach() {
        lock.lock()
        desktop = nil
        lock.unlock()
    }

    private func current() -> RemoteDesktop? {
        lock.lock()
        defer { lock.unlock() }
        if desktop == nil { copyAllOnAttach = true }
        return desktop
    }

    private func copyAll(from desktop: RemoteDesktop) {
        let size = desktop.size()
        frame(from: desktop, x: 0, y: 0, width: size.width, height: size.height)
    }

    private func frame(from desktop: RemoteDesktop, x: UInt32, y: UInt32, width: UInt32, height: UInt32) {
        let bytes = desktop.pixels(x: x, y: y, width: width, height: height)
        let size = desktop.size()
        let w = Int(min(width, size.width &- min(x, size.width)))
        let h = Int(min(height, size.height &- min(y, size.height)))
        renderer?.update(x: Int(x), y: Int(y), width: w, height: h, bytes: bytes)
    }

    func frame(x: UInt32, y: UInt32, width: UInt32, height: UInt32) {
        guard let desktop = current() else { return }
        frame(from: desktop, x: x, y: y, width: width, height: height)
    }

    func resized(width: UInt32, height: UInt32) {
        renderer?.resize(width: Int(width), height: Int(height))
        if let desktop = current() { copyAll(from: desktop) }
        DispatchQueue.main.async { [weak model] in
            model?.resized(CGSize(width: CGFloat(width), height: CGFloat(height)))
        }
    }

    func cursor(cursor: Cursor) {
        renderer?.setPointer(cursor)
    }

    func clipboard(text: String) {
        // Writing the pasteboard asks nothing of the user; reading it does,
        // which is why the other direction waits for the Paste button.
        DispatchQueue.main.async { UIPasteboard.general.string = text }
    }

    func roundTrip(millis: UInt32) {
        DispatchQueue.main.async { [weak model] in model?.measured(millis) }
    }

    func stalled(seconds: UInt32) {
        DispatchQueue.main.async { [weak model] in model?.stalled(seconds) }
    }

    func notice(text: String) {
        DispatchQueue.main.async { [weak model] in model?.told(text) }
    }

    func ended(reason: String) {
        detach()
        DispatchQueue.main.async { [weak model] in model?.ended(reason) }
    }
}
