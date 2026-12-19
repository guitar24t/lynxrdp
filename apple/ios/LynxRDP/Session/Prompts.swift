import Foundation
import Observation

/// One of SSH's questions, waiting for the user.
struct PromptRequest: Identifiable {
    enum Kind {
        /// Something to type. `echo` says whether it may be shown (a code
        /// may; a password may not).
        case secret(prompt: String, echo: Bool)
        /// A host seen for the first time.
        case hostKey(HostKey)
        /// A Windows computer's certificate, seen for the first time.
        case certificate(Certificate)
        /// The Windows password; with a place for the account when none was
        /// given, and saying so when the last one was refused.
        case windowsPassword(endpoint: String, user: String, retry: Bool)
        /// A VNC server's password. For a Mac, `account` is its account,
        /// empty when not known yet and then asked for too; `nil` is any
        /// other server, which has only a password.
        case vncPassword(endpoint: String, account: String?, retry: Bool)
    }

    let id = UUID()
    let kind: Kind
    fileprivate let answer: PromptAnswer
}

/// Where the answer goes back to the waiting connection.
fileprivate final class PromptAnswer: @unchecked Sendable {
    let done = DispatchSemaphore(value: 0)
    var text: String?
    var user: String?
    var trusted = false
}

/// SSH's questions, put to the user.
///
/// The Rust core asks on the thread that is connecting and waits for the
/// answer there, so `ask` publishes the question to the UI on the main
/// thread and blocks the connecting thread until a sheet answers it. Only one
/// question is shown at a time; a second waits its turn behind the first.
/// Nothing asked or answered is kept.
@Observable
final class PromptCenter: @unchecked Sendable {
    /// The question on screen, if any.
    private(set) var current: PromptRequest?
    /// Text the server asked to be shown before logging in.
    private(set) var banner: String?
    private let turn = DispatchSemaphore(value: 1)

    /// Answer the question on screen. `nil` text cancels a secret; a host key
    /// is trusted only by `trusted: true`.
    @MainActor
    func answer(text: String? = nil, user: String? = nil, trusted: Bool = false) {
        guard let request = current else { return }
        current = nil
        request.answer.text = text
        request.answer.user = user
        request.answer.trusted = trusted
        request.answer.done.signal()
    }

    @MainActor
    func dismissBanner() { banner = nil }

    fileprivate func ask(_ kind: PromptRequest.Kind) -> PromptAnswer {
        turn.wait()
        defer { turn.signal() }
        let answer = PromptAnswer()
        let request = PromptRequest(kind: kind, answer: answer)
        DispatchQueue.main.async { self.current = request }
        answer.done.wait()
        return answer
    }

    fileprivate func show(_ text: String) {
        DispatchQueue.main.async { self.banner = text }
    }

    /// Cancel whatever is waiting, as when the user leaves the session.
    @MainActor
    func cancelAll() {
        if current != nil { answer() }
    }
}

/// The core's `Questions`, answered through a `PromptCenter`.
final class AppQuestions: Questions, @unchecked Sendable {
    private let center: PromptCenter

    init(center: PromptCenter) {
        self.center = center
    }

    func secret(prompt: String, echo: Bool) -> String? {
        center.ask(.secret(prompt: prompt, echo: echo)).text
    }

    func confirmHostKey(question: HostKey) -> Bool {
        center.ask(.hostKey(question)).trusted
    }

    func show(text: String) {
        center.show(text)
    }

    func confirmCertificate(certificate: Certificate) -> Bool {
        center.ask(.certificate(certificate)).trusted
    }

    func password(endpoint: String, user: String, retry: Bool) -> PasswordReply? {
        let answer = center.ask(.windowsPassword(endpoint: endpoint, user: user, retry: retry))
        guard let password = answer.text else { return nil }
        return PasswordReply(user: answer.user, password: password)
    }

    func vncPassword(endpoint: String, account: String?, retry: Bool) -> PasswordReply? {
        let answer = center.ask(.vncPassword(endpoint: endpoint, account: account, retry: retry))
        guard let password = answer.text else { return nil }
        return PasswordReply(user: answer.user ?? account, password: password)
    }
}
