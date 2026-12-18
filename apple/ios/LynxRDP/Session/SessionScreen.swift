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

    var body: some View {
        ZStack(alignment: .top) {
            DesktopRepresentable(model: model, view: $desktopView)
                .ignoresSafeArea()
            controls
            status
        }
        .background(Color.black)
        .statusBarHidden()
        .persistentSystemOverlays(.hidden)
        .sheet(item: promptBinding) { request in
            PromptSheet(request: request, center: model.prompts)
                .interactiveDismissDisabled()
        }
        .onAppear { model.connect(size: requestedSize()) }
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
                        if case .ended = model.state { model.connect(size: requestedSize()) }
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
                    Button("Reconnect") { model.connect(size: requestedSize()) }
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
        guard UIDevice.current.userInterfaceIdiom == .pad else { return (1280, 800) }
        let screen = UIScreen.main.bounds.size
        let long = Int(max(screen.width, screen.height)) & ~1
        let short = Int(min(screen.width, screen.height)) & ~1
        return (UInt16(clamping: long), UInt16(clamping: short))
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
                    case .hostKey:
                        Button("Trust") { center.answer(trusted: true) }
                    }
                }
            }
            .onAppear { focused = true }
        }
        .presentationDetents([.medium, .large])
    }

    private var title: String {
        if case .hostKey = request.kind { return "Trust this computer?" }
        return "SSH"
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
