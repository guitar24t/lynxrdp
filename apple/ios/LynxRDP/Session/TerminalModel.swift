import Foundation
import Observation
import SwiftTerm
import UIKit

/// One terminal's state, for the UI: connecting, choosing an rterm session,
/// connected, or over and why. Main-actor bound, as `SessionModel` is: the
/// core's events reach it by hopping to the main thread.
@MainActor
@Observable
final class TerminalModel {
    enum State: Equatable {
        case connecting
        /// Asking which of the host's rterm sessions to attach to.
        case choosing
        case connected
        /// Over, and nothing to reconnect to unasked: the shell ended, rterm
        /// was detached from, or the user closed it.
        case ended(String)
        /// Could not connect, or lost the link.
        case failed(String)
    }

    let connection: Connection
    private(set) var state: State = .connecting
    /// What the host's rterm has, while a session is being chosen.
    private(set) var listing: RtermListing?
    /// The rterm session attached to: what reconnecting attaches to again,
    /// without asking.
    private(set) var rtermSession: String?
    let prompts = PromptCenter()
    @ObservationIgnored let bridge = TerminalBridge()
    @ObservationIgnored private var terminal: SshTerminal?
    /// The terminal's size, as its view last said.
    @ObservationIgnored private var cols: UInt16 = 80
    @ObservationIgnored private var rows: UInt16 = 24
    private let keyName: String?

    init(connection: Connection, keys: KeyStore) {
        self.connection = connection
        keyName = keys.key(connection.keyID)?.name
        bridge.model = self
    }

    var isLive: Bool { state == .connected || state == .connecting || state == .choosing }

    /// Connect, then open the shell, attach to the rterm session chosen
    /// before, or ask which. Returns at once; the work, prompts included,
    /// happens off the main thread.
    func connect() {
        state = .connecting
        listing = nil
        let connection = self.connection
        let keyName = self.keyName ?? "your key"
        let questions = AppQuestions(center: prompts)
        let attachTo = rtermSession
        let bridge = self.bridge
        Task.detached(priority: .userInitiated) {
            do {
                var identity: Identity?
                if let keyID = connection.keyID {
                    // May ask for Face ID, so not on the main thread.
                    let data = try Keychain.load(id: keyID, reason: "Use \(keyName) to connect")
                    identity = Identity(privateKey: String(decoding: data, as: UTF8.self), passphrase: nil)
                }
                let settings = ConnectionSettings(
                    protocol: .lynx,
                    host: connection.host,
                    user: connection.user,
                    sshPort: connection.sshPort,
                    remotePort: nil,
                    sshOptions: connection.sshOptions,
                    width: nil,
                    height: nil,
                    knownHostsPath: AppFiles.knownHosts.path,
                    rdpPort: nil,
                    password: nil,
                    scale: 100,
                    sound: false,
                    pinsPath: AppFiles.rdpPins.path,
                    vncPort: nil,
                    throughSsh: false
                )
                let terminal = try SshTerminal.connect(settings: settings, identity: identity, questions: questions)
                // The view's size now: it was laid out while this connected.
                let (cols, rows) = await MainActor.run {
                    self.terminal = terminal
                    return (self.cols, self.rows)
                }
                if !connection.useRterm {
                    try terminal.openShell(cols: cols, rows: rows, events: bridge)
                } else if let name = attachTo {
                    try terminal.attach(name: name, cols: cols, rows: rows, events: bridge)
                } else {
                    let listing = try terminal.rtermSessions()
                    await MainActor.run {
                        guard self.state == .connecting else { return }
                        self.listing = listing
                        self.state = .choosing
                    }
                    return
                }
                await MainActor.run { if self.state == .connecting { self.state = .connected } }
            } catch MobileError.Cancelled {
                await MainActor.run { self.closeTerminal(); self.state = .ended("Cancelled.") }
            } catch {
                await MainActor.run { self.closeTerminal(); self.state = .failed(error.localizedDescription) }
            }
        }
    }

