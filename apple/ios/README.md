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
the project. The app target runs `build-rust.sh` as a build phase, building
the Rust to match the configuration (debug for Run, release for Archive),
so after the first run Xcode keeps it up to date by itself.

Tests: `xcodebuild test -project LynxRDP.xcodeproj -scheme LynxRDP
-destination 'platform=iOS Simulator,name=<an iPhone>'`, which CI's "iOS app"
job also runs. The Rust core is tested end to end on Linux by `tunnel_e2e`,
through a real sshd to a real session.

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
  iCloud, optionally behind Face ID. Share the public half (Keys > a key >
  Share) into the server's `~/.ssh/authorized_keys`. A connection with no
  key asks for the password each time.
* **Host keys** are checked against the app's own `known_hosts`, with the
  same rules as the desktop: a new computer shows its fingerprint and is
  trusted only if you say so, and a changed key is refused.
* **Touch** works like a trackpad: drag to move the pointer, tap to click,
  two-finger tap to right-click, press and hold then drag to drag, two-finger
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
