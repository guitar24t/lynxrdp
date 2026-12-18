import SwiftUI

/// Digits in, as a phone's own passcode screen takes them: a row of dots,
/// a keypad, and a hardware keyboard's number keys on an iPad.
struct PINPad: View {
    let title: String
    /// Under the title: why the last try failed, or what to do.
    var message: String?
    /// The PIN's length, when known: it is tried as soon as that many digits
    /// are in. When choosing one, `nil`: 4 to 8 digits, then Continue.
    var length: Int?
    /// No input until then, with a countdown.
    var waitUntil: Date?
    /// Checking: input waits.
    var busy = false
    /// A key in the corner for Touch ID or Face ID.
    var biometry: (kind: BiometryKind, action: () -> Void)?
    /// Bumped by the owner to shake the dots after a wrong PIN.
    var shakes = 0
    let onSubmit: (String) -> Void

    @Binding var pin: String
    @FocusState private var focused: Bool

    private var maxLength: Int { length ?? PIN.lengths.upperBound }
    private var canSubmit: Bool { length == nil && PIN.lengths.contains(pin.count) && !busy }

    var body: some View {
        Group {
            // A clock only while there is a countdown to show: redrawing
            // every second otherwise is work for nothing.
            if let waitUntil, waitUntil > .now {
                TimelineView(.periodic(from: .now, by: 1)) { context in
                    pad(now: context.date)
                }
            } else {
                pad(now: .now)
            }
        }
        .sensoryFeedback(.error, trigger: shakes)
        .focusable()
        .focusEffectDisabled()
        .focused($focused)
        .onAppear { focused = true }
        .onKeyPress(characters: .decimalDigits, phases: .down) { press in
            press.characters.forEach(type)
            return .handled
        }
        .onKeyPress(.delete) { backspace(); return .handled }
        .onKeyPress(.return) { if canSubmit { submit() }; return .handled }
    }

    private func pad(now: Date) -> some View {
        let waiting = waitUntil.map { $0 > now } ?? false
        return VStack(spacing: 24) {
            VStack(spacing: 10) {
                Text(title).font(.title3.weight(.semibold))
                dots.keyframeAnimator(initialValue: 0.0, trigger: shakes) { view, x in
                    view.offset(x: x)
                } keyframes: { _ in
                    KeyframeTrack {
                        for x in [-14.0, 12, -9, 6, -3, 0] {
                            LinearKeyframe(x, duration: 0.06)
                        }
                    }
                }
                Group {
                    if waiting, let until = waitUntil {
                        Text("Too many tries. Try again in \(remaining(until, from: now)).")
                    } else if let message {
                        Text(message)
                    } else {
                        Text(" ")
                    }
                }
                .font(.callout)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .frame(minHeight: 44, alignment: .top)
            }
            keypad(disabled: waiting || busy)
            if length == nil {
                Button("Continue") { submit() }
                    .buttonStyle(.borderedProminent)
                    .disabled(!canSubmit)
                    .accessibilityIdentifier("pin-continue")
            }
        }
        .padding()
        .frame(maxWidth: 360)
    }

    private var dots: some View {
        HStack(spacing: 14) {
            ForEach(0..<max(length ?? PIN.lengths.lowerBound, pin.count), id: \.self) { i in
                Circle()
                    .strokeBorder(.primary, lineWidth: 1.5)
                    .background(Circle().fill(i < pin.count ? Color.primary : .clear))
                    .frame(width: 14, height: 14)
            }
        }
        .frame(height: 20)
        .accessibilityElement()
        .accessibilityLabel("\(pin.count) digits entered")
    }

