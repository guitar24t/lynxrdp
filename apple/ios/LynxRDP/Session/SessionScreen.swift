import SwiftUI
import UIKit

/// A session, full screen: the desktop, a small bar of controls, and what
/// is happening to the connection when that is worth saying.
struct SessionScreen: View {
    let model: SessionModel
    let onClose: () -> Void

    @Environment(\.scenePhase) private var scenePhase
    @Environment(AppLock.self) private var lock
    @State private var desktopView: DesktopView?
    @State private var resumeOnActive = false
    @State private var controlsExpanded = true
    @State private var resizeTask: Task<Void, Never>?

    var body: some View {
        ZStack(alignment: .top) {
            DesktopRepresentable(model: model, view: $desktopView)
                .ignoresSafeArea()
                .onGeometryChange(for: CGSize.self, of: { $0.size }, action: viewChanged)
            controls
            status
        }
        // The keyboard goes over the desktop. Left to make room for it, the
        // area measured above would shrink, and Windows would be asked for
        // a smaller desktop each time the keyboard came up.
        .ignoresSafeArea(.keyboard)
        .background(Color.black)
        .statusBarHidden()
        .persistentSystemOverlays(.hidden)
        .sheet(item: promptBinding) { request in
            PromptSheet(request: request, center: model.prompts)
                .interactiveDismissDisabled()
        }
        .onAppear { model.connect(size: requestedSize(), scale: requestedScale()) }
        .onChange(of: scenePhase) { _, phase in
            switch phase {
            case .background:
                // iOS would cut the connection soon anyway. Saying goodbye
                // is kinder to the server, and the desktop keeps running.
                if model.isLive {
                    resumeOnActive = true
                    model.disconnect()
                }
            case .active:
                if resumeOnActive {
                    resumeOnActive = false
                    // Not behind the lock: the desktop would be drawing,
                    // and its prompts asking, under the PIN pad.
                    lock.whenUnlocked { [model] in
                        if case .ended = model.state { model.connect(size: requestedSize(), scale: requestedScale()) }
                    }
                }
            default:
                break
            }
        }
    }

    private var promptBinding: Binding<PromptRequest?> {
        Binding(
            get: { model.prompts.current },
            set: { if $0 == nil { model.prompts.answer() } }
        )
    }

    // MARK: Controls

    private var controls: some View {
        HStack(spacing: 4) {
            if controlsExpanded {
                control("keyboard", "Keyboard") { desktopView?.toggleSoftwareKeyboard() }
                control("doc.on.clipboard", "Paste to the desktop") {
                    if let text = UIPasteboard.general.string {
                        model.desktop?.setClipboard(text: text)
                    }
                }
                control("arrow.down.right.and.arrow.up.left", "Fit the desktop to the screen") {
                    desktopView?.fitToScreen()
                }
                if model.isWindows {
                    control("lock.shield", "Send Ctrl+Alt+Del") { model.ctrlAltDel() }
                }
                control("xmark", "Disconnect") {
                    model.disconnect()
                    onClose()
                }
            }
            control(controlsExpanded ? "chevron.right" : "chevron.left",
                    controlsExpanded ? "Hide controls" : "Show controls") {
                withAnimation(.snappy) { controlsExpanded.toggle() }
            }
        }
        .padding(4)
        .background(.ultraThinMaterial, in: Capsule())
        .padding(.top, 8)
        .padding(.trailing, 12)
        .frame(maxWidth: .infinity, alignment: .trailing)
    }

