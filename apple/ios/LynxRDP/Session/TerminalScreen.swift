import SwiftTerm
import SwiftUI
import UIKit

/// A terminal, full screen: a bar of controls, the terminal under it, and
/// what is happening to the connection when that is worth saying.
struct TerminalScreen: View {
    let model: TerminalModel
    let onClose: () -> Void

    @Environment(\.scenePhase) private var scenePhase
    @Environment(AppLock.self) private var lock
    @State private var terminalView: LynxTerminalView?
    @State private var resumeOnActive = false

    var body: some View {
        VStack(spacing: 0) {
            bar
            TerminalRepresentable(model: model, view: $terminalView)
        }
        .overlay(alignment: .top) { status }
        .background(Color(uiColor: LynxTerminalView.background).ignoresSafeArea())
        .persistentSystemOverlays(.hidden)
        .sheet(item: promptBinding) { request in
            PromptSheet(request: request, center: model.prompts)
                .interactiveDismissDisabled()
        }
        .sheet(isPresented: choosingBinding) {
            if let listing = model.listing {
                RtermPicker(host: model.connection.host, listing: listing,
                            choose: { model.choose($0) },
                            cancel: { model.disconnect() })
                    .interactiveDismissDisabled()
            }
        }
        .onAppear { model.connect() }
        .onChange(of: model.state) { _, state in
            if state == .connected { _ = terminalView?.becomeFirstResponder() }
        }
        .onChange(of: scenePhase) { _, phase in
            switch phase {
            case .background:
                // iOS would cut the connection soon anyway. An rterm session
                // goes on running, and is attached to again on coming back.
                if model.isLive {
                    resumeOnActive = model.rtermSession != nil
                    model.disconnect()
                }
            case .active:
                if resumeOnActive {
                    resumeOnActive = false
                    lock.whenUnlocked { [model] in
                        if case .ended = model.state { model.connect() }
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

    private var choosingBinding: Binding<Bool> {
        Binding(
            get: { model.state == .choosing && model.prompts.current == nil },
            set: { _ in }
        )
    }

    // MARK: Controls

    private var bar: some View {
        HStack(spacing: 4) {
            Text(title)
                .font(.subheadline.weight(.semibold))
                .lineLimit(1)
                .truncationMode(.middle)
                .padding(.leading, 12)
            Spacer(minLength: 8)
            control("keyboard", "Keyboard") { terminalView?.toggleKeyboard() }
            control("doc.on.clipboard", "Paste") {
                if let text = UIPasteboard.general.string { terminalView?.paste(text: text) }
            }
            control("xmark", "Disconnect") {
                model.disconnect()
                onClose()
            }
        }
        .frame(height: 40)
        .background(.bar)
    }

    private var title: String {
        model.rtermSession.map { "\(model.connection.title) — rterm \($0)" } ?? model.connection.title
    }

    private func control(_ symbol: String, _ label: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 15, weight: .semibold))
                .frame(width: 36, height: 36)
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
            HStack(spacing: 10) {
                ProgressView()
                Text("Connecting to \(model.connection.title)…")
            }
            .font(.callout)
            .padding(.horizontal, 16)
            .padding(.vertical, 10)
            .background(.regularMaterial, in: Capsule())
            .padding(.top, 60)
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
                    Button(reconnectTitle) { model.connect() }
                        .buttonStyle(.borderedProminent)
                }
            }
            .padding(20)
            .frame(maxWidth: 420)
            .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 16))
            .padding(.top, 80)
            .padding(.horizontal, 16)
        default:
            EmptyView()
        }
    }

    private var reconnectTitle: String {
        model.rtermSession != nil ? "Attach Again" : "Reconnect"
    }
}

/// The terminal view, in SwiftUI.
private struct TerminalRepresentable: UIViewRepresentable {
    let model: TerminalModel
    @Binding var view: LynxTerminalView?

    func makeCoordinator() -> Coordinator { Coordinator(model: model) }

    func makeUIView(context: Context) -> LynxTerminalView {
        let v = LynxTerminalView(frame: .zero)
        v.terminalDelegate = context.coordinator
        model.bridge.show(in: v)
        DispatchQueue.main.async { view = v }
        return v
    }

    func updateUIView(_ v: LynxTerminalView, context: Context) {}

    /// What the terminal view tells its owner.
    final class Coordinator: NSObject, TerminalViewDelegate {
        let model: TerminalModel

        init(model: TerminalModel) {
            self.model = model
        }

        func send(source: TerminalView, data: ArraySlice<UInt8>) {
            MainActor.assumeIsolated { model.write(data) }
        }

        func sizeChanged(source: TerminalView, newCols: Int, newRows: Int) {
            MainActor.assumeIsolated { model.resize(cols: newCols, rows: newRows) }
        }

        /// OSC 52: a program on the host copying, as rterm, tmux and vim do
        /// across SSH. Writing the pasteboard asks nothing of the user.
        func clipboardCopy(source: TerminalView, content: Data) {
            if let text = String(data: content, encoding: .utf8) {
                UIPasteboard.general.string = text
            }
        }

        func setTerminalTitle(source: TerminalView, title: String) {}
        func hostCurrentDirectoryUpdate(source: TerminalView, directory: String?) {}
        func scrolled(source: TerminalView, position: Double) {}
        func rangeChanged(source: TerminalView, startY: Int, endY: Int) {}

        func requestOpenLink(source: TerminalView, link: String, params: [String: String]) {
            if let url = URL(string: link), ["http", "https"].contains(url.scheme?.lowercased()) {
                UIApplication.shared.open(url)
            }
        }
    }
}