    private func keypad(disabled: Bool) -> some View {
        Grid(horizontalSpacing: 22, verticalSpacing: 16) {
            ForEach([["1", "2", "3"], ["4", "5", "6"], ["7", "8", "9"]], id: \.self) { row in
                GridRow { ForEach(row, id: \.self) { digit($0) } }
            }
            GridRow {
                if let biometry {
                    key {
                        Image(systemName: biometry.kind.symbol).font(.title)
                    } action: { biometry.action() }
                    .accessibilityLabel("Unlock with \(biometry.kind.name)")
                } else {
                    Color.clear.frame(width: 76, height: 76)
                }
                digit("0")
                key {
                    Image(systemName: "delete.left").font(.title2)
                } action: { backspace() }
                .accessibilityLabel("Delete")
                .opacity(pin.isEmpty ? 0 : 1)
            }
        }
        .disabled(disabled)
        .opacity(disabled ? 0.4 : 1)
    }

    private func digit(_ d: String) -> some View {
        key {
            Text(d).font(.system(size: 32, weight: .regular, design: .rounded))
        } action: { type(Character(d)) }
        .background(Circle().fill(.quaternary))
        .accessibilityLabel(d)
    }

    private func key(@ViewBuilder _ label: () -> some View, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            label().frame(width: 76, height: 76).contentShape(Circle())
        }
        .buttonStyle(.plain)
    }

    private func type(_ c: Character) {
        guard !busy, waitUntil.map({ $0 <= .now }) ?? true, c.isNumber, c.isASCII, pin.count < maxLength else { return }
        pin.append(c)
        if let length, pin.count == length { submit() }
    }

    private func backspace() {
        guard !busy, !pin.isEmpty else { return }
        pin.removeLast()
    }

    private func submit() {
        onSubmit(pin)
    }

    private func remaining(_ until: Date, from now: Date) -> String {
        let s = max(1, Int(until.timeIntervalSince(now).rounded(.up)))
        return s < 60 ? "\(s) seconds" : "\((s + 59) / 60) minutes"
    }
}

/// What the lock window shows: the PIN pad while locked; while the app is
/// only out of sight, a plain cover.
struct LockScreen: View {
    let onErase: () -> Void
    @Environment(AppLock.self) private var lock
    @State private var pin = ""
    @State private var message: String?
    @State private var busy = false
    @State private var shakes = 0
    @State private var confirmingErase = false

    var body: some View {
        ZStack {
            Color(.systemBackground).ignoresSafeArea()
            if lock.isLocked {
                VStack(spacing: 8) {
                    Image(systemName: "lock.fill")
                        .font(.title)
                        .foregroundStyle(.tint)
                    PINPad(
                        title: "Enter your LynxRDP PIN",
                        message: message,
                        length: lock.pinLength,
                        waitUntil: lock.waitUntil,
                        busy: busy,
                        biometry: lock.biometryKind.flatMap { kind in
                            lock.biometricsEnabled ? (kind, { Task { await lock.unlockWithBiometrics() } }) : nil
                        },
                        shakes: shakes,
                        onSubmit: submit,
                        pin: $pin
                    )
                    Button("Forgot your PIN?") { confirmingErase = true }
                        .font(.footnote)
                }
                .accessibilityIdentifier("lock-screen")
            } else {
                Image(systemName: "lock.fill")
                    .font(.largeTitle)
                    .foregroundStyle(.tertiary)
            }
        }
        .onChange(of: lock.isLocked) { _, locked in
            if !locked { pin = ""; message = nil }
        }
        .alert("Erase LynxRDP?", isPresented: $confirmingErase) {
            Button("Erase Everything", role: .destructive) {
                pin = ""
                message = nil
                onErase()
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("The PIN cannot be recovered. You can erase this app's keys, connections and trusted computers and start again; nothing on your computers changes, and your desktops keep running.")
        }
    }

    private func submit(_ entered: String) {
        busy = true
        Task {
            let result = await lock.unlock(pin: entered)
            busy = false
            pin = ""
            switch result {
            case .unlocked:
                message = nil
            case .wrong:
                message = "Wrong PIN."
                shakes += 1
            case .wait:
                message = nil
                shakes += 1
            }
        }
    }
}