    private func control(_ symbol: String, _ label: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 15, weight: .semibold))
                .frame(width: 34, height: 34)
        }
        .buttonStyle(.plain)
        .foregroundStyle(.primary)
        .accessibilityLabel(label)
    }

    // MARK: Status

    @ViewBuilder
    private var status: some View {
        switch model.state {
        case .connecting:
            card {
                ProgressView()
                Text("Connecting to \(model.connection.title)…")
            }
        case .connected where model.stalledSeconds > 0:
            card {
                Image(systemName: "wifi.exclamationmark")
                Text("The desktop has not answered for \(model.stalledSeconds) seconds.")
            }
        case .failed(let reason), .ended(let reason):
            VStack(spacing: 14) {
                Text(model.state == .failed(reason) ? "Disconnected" : "Session ended")
                    .font(.headline)
                Text(reason)
                    .font(.callout)
                    .multilineTextAlignment(.center)
                    .textSelection(.enabled)
                HStack {
                    Button("Close") { onClose() }
                        .buttonStyle(.bordered)
                    Button("Reconnect") { model.connect(size: requestedSize(), scale: requestedScale()) }
                        .buttonStyle(.borderedProminent)
                }
            }
            .padding(20)
            .frame(maxWidth: 420)
            .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 16))
            .padding(.top, 80)
        default:
            if let notice = model.notice {
                card {
                    Text(notice)
                    Button("OK") { model.dismissNotice() }
                }
            }
        }
    }

    private func card<Content: View>(@ViewBuilder _ content: () -> Content) -> some View {
        HStack(spacing: 10) { content() }
            .font(.callout)
            .padding(.horizontal, 16)
            .padding(.vertical, 10)
            .background(.regularMaterial, in: Capsule())
            .padding(.top, 60)
    }

    /// The desktop to ask for: the connection's, or one that suits this
    /// device -- the screen's own size in points on an iPad, which looks like
    /// a desktop there, and a laptop-sized landscape desktop on a phone, to
    /// pan and zoom around.
    private func requestedSize() -> (UInt16, UInt16) {
        if let w = model.connection.width, let h = model.connection.height { return (w, h) }
        if model.isWindows {
            let d = WindowsDesktop.size(points: safeArea, scale: UIScreen.main.scale, pad: isPad)
            return (d.width, d.height)
        }
        guard isPad else { return (1280, 800) }
        let screen = UIScreen.main.bounds.size
        let long = Int(max(screen.width, screen.height)) & ~1
        let short = Int(min(screen.width, screen.height)) & ~1
        return (UInt16(clamping: long), UInt16(clamping: short))
    }

    private func requestedScale() -> UInt32 {
        guard model.isWindows, model.connection.width == nil else { return 100 }
        return WindowsDesktop.size(points: safeArea, scale: UIScreen.main.scale, pad: isPad).scale
    }

    /// The part of the screen clear of the Dynamic Island, the camera
    /// housing and the home indicator, in points: what a Windows desktop is
    /// sized to, so its taskbar and corners are never under them. The same
    /// area the session view measures once it is laid out, so connecting
    /// asks for the size the view will ask for and Windows is not resized
    /// straight after.
    private var safeArea: CGSize {
        let window = UIApplication.shared.connectedScenes
            .compactMap { ($0 as? UIWindowScene)?.keyWindow }
            .first
        let bounds = window?.bounds.size ?? UIScreen.main.bounds.size
        let insets = window?.safeAreaInsets ?? .zero
        return CGSize(width: bounds.width - insets.left - insets.right,
                      height: bounds.height - insets.top - insets.bottom)
    }

    private var isPad: Bool { UIDevice.current.userInterfaceIdiom == .pad }

    /// The screen turned, or the app's window changed size (Split View, Stage
    /// Manager): a Windows desktop follows, once it settles. A connection
    /// with a size of its own keeps it.
    private func viewChanged(to points: CGSize) {
        guard model.isWindows, model.connection.width == nil, points.width > 0, points.height > 0 else { return }
        resizeTask?.cancel()
        resizeTask = Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(400))
            guard !Task.isCancelled, model.state == .connected else { return }
            let d = WindowsDesktop.size(points: points, scale: UIScreen.main.scale, pad: isPad)
            model.requestResize(width: d.width, height: d.height)
        }
    }
}

/// `DesktopView` in SwiftUI.
private struct DesktopRepresentable: UIViewRepresentable {
    let model: SessionModel
    @Binding var view: DesktopView?

    func makeUIView(context: Context) -> DesktopView {
        let v = DesktopView()
        v.renderer = model.renderer
        v.desktop = { [weak model] in model?.desktop }
        DispatchQueue.main.async { view = v }
        return v
    }

    func updateUIView(_ v: DesktopView, context: Context) {
        let size = model.desktopSize
        if size != .zero, size != v.viewport.desktop {
            v.desktopResized(size)
        }
    }
}

/// One of SSH's questions.
struct PromptSheet: View {
    let request: PromptRequest
    let center: PromptCenter
    @State private var text = ""
    @State private var account = ""
    @FocusState private var focused: Bool

