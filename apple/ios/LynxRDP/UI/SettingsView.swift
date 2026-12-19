import SwiftUI

/// The app's settings: its lock, and how touch drags.
struct SettingsView: View {
    @Environment(AppLock.self) private var lock
    @AppStorage(DragGesture.key) private var drag: DragGesture = .doubleTap
    @Environment(\.dismiss) private var dismiss
    @State private var flow: PINFlow.Kind?
    @State private var offerBiometrics = false

    var body: some View {
        @Bindable var lock = lock
        NavigationStack {
            Form {
                Section {
                    Toggle("Require a PIN", isOn: Binding(
                        get: { lock.isEnabled },
                        set: { flow = $0 ? .enable : .disable }
                    ))
                    .accessibilityIdentifier("require-pin")
                    if lock.isEnabled {
                        if let kind = lock.biometryKind {
                            Toggle("Unlock with \(kind.name)", isOn: Binding(
                                get: { lock.biometricsEnabled },
                                set: { on in Task { _ = await lock.setBiometrics(on) } }
                            ))
                        }
                        Picker("Lock", selection: $lock.delay) {
                            ForEach(LockDelay.allCases) { Text($0.title).tag($0) }
                        }
                        Button("Change PIN") { flow = .change }
                    }
                } header: {
                    Text("App lock")
                } footer: {
                    Text(footer)
                }
                Section {
                    Picker("Drag by", selection: $drag) {
                        ForEach(DragGesture.allCases) { Text($0.title).tag($0) }
                    }
                    .accessibilityIdentifier("drag-gesture")
                } header: {
                    Text("Touch")
                } footer: {
                    Text(drag == .doubleTap
                        ? "Tap, then touch again and move: the button is held until you lift your finger. A quick double tap still double-clicks. A single tap clicks a moment after you lift, once it is clear no drag follows."
                        : "Press and hold a moment, then move: the button is held until you lift your finger.")
                }
                Section {
                    LabeledContent("Version", value: version)
                }
            }
            .navigationTitle("Settings")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
            .sheet(item: $flow) { kind in
                PINFlow(kind: kind) {
                    if kind == .enable, lock.biometryKind != nil { offerBiometrics = true }
                }
            }
            .alert(
                "Unlock with \(lock.biometryKind?.name ?? "biometrics")?",
                isPresented: $offerBiometrics
            ) {
                Button("Use \(lock.biometryKind?.name ?? "It")") { Task { _ = await lock.setBiometrics(true) } }
                Button("Not Now", role: .cancel) {}
            } message: {
                Text("Your PIN will still work, and is needed if \(lock.biometryKind?.name ?? "it") does not.")
            }
        }
    }

    private var footer: String {
        var text = "LynxRDP asks for the PIN when it opens and when you come back to it"
        if lock.isEnabled, lock.delay != .immediately {
            text += " after \(lock.delay.title.dropFirst("After ".count))"
        }
        text += ", and hides your desktops in the app switcher."
        if let kind = lock.biometryKind {
            text += " \(kind.name) can unlock it instead; the PIN always works."
        }
        text += " A connection the lock interrupts reconnects once you unlock."
        return text
    }

    private var version: String {
        let info = Bundle.main.infoDictionary
        let v = info?["CFBundleShortVersionString"] as? String ?? "?"
        let b = info?["CFBundleVersion"] as? String ?? "?"
        return "\(v) (\(b))"
    }
}

/// Turning the lock on (a new PIN, twice), off (the PIN), or changing the
/// PIN (the old one, then a new one twice).
struct PINFlow: View {
    enum Kind: Identifiable {
        case enable, disable, change
        var id: Self { self }
    }

    private enum Step: Hashable {
        case current, choose, repeatNew(String)
    }

    let kind: Kind
    var onDone: () -> Void = {}
    @Environment(AppLock.self) private var lock
    @Environment(\.dismiss) private var dismiss
    @State private var step: Step
    @State private var pin = ""
    @State private var message: String?
    @State private var busy = false
    @State private var shakes = 0

    init(kind: Kind, onDone: @escaping () -> Void = {}) {
        self.kind = kind
        self.onDone = onDone
        _step = State(initialValue: kind == .enable ? .choose : .current)
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                PINPad(
                    title: title,
                    message: message,
                    length: step == .current ? lock.pinLength : nil,
                    waitUntil: step == .current ? lock.waitUntil : nil,
                    busy: busy,
                    shakes: shakes,
                    onSubmit: submit,
                    pin: $pin
                )
                .frame(maxWidth: .infinity)
                .padding(.top, 24)
                .id(step)
            }
            .navigationTitle(kind == .enable ? "Set a PIN" : kind == .disable ? "Turn Off PIN" : "Change PIN")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
            }
        }
        .interactiveDismissDisabled(busy)
    }

    private var title: String {
        switch step {
        case .current: "Enter your PIN"
        case .choose: kind == .change ? "Choose a new PIN" : "Choose a PIN"
        case .repeatNew: "Enter it again"
        }
    }

    private func submit(_ entered: String) {
        pin = ""
        switch step {
        case .current:
            busy = true
            Task {
                let result = await lock.confirm(pin: entered)
                busy = false
                switch result {
                case .unlocked:
                    message = nil
                    if kind == .disable {
                        lock.disable()
                        finish()
                    } else {
                        step = .choose
                    }
                case .wrong:
                    message = "Wrong PIN."
                    shakes += 1
                case .wait:
                    message = nil
                    shakes += 1
                }
            }
        case .choose:
            message = "4 to 8 digits. You will need it each time LynxRDP is locked."
            if PIN.isValid(entered) {
                message = nil
                step = .repeatNew(entered)
            }
        case .repeatNew(let first):
            guard entered == first else {
                message = "Those did not match. Choose a PIN again."
                shakes += 1
                step = .choose
                return
            }
            busy = true
            Task {
                if kind == .enable {
                    await lock.enable(pin: entered)
                } else {
                    await lock.changePIN(to: entered)
                }
                busy = false
                finish()
            }
        }
    }

    private func finish() {
        dismiss()
        onDone()
    }
}