    /// Attach to the rterm session `name` -- a new one, if there is none of
    /// that name -- or with `nil` open a plain shell.
    func choose(_ name: String?) {
        guard state == .choosing, let terminal else { return }
        listing = nil
        state = .connecting
        let bridge = self.bridge
        let (cols, rows) = (self.cols, self.rows)
        Task.detached(priority: .userInitiated) {
            do {
                if let name {
                    try terminal.attach(name: name, cols: cols, rows: rows, events: bridge)
                } else {
                    try terminal.openShell(cols: cols, rows: rows, events: bridge)
                }
                await MainActor.run {
                    self.rtermSession = name
                    if self.state == .connecting { self.state = .connected }
                }
            } catch {
                await MainActor.run { self.closeTerminal(); self.state = .failed(error.localizedDescription) }
            }
        }
    }

    /// Bytes typed or pasted, for the program.
    func write(_ bytes: ArraySlice<UInt8>) {
        terminal?.write(bytes: Data(bytes))
    }

    /// The terminal's view is now `cols` by `rows`.
    func resize(cols: Int, rows: Int) {
        self.cols = UInt16(clamping: max(cols, 1))
        self.rows = UInt16(clamping: max(rows, 1))
        terminal?.resize(cols: self.cols, rows: self.rows)
    }

    /// Hang up. An rterm session goes on running on the host.
    func disconnect() {
        prompts.cancelAll()
        let wasLive = isLive
        closeTerminal()
        listing = nil
        if wasLive {
            state = .ended(rtermSession.map { "Disconnected. The rterm session \($0) is still running." }
                ?? "Disconnected.")
        }
    }

    private func closeTerminal() {
        let terminal = self.terminal
        self.terminal = nil
        // Closing waits for the connection; not on the main thread.
        DispatchQueue.global(qos: .userInitiated).async { terminal?.close() }
    }

    /// The program ended, or the connection went. Called by the bridge, on
    /// the main thread.
    fileprivate func ended(_ reason: String, programEnded: Bool) {
        guard state == .connected || state == .connecting else { return }
        closeTerminal()
        state = programEnded ? .ended(Self.sentence(reason)) : .failed(reason)
    }

    /// "Terminal closed: the shell ended." as the app says it: the headline
    /// already says the session ended.
    nonisolated static func sentence(_ reason: String) -> String {
        let prefix = "Terminal closed: "
        guard reason.hasPrefix(prefix) else { return reason }
        let rest = reason.dropFirst(prefix.count)
        return rest.prefix(1).uppercased() + rest.dropFirst()
    }

    /// One of a host's rterm sessions, on a line: how long it has run, its
    /// size and what it is running.
    nonisolated static func detail(_ session: RtermSession) -> String {
        [session.age, session.size, session.title]
            .filter { !$0.isEmpty }
            .joined(separator: " · ")
    }
}

/// The core's `TerminalEvents`. Called on the core's thread; everything
/// hops to the main thread, where the terminal view lives.
final class TerminalBridge: TerminalEvents, @unchecked Sendable {
    /// Main thread only.
    fileprivate weak var model: TerminalModel?
    /// The terminal the output is for. Main thread only.
    private weak var view: TerminalView?
    /// Output that came before the view did. Main thread only.
    private var early: [UInt8] = []

    @MainActor
    func show(in view: TerminalView) {
        self.view = view
        if !early.isEmpty {
            view.feed(byteArray: early[...])
            early = []
        }
    }

    func output(bytes: Data) {
        DispatchQueue.main.async {
            if let view = self.view {
                view.feed(byteArray: ArraySlice([UInt8](bytes)))
            } else {
                self.early.append(contentsOf: bytes)
            }
        }
    }

    func ended(reason: String, programEnded: Bool) {
        DispatchQueue.main.async { [weak self] in
            self?.model?.ended(reason, programEnded: programEnded)
        }
    }
}