    var body: some View {
        NavigationStack {
            Form {
                switch request.kind {
                case .secret(let prompt, let echo):
                    Section {
                        if echo {
                            TextField("Answer", text: $text)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                                .focused($focused)
                        } else {
                            SecureField("Answer", text: $text)
                                .focused($focused)
                        }
                    } header: {
                        Text(prompt)
                    } footer: {
                        Text("LynxRDP does not keep what you type here.")
                    }
                case .hostKey(let key):
                    Section {
                        LabeledContent("Host", value: key.port == 22 ? key.host : "\(key.host) port \(key.port)")
                        LabeledContent("Key type", value: key.algorithm)
                        FingerprintText(key.fingerprint)
                    } header: {
                        Text("New computer")
                    } footer: {
                        Text("LynxRDP has not connected to this computer before. If you can, check that this fingerprint matches the one the computer shows for `ssh-keygen -lf /etc/ssh/ssh_host_\(shortType(key.algorithm))_key.pub`. Once trusted, a different key is refused.")
                    }
                case .certificate(let certificate):
                    Section {
                        LabeledContent("Computer", value: certificate.endpoint)
                        LabeledContent("Issued to", value: certificate.subject)
                        LabeledContent("Expires", value: certificate.notAfter)
                    } header: {
                        Text("New Windows computer")
                    }
                    Section {
                        FingerprintText(certificate.thumbprint)
                            .accessibilityIdentifier("thumbprint")
                    } header: {
                        Text("Thumbprint")
                    } footer: {
                        Text("LynxRDP has not connected to this computer before, and nothing vouches for its Remote Desktop certificate. If you can, check this matches the thumbprint the computer shows in Certificates (Local Computer) > Remote Desktop. Once trusted, a different certificate is refused.")
                    }
                case .windowsPassword(let endpoint, let user, let retry):
                    Section {
                        if user.isEmpty {
                            TextField("Windows account", text: $account)
                                .textContentType(.username)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                                .accessibilityIdentifier("windows-account")
                        }
                        SecureField("Password", text: $text)
                            .textContentType(.password)
                            .focused($focused)
                            .accessibilityIdentifier("windows-password")
                            .onSubmit(signIn)
                    } header: {
                        Text(retry ? "Windows refused that password. Try again." : "\(user.isEmpty ? "Your account" : user) at \(endpoint)")
                    } footer: {
                        Text("Kept only if this connection is set to remember it, in this device's Keychain.")
                    }
                case .vncPassword(let endpoint, let given, let retry):
                    Section {
                        if given?.isEmpty == true {
                            TextField("Your account on the Mac", text: $account)
                                .textContentType(.username)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                                .accessibilityIdentifier("vnc-account")
                        }
                        SecureField("Password", text: $text)
                            .textContentType(.password)
                            .focused($focused)
                            .accessibilityIdentifier("vnc-password")
                            .onSubmit(signIn)
                    } header: {
                        if retry {
                            Text(given == nil ? "That password was refused. Try again." : "The Mac refused that account or password. Try again.")
                        } else if let given {
                            Text("\(given.isEmpty ? "Your account" : given) on the Mac at \(endpoint)")
                        } else {
                            Text("The VNC password for \(endpoint)")
                        }
                    } footer: {
                        Text(given == nil
                            ? "VNC is not encrypted unless this connection goes through SSH. The password is kept only if the connection is set to remember it."
                            : "Your Mac account's name and password, as Screen Sharing asks. Kept only if this connection is set to remember it, in this device's Keychain.")
                    }
                }
            }
            .navigationTitle(title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { center.answer() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    switch request.kind {
                    case .secret:
                        Button("Continue") { center.answer(text: text) }
                    case .hostKey, .certificate:
                        Button("Trust") { center.answer(trusted: true) }
                    case .windowsPassword, .vncPassword:
                        Button("Sign In", action: signIn)
                    }
                }
            }
            .onAppear { focused = true }
        }
        .presentationDetents([.medium, .large])
    }

    private var title: String {
        switch request.kind {
        case .hostKey, .certificate: "Trust this computer?"
        case .windowsPassword: "Windows Password"
        case .vncPassword(_, let account, _): account == nil ? "VNC Password" : "Mac Password"
        case .secret: "SSH"
        }
    }

    private func signIn() {
        let typed = account.trimmingCharacters(in: .whitespaces)
        center.answer(text: text, user: typed.isEmpty ? nil : typed)
    }

    private func shortType(_ algorithm: String) -> String {
        if algorithm.contains("ed25519") { return "ed25519" }
        if algorithm.contains("ecdsa") { return "ecdsa" }
        return "rsa"
    }
}

/// A key fingerprint, on one line however narrow the screen.
///
/// Wrapped, iOS hyphenates it -- `...KNEgLe-AUtd...` -- and a fingerprint is
/// compared character by character against the one the server shows, so a
/// hyphen that is not in it is the one thing it must never gain. One line,
/// shrunk to fit, cannot be hyphenated.
struct FingerprintText: View {
    let fingerprint: String

    init(_ fingerprint: String) {
        self.fingerprint = fingerprint
    }

    var body: some View {
        Text(verbatim: fingerprint)
            .font(.system(.footnote, design: .monospaced))
            .lineLimit(1)
            .minimumScaleFactor(0.4)
            .textSelection(.enabled)
            .accessibilityIdentifier("fingerprint")
    }
}

/// The desktop a Windows session asks for, to fit a view of the device.
///
/// The view's pixels, in its current orientation, so Windows draws the
/// desktop sharp and the right way up; and Windows' own display scaling for
/// the device -- the screen's on an iPad (200% on a 2x iPad), two thirds of
/// it on a phone (200% on a 3x iPhone), so a phone's desktop has room to work
/// in and still fits the screen without panning.
enum WindowsDesktop {
    /// The scales Windows offers.
    static let steps: [UInt32] = [100, 125, 150, 175, 200, 225, 250, 300]

    static func size(points: CGSize, scale: CGFloat, pad: Bool) -> (width: UInt16, height: UInt16, scale: UInt32) {
        func pixels(_ p: CGFloat) -> UInt16 {
            UInt16(clamping: min(max(Int((p * scale).rounded()), 200), 8192) & ~1)
        }
        let want = Double(scale) * 100 * (pad ? 1 : 2.0 / 3)
        let windows = steps.min { abs(Double($0) - want) < abs(Double($1) - want) } ?? 100
        return (pixels(points.width), pixels(points.height), windows)
    }
}