/// SwiftTerm's terminal view, with LynxRDP's colours and text size, pinch
/// to change the size, and its text read out to accessibility -- VoiceOver,
/// and the UI tests.
final class LynxTerminalView: TerminalView {
    /// The desktop client's colours, so a terminal looks the same in both.
    static let background = UIColor(red: 0x1d / 255, green: 0x1f / 255, blue: 0x21 / 255, alpha: 1)
    static let foreground = UIColor(red: 0xd8 / 255, green: 0xd8 / 255, blue: 0xd8 / 255, alpha: 1)

    /// The text size, in points, kept for the next terminal.
    private static let sizeKey = "terminalFontSize"
    private static var savedSize: CGFloat {
        let size = UserDefaults.standard.double(forKey: sizeKey)
        return size >= 8 ? CGFloat(size) : (UIDevice.current.userInterfaceIdiom == .pad ? 14 : 12)
    }

    private var pinchStart: CGFloat = 12

    override init(frame: CGRect) {
        super.init(frame: frame, font: UIFont.monospacedSystemFont(ofSize: Self.savedSize, weight: .regular))
        nativeBackgroundColor = Self.background
        nativeForegroundColor = Self.foreground
        accessibilityIdentifier = "terminal"
        // A caret that blinks is an animation that never ends, and UI tests
        // wait for the app to have none before every step.
        if ProcessInfo.processInfo.environment["LYNXRDP_STEADY_CURSOR"] != nil {
            getTerminal().setCursorStyle(.steadyBlock)
        }
        addGestureRecognizer(UIPinchGestureRecognizer(target: self, action: #selector(pinched)))
    }

    required init?(coder: NSCoder) {
        fatalError("not from a storyboard")
    }

    @objc private func pinched(_ pinch: UIPinchGestureRecognizer) {
        switch pinch.state {
        case .began:
            pinchStart = font.pointSize
        case .changed:
            let size = min(max((pinchStart * pinch.scale).rounded(), 8), 32)
            if size != font.pointSize {
                font = UIFont.monospacedSystemFont(ofSize: size, weight: .regular)
            }
        case .ended:
            UserDefaults.standard.set(Double(font.pointSize), forKey: Self.sizeKey)
        default:
            break
        }
    }

    func toggleKeyboard() {
        if isFirstResponder {
            _ = resignFirstResponder()
        } else {
            _ = becomeFirstResponder()
        }
    }

    /// Paste `text`, bracketed if the program asked -- so a shell can tell
    /// it from typing -- and without the end marker inside it, which would
    /// end the bracketing early and type the rest.
    func paste(text: String) {
        let bracketed = getTerminal().bracketedPasteMode
        var text = text.replacingOccurrences(of: "\r\n", with: "\r").replacingOccurrences(of: "\n", with: "\r")
        if bracketed {
            text = text.replacingOccurrences(of: "\u{1b}[201~", with: "")
            send(txt: "\u{1b}[200~" + text + "\u{1b}[201~")
        } else {
            send(txt: text)
        }
    }

    /// What is on the screen, row by row.
    override var accessibilityValue: String? {
        get {
            let terminal = getTerminal()
            return (0..<terminal.rows)
                .compactMap { terminal.getLine(row: $0)?.translateToString(trimRight: true) }
                .joined(separator: "\n")
                .trimmingCharacters(in: .newlines)
        }
        set {}
    }
}

/// Which of a host's rterm sessions to attach to: one of them, a new one,
/// or a plain shell.
struct RtermPicker: View {
    let host: String
    let listing: RtermListing
    let choose: (String?) -> Void
    let cancel: () -> Void
    @State private var name = ""
    @State private var problem: String?

    var body: some View {
        NavigationStack {
            Form {
                switch listing {
                case .sessions(let sessions, let suggested):
                    if !sessions.isEmpty {
                        Section("Sessions on \(host)") {
                            ForEach(sessions, id: \.name) { session in
                                Button { choose(session.name) } label: { row(session) }
                                    .accessibilityIdentifier("rterm-\(session.name)")
                            }
                        }
                    }
                    Section {
                        TextField("Name", text: $name, prompt: Text(suggested))
                            .font(.body.monospaced())
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                            .accessibilityIdentifier("rterm-name")
                            .onSubmit { start(suggested) }
                        Button("Start a New Session") { start(suggested) }
                            .accessibilityIdentifier("rterm-new")
                    } header: {
                        Text("New session")
                    } footer: {
                        Text(problem ?? "It goes on running on \(host) when you disconnect; connect again to pick it up.")
                            .foregroundStyle(problem == nil ? Color.secondary : Color.red)
                    }
                    Section {
                        Button("Plain Shell") { choose(nil) }
                    } footer: {
                        Text("A shell without rterm, which ends when you disconnect.")
                    }
                case .notInstalled(let message):
                    Section {
                        Text(message)
                            .font(.callout)
                            .textSelection(.enabled)
                    } header: {
                        Text("rterm is not installed")
                    }
                    Section {
                        Button("Open a Plain Shell") { choose(nil) }
                    }
                }
            }
            .navigationTitle("rterm on \(host)")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel", action: cancel)
                }
            }
        }
        .presentationDetents([.medium, .large])
    }

    private func row(_ session: RtermSession) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack {
                Text(session.name)
                    .font(.body.monospaced())
                    .foregroundStyle(.primary)
                Spacer()
                Text(session.status)
                    .font(.caption)
                    .foregroundStyle(session.status == "attached" ? Color.orange : Color.secondary)
            }
            Text(TerminalModel.detail(session))
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
        }
    }

    private func start(_ suggested: String) {
        let typed = name.trimmingCharacters(in: .whitespaces)
        let chosen = typed.isEmpty ? suggested : typed
        if let problem = rtermNameProblem(name: chosen) {
            self.problem = problem
        } else {
            choose(chosen)
        }
    }
}
