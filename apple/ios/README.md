# LynxRDP for iPhone and iPad

A SwiftUI app over the shared Rust core in `crates/mobile`, which carries the
same SSH client and protocol code as the desktop client. The app is the view:
it lists connections, keeps keys, draws the desktop and turns touches and
keys into input.

## Building

You need Xcode, [rustup](https://rustup.rs) with the iOS targets, and
[XcodeGen](https://github.com/yonaskolb/XcodeGen):

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
brew install xcodegen

cd apple/ios
./build-rust.sh          # the Rust core, as Generated/LynxRDPCore.xcframework
xcodegen generate        # LynxRDP.xcodeproj, from project.yml
open LynxRDP.xcodeproj
```

The Xcode project is generated, not checked in: change `project.yml`, not
the project. The terminal view is SwiftTerm, a Swift package Xcode fetches;
the first build asks to **Trust & Enable** its build plug-in, which writes
SwiftTerm's version, from `git`, into a Swift file. Command-line builds pass
`-skipPackagePluginValidation` for the same. SwiftTerm also compiles Metal
shaders, so Xcode needs its Metal toolchain, a separate download: Xcode
offers it, or `xcodebuild -downloadComponent MetalToolchain`. The app target runs `build-rust.sh` as a build phase, building
the Rust to match the configuration (debug for Run, release for Archive),
so after the first run Xcode keeps it up to date by itself.

Tests, as CI's "iOS app" job runs them:

```sh
xcodebuild test -project LynxRDP.xcodeproj -scheme LynxRDP -skipPackagePluginValidation \
  -destination 'platform=iOS Simulator,name=<an iPhone>' \
  CODE_SIGN_STYLE=Manual CODE_SIGN_IDENTITY=- DEVELOPMENT_TEAM=
```

The signing settings sign the app ad hoc, which needs no certificate: built
with no signature at all (`CODE_SIGNING_ALLOWED=NO`), the app has no Keychain
in the simulator, and the key-import UI test fails at "A required
entitlement is not present". The UI tests in `AppLockAndKeysTests` need no
server: they set a PIN and unlock, and import a key generated for the run.
`./test-biometry.sh` tests Touch ID or Face ID for real in the simulator:
it enrols the simulator's biometrics, runs `BiometricUnlockTests` (which
turns biometric unlock on, leaves, comes back locked, and is let in by a
match with no PIN typed), answers each prompt with a match only when the
test asks, and puts the enrolment back. CI skips that test, as it cannot
enrol anything.
The Rust core is tested end to end on Linux by `tunnel_e2e`, through a real
sshd to a real session.

When the core's exported interface changes, the first build after can fail
with `cannot find 'uniffi_...' in scope`: Xcode read the framework's headers
before the build phase rewrote them. Building again picks them up.

### Testing against a real server

`./test-server-vm.sh up` makes a Linux VM on this Mac (Lima, Ubuntu 24.04)
with Xfce and the LynxRDP server installed by the project's own installer,
and an ordinary `lynxtest` user to log in as; `./test-server-vm.sh test` then
runs the UI test (`LynxRDPUITests`), which drives the app in the simulator
through a whole session against it: add a connection, check and trust the
host key, give the password, see the desktop, move the pointer, disconnect.
It saves screenshots of each step under `build/ui-test-screenshots`.
`./test-server-vm.sh info` prints what to type into the app to connect by
hand, and `down` deletes the VM.

`./test-rdp-server.sh` does the same for Windows Remote Desktop, with no VM:
it runs IronRDP's test server (`crates/rdp-testserver`) on this Mac and the
UI test `ConnectToWindowsTests` against it -- a Windows connection, the
certificate and its thumbprint, the password, the desktop, and the phone
turned to landscape -- then checks from the server's log that the desktop was
asked for at the portrait size and then the landscape one.

`./test-vnc-server.sh` does the same for VNC: LynxRDP's VNC test server
(`crates/vnc-testserver`) answers as a Mac, and the UI test
`ConnectToVncTests` adds a VNC connection, gives the Mac's account and
password, sees the desktop and its pointer, and turns the phone; the script
checks the app signed in with Apple's sign-in and never asked a Mac's screen
to change size.

### Running on a device, and TestFlight

Put your team in `Local.xcconfig` beside `project.yml`
(`DEVELOPMENT_TEAM = <team id>`); git ignores that file, since the
repository is public, and `Signing.xcconfig` includes it. The first signed
build asks macOS for access to your signing key: build once from Xcode and
choose Always Allow. The bundle id is `io.github.guitar24t.lynxrdp`. For TestFlight,
archive the Release configuration (Product > Archive) and upload it from
the Organizer; App Store Connect will ask about export compliance, as the
app uses standard encryption (SSH).

## How it works

* **Connections** are kept in the app's container as JSON: host, user,
  ports, SSH options, desktop size, and which key -- never a password.
* **Keys** are generated in the app (Ed25519) or imported, and the private
  half is kept only in the Keychain: this device only, never synced to
  iCloud, optionally behind Touch ID or Face ID. To import the key you
  already use, paste it (on a Mac, `pbcopy < ~/.ssh/id_ed25519` reaches the
  device's clipboard by Handoff), choose the file, or drop it in on iPad --
  from Keys, or from a connection's editor, which then uses it. The key is
  read at once: its type and fingerprint are shown, it is named after its
  comment, a passphrase is asked only if it has one, and pasting the `.pub`
  half by mistake says so. Or make a key and share the public half (Keys >
  a key > Share) into the server's `~/.ssh/authorized_keys`. A connection
  with no key asks for the password each time.
* **Windows computers**: a connection's kind can be **Windows Remote
  Desktop**, for a Windows computer's own Remote Desktop on the network or a
  VPN. The first connection shows the computer's certificate and its
  thumbprint and asks whether to trust it; the password is asked for each
  time unless the connection remembers it, in the Keychain behind Touch ID
  or Face ID. The desktop is sized to the screen in its current orientation,
  clear of the Dynamic Island and home indicator, at the device's full
  resolution with Windows scaling it (the screen's scale on an iPad, two
  thirds of it on a phone: 200% on a 3x iPhone), and follows the screen
  round when it turns or the window changes size. Video comes as H.264,
  decoded by VideoToolbox; the computer's sound plays; clipboard text is
  shared; a hardware keyboard sends its physical keys so Windows applies its
  own layout, and the control bar has Ctrl+Alt+Del.
* **Macs and other VNC servers**: a connection's kind can be **VNC**. A
  Mac's Screen Sharing asks for the Mac account's name and password, as
  Apple's own app does; any other server for its VNC password, if it has
  one. VNC is not encrypted, so **Through SSH** sends it through SSH to the
  computer with this connection's key and host key check (a Mac needs
  Remote Login on). A Mac's screen stays its own size, zoomed to fit and
  panned like any desktop; a password can be remembered in the Keychain as
  for Windows.
* **App lock** (Settings, off until turned on): a PIN of 4 to 8 digits, and
  Touch ID or Face ID to unlock if you want, asked when the app opens and
  when you come back to it -- at once, or after 1, 5 or 15 minutes away.
  The lock covers sessions too and hides the app in the app switcher. See
  SECURITY.md, "On iPhone and iPad".
* **Host keys** are checked against the app's own `known_hosts`, with the
  same rules as the desktop: a new computer shows its fingerprint and is
  trusted only if you say so, and a changed key is refused.
* **Touch** works like a trackpad: drag to move the pointer, tap to click,
  two-finger tap to right-click, tap and then touch again and move to drag
  (or press and hold then drag, chosen in Settings > Touch), two-finger
  drag to scroll, pinch to zoom (the view follows the pointer). An iPad
  trackpad or mouse points directly.
* **Keyboard**: a hardware keyboard sends real key presses, following its
  layout; the software keyboard has a bar for Esc, Tab, Ctrl, Alt, ⌘, the
  arrows and F-keys, where a modifier applies to the next key.
* **Clipboard**: text copied in the desktop is put on the device's
  pasteboard; the Paste button sends the device's text to the desktop.
* **Background**: leaving the app disconnects cleanly, and coming back
  reconnects. The desktop keeps running on the server either way.

The desktop is drawn with Metal: changed rectangles are copied straight into
a texture, in the format the core already produces, and one quad is drawn
per display refresh while anything changes. The shaders are compiled at run
time, so building needs no Metal toolchain.

Not yet: file transfer, clipboard images, and multiple windows on iPad.
