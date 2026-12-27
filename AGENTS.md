# AGENTS.md

Guidance for coding agents working in this repository. `AGENTS.md` is the name
most tools look for; `CLAUDE.md` is a pointer to this file so that Claude Code
finds it too. Edit this file, never that one, and the two cannot drift.

LynxRDP is a from-scratch remote desktop stack in Rust: a Linux server that
serves X11 sessions over loopback only, and a GUI client for Windows, macOS and
Linux that reaches it through an SSH tunnel. There is no RDP or VNC code here —
the wire protocol is our own.

Read [ARCHITECTURE.md](ARCHITECTURE.md) for how the pieces fit together and
[SECURITY.md](SECURITY.md) for the threat model before changing anything in
`crates/server` or the transfer/clipboard paths. This file covers what those
two do not: commands, invariants, and the traps that have already cost a CI
cycle.

## Commands

The CI workflow (`.github/workflows/ci.yml`) is the source of truth. The first
two of these are steps of it verbatim; the third is a stand-in, not an
equivalent — CI runs `--lib --bins`, `--doc` and six integration suites as
separate steps: `e2e`, `daemon`, `tunnel_e2e`, `report_fixture` (the Rust
half of the monitoring payload pin, which needs nothing beyond cargo and was
once left out, leaving that pin enforced on the Python side only), and the
SSH client's `session` and `openssh`. It also
runs desktop-selection and graphical input/resize checks outside cargo
(`python3 tools/check-startwm.py` and
`python3 tools/check-session-ui.py`), plus the ignored display-dependent client
and X-server authorization/lifecycle tests that plain `cargo test` skips.

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings   # warnings are errors
cargo test --workspace                                  # Linux only; see below
```

**On macOS the second and third of those do not run — they fail to build.**
Both server binaries carry `#![cfg(target_os = "linux")]` with no `main`
outside it, and `crates/server` is an unconditional workspace member, so
anything that builds every target of every crate stops at
`error[E0601]: main function not found`. What works on a Mac is the line CI's
macOS leg runs, which covers everything that is not Linux-only:

```bash
cargo test -p lynxrdp-proto -p lynxrdp-ssh -p lynxrdp-core -p lynxrdp-mobile -p lynxrdp-client -p lynxrdp-filecopy
```

The server has to be built and tested on Linux.

**Build on a current stable toolchain, not just whatever is installed.** Several
rustc lints that `-D warnings` turns into errors exist only on newer releases --
the float-literal fallback on `impl Into<f32>` arguments is one that reached CI
this way. CI uses `dtolnay/rust-toolchain@stable`, so anything older than that
locally is a blind spot rather than a safe floor.

Narrower runs while iterating:

```bash
cargo test -p lynxrdp-proto                    # one crate
cargo test -p lynxrdp-server --lib             # unit tests only, no e2e
cargo test -p lynxrdp-server --test e2e -- --test-threads=2
cargo test -p lynxrdp-server --test daemon -- --test-threads=1
cargo test --workspace codec::                 # by module path
cargo test -p lynxrdp-proto codec::tests::noisy_tile_roundtrip -- --exact --nocapture
```

The thread limits are not decoration: `e2e` starts real `Xvfb` displays and
`daemon` binds real sockets and spawns processes. Running them wide is flaky.

**`LYNXRDP_REQUIRE_E2E=1` makes a missing dependency a failure instead of a
skip.** Every guard in the integration suites prints `SKIP:` and returns, and
cargo reports a test that returns as a test that *passed* -- so without this,
dropping `xvfb` from the CI apt line would leave the whole end-to-end suite
green while covering nothing. CI sets it on exactly the steps that install those
dependencies. Set it locally when you want to be sure a run is real; leave it
unset if you genuinely do not have `Xvfb` or `xclip`, and never set it for
`privdrop`, whose root check goes through the same guard — run it as an
ordinary user and the variable turns a correct skip into a failure, which
`privdrop.rs` says in its own header.

```bash
cargo test -p lynxrdp-server --test privdrop   # needs root; skips cleanly otherwise
cargo test -p lynxrdp-server --test tunnel_e2e # needs sshd; CI runs it now
```

The X-server authorization tests also exercise the default Snap-compatible
authority path, its permissions, refusal of unauthenticated X11 connections,
and cleanup. They need `Xvfb`, `xdpyinfo`, and an existing private
`/run/user/<your uid>` directory; CI supplies that directory if logind has not.

```bash
cargo test -p lynxrdp-server --lib session::xserver::tests:: -- --include-ignored --test-threads=1
```

Two dependencies are easy to miss because nothing else in the tree needs them.
`python3` is required by an ordinary unit test -- `x11/empty_drop.rs` shells out
to a fixture script for the empty-view contract, which is why the `--lib --bins`
step sets `LYNXRDP_REQUIRE_E2E` too -- and FUSE by the clipboard-file end-to-end
tests, because `lynxrdp_filecopy::Files::new` opens `/dev/fuse` and execs
`fusermount3`. Both now skip cleanly when the dependency is absent and fail
where that variable says the environment is supposed to have it. A container
with the `fuse3` package but no device node is the case the FUSE guard checks
both halves for.

**Two tests reach github.com and are `#[ignore]`d for it.** A suite that fails
on an aeroplane is a suite people learn to ignore, so neither CI nor a plain
`cargo test` runs them. They are the only check that the release listing still
has the shape the updater reads and that a published archive still installs,
which makes them worth running by hand when either end changes:

```bash
cargo test -p lynxrdp-client --lib -- --ignored --nocapture
```

That line picks up a third everywhere, `gui_paint`'s rendering benchmark, which
needs nothing and only prints timings. On Linux it picks up two more still — the
X11 file-clipboard test and the shared-window one — which need a display and
fail rather than skip without one; CI runs exactly those two under `xvfb-run`.

Widening `--ignored` across the workspace is a different matter, because two
ignored tests rewrite checked-in fixtures. Both now refuse unless told
explicitly: `LYNXRDP_WRITE_REPORT_FIXTURE` for the monitoring fixture and
`LYNXRDP_WRITE_WIRE_CORPUS` for `crates/proto/tests/corpus/messages.hex`, so a
bare `cargo test -p lynxrdp-proto -- --ignored` fails loudly rather than
quietly rewriting the one file that holds `MIN_COMPATIBLE_VERSION` to its
promise. The corpus refuses to change an existing encoding unless that floor has
risen, and refuses to create the file at all without `LYNXRDP_CREATE_WIRE_CORPUS`
-- deleting it was previously a way to launder a wire change past the check.

**`cargo build -p lynxrdp-server` on its own can fail to link with
`unable to find library -lxcb`,** on a host with `libxcb` but no `libxcb-devel`.
Building the server *with* the client (`--workspace`, or the release line the
packaging uses) resolves x11rb's features differently and links fine, which is
why CI never sees it. Build the workspace rather than chasing it.

The Python monitor viewer is a separate suite:

```bash
cd tools/lynxrdp-monitor
pip install -r requirements.txt pytest
QT_QPA_PLATFORM=offscreen python -m pytest tests/ -q
```

`QT_QPA_PLATFORM=offscreen` is required — the GUI tests drive a real Qt window
and there is no display in CI.

### Running the client

```bash
cargo run -p lynxrdp-client --bin lynxrdp                  # connection manager
cargo run -p lynxrdp-client --bin lynxrdp -- user@host     # straight to a session
LYNXRDP_CONFIG_DIR=/tmp/cfg cargo run -p lynxrdp-client --bin lynxrdp
```

`LYNXRDP_CONFIG_DIR` overrides where saved connections live and is the way to
exercise the launcher without touching your real `connections.toml`.

To drive the GUI headlessly (how the launcher was verified):

```bash
Xvfb :77 -screen 0 1024x700x24 &
DISPLAY=:77 cargo run -p lynxrdp-client --bin lynxrdp &
DISPLAY=:77 xdotool search --name "LynxRDP" ...
DISPLAY=:77 scrot -o /tmp/shot.png     # then read the PNG back
```

### Packaging

Every script is runnable locally; none needs the platform it targets except
where noted.

`python3 tools/check-startwm.py` tests the real session launcher with isolated
profiles and stand-in desktop executables. It needs no display or third-party
Python packages, runs on macOS and Linux, and checks Ubuntu/GNOME selection,
generic GNOME (RHEL), desktop priority, and user overrides. CI runs it on Ubuntu
and inside the AlmaLinux 9 packaging container.

```bash
packaging/package-server.sh amd64                    # .deb + .rpm (needs nfpm)
packaging/package-client.sh x86_64-unknown-linux-gnu linux-x86_64 lynxrdp
packaging/make-setup-exe.sh path/to/lynxrdp.exe dist # Windows installer; works on Linux
packaging/make-app-bundle.sh path/to/lynxrdp stage   # LynxRDP.app
packaging/make-dmg.sh stage/LynxRDP.app dist macos-aarch64   # macOS only (hdiutil)
assets/generate-icons.sh                             # only when the SVG changes
```

`make-setup-exe.sh` needs `makensis`: `apt install nsis` on Linux builds Windows
installers fine. Generated icons are committed, so a normal build rasterises
nothing.

The APT and RPM repositories are a static site the `publish-repo` job of
`release.yml` deploys to GitHub Pages after every release, rebuilt whole from
the server packages of the newest five releases:

```bash
packaging/collect-repo-packages.sh packages v0.1.0-rc.26 5   # needs gh
packaging/build-repo.sh packages site --key <fingerprint>    # needs dpkg-dev, apt-utils, createrepo-c, rpm, gnupg
```

Both run on Ubuntu; the RHEL side is verified by installing from the result
in an AlmaLinux container, which is what the CI step does with a throwaway
key.

Two settings live in the repository's GitHub configuration rather than in
the tree, and the job fails before its first step without them: Pages must
be enabled with "GitHub Actions" as the source, and the `github-pages`
environment that enabling it creates must allow deployments from `v*` tags
(its default rule admits only `main`; a tag-triggered release is rejected
with "not allowed to deploy to github-pages due to environment protection
rules"). GitHub also renames release assets, turning the tilde in
`0.1.0~rc.26` into a dot, which is why `build-repo.sh` names the files it
serves from the package metadata instead.

The server's maintainer scripts (`packaging/scripts/`) tell an upgrade from a
removal by what the package manager passes them -- dpkg's second argument to
`postinst configure`, rpm's instance count -- and the two paths differ on
purpose: an upgrade restarts the daemon and leaves running desktops alone
(the unit's `KillMode=process`), a removal ends them before their binaries
go. `/run/lynxrdp` is mode 0711 so the optional Unix listening socket inside
it is reachable, and that mode is set in three places that must agree: the
unit's `RuntimeDirectoryMode`, `lynxrdpd.tmpfiles` and `postinstall.sh`. The
`.deb` smoke test in CI covers install, upgrade, removal with a stand-in
process left in the unit's cgroup, and purge.

## Architecture

`ARCHITECTURE.md` has the detail. The parts worth knowing before you edit:

**Three processes, decreasing privilege.** `lynxrdpd` (root) listens on
loopback, identifies the connecting user (`SO_PEERCRED` for Unix sockets,
a `/proc/net/tcp` lookup for loopback TCP — `peer.rs`), opens a PAM *session*
(authentication already happened over SSH), drops privileges,
and hands the connected socket to a per-user `lynxrdp-session` over
`SCM_RIGHTS`. The session never runs as root and the daemon never touches pixel
data. `crates/server/src/handoff.rs` and `daemon/supervisor.rs` are where that
seam lives.

**The client is one binary with four entry points.** No arguments opens the egui
connection manager (`launcher.rs`); a destination opens a session
(`app.rs` over `lynxrdp_core::connection`); a `send`/`get`/`sessions`/`terminate` subcommand
runs headless; and the built-in SSH client runs this same binary as its prompt
window (`askpass.rs`), checked in `main.rs` before clap so a prompt is not
mistaken for a destination. On
Windows and Linux the launcher starts sessions by **re-invoking itself as a
child process** (`launch.rs`). That is forced — a process may hold only one
winit event loop, and eframe already holds it — so do not try to open a session
in-process. The upside is that a profile's arguments are exactly what a user
could type, so the launcher and the command line cannot drift. macOS is the
exception: one application hosts the manager and every session window in a
single event loop (`app/desktop.rs`), and `Sessions::start` queues a profile
there rather than spawning anything, so a child's pid, exit status or stderr
tail is inert on that platform.

**`crates/proto` is shared by both sides** and has no I/O. Anything that changes
the wire format (`message.rs`, `frame.rs`, `codec.rs`, `transfer.rs`) changes
both ends at once, but the two ends are deliberately *not* required to ship
together: server packages are installed by administrators while clients update
themselves, so the handshake negotiates. `PROTOCOL_VERSION` is what a build
speaks and `MIN_COMPATIBLE_VERSION` the oldest peer it will still hold a session
with; the server refuses anything below that floor and otherwise answers with
`agreed_version`, the older of the two, leaving the newer side to decide with
`can_speak` (`lib.rs`). Feature bits carry everything optional, and
`frame::EXTENSION_TAG_MIN` lets a peer discard an *unrecognised* message tagged
128 or above rather than drop the link over it.

The obligation that comes with the floor is the expensive half, and the reason
to read `lib.rs` before touching a layout: while it stays where it is, no message
that existed at that version may change shape. An older peer decodes the new
bytes with the layout it was built with, so a field that moved or changed width
is not an error to it — it is a plausible wrong value it will act on, in a
deployed session rather than in CI. `crates/proto/tests/wire_corpus.rs` holds
the exact bytes of every message and fails if any of them move. The one break
the floor cannot turn into a clean refusal is a new `TileEncoding`, a `u8`
nested inside `ScreenUpdate` with its own tag space and no skip rule; put one
behind a feature bit. `message.rs` argues that case in full.

**The headless client library is the test harness.** `lynxrdp_client::connection`
is a full protocol client with no window, which is what `tests/e2e.rs` drives
against a real session on Xvfb. New protocol features should be reachable from
it, or they cannot be tested end to end.

**Terminals over SSH** start at `Session::open_pty` (`crates/ssh/src/pty.rs`),
and **rterm** -- the user's Rob Terminal, github.com/guitar24t/rterm -- is
`crates/rterm`, ported from rterm's own `src/connect.rs`. Its tests attach to
real rterm sessions through a private sshd (`crates/test-sshd`, shared by the
tests that need one). They run every rterm command with `RTERM_SOCKET_DIR`
set to a directory of their own: rterm's default directory holds the
developer's real sessions, which a test must never list, attach to or kill.
Over SSH, rterm may not be on the command's PATH (Homebrew's is not, on a
Mac); the tests run it by its path, as `Rterm::at_path` does.

On the desktop a terminal is `Remote::Terminal` (`crates/core/src/terminal.rs`),
drawn by `crates/term` into a framebuffer so the session window shows it as
it shows a desktop. Two things to keep: a reason that a terminal's *program*
ended starts with `terminal::PROGRAM_ENDED`, which the window reads as "do
not reconnect" -- reattaching straight after the user detached from rterm
would undo what they did -- and `PtyEvent::Lost`, not `Closed`, is the one
that means the link went. To look at what the renderer draws, render a
`Terminal` and write its framebuffer to a PNG; the window itself cannot be
screenshotted from a shell without the Screen Recording permission.

**The VNC client is `crates/vnc`** (`lynxrdp-vnc`, on vnc-rs). Its tests
run against `crates/vnc-testserver`, LynxRDP's own RFB server, and in CI
against TigerVNC's Xvnc. vnc-rs itself is a copy in `vendor/vnc-rs`, 0.6.1
with a few changes (`LYNXRDP.md` there lists them): **do not move it to a
later version**, whose licence is no longer an open-source one, and mark a
change to it `LynxRDP:`. Its own tests run with `cargo test --manifest-path
vendor/vnc-rs/Cargo.toml --target-dir target/scratch`; delete the
`Cargo.lock` that leaves. What vnc-rs does that has to be worked around:

- It cannot be told a server is a Mac after it has started, and a Mac's
  sign-in needs the account and password up front: so `connect` reads the
  server's greeting and security types on a connection of its own first.
- Waiting for its next event holds the lock that sending input needs: the
  session's `select!` ends before anything is sent, and a resize, which
  waits for the server's answer among the events, runs as a task of its own.
- It asks only for the first picture; the session asks for the rest.
- It answers a client resize only from an update with nothing else in it,
  as TigerVNC sends one; a test server that adds the picture is dropped.
- A refused VNC password under RFB 3.8 comes back as `General(reason)`, not
  `WrongPassword`; cut text is read and written as UTF-8, where RFB means
  Latin-1, so only ASCII is sent.

**The RDP client is `crates/rdp`** (`lynxrdp-rdp`, on IronRDP). Its tests
run against `crates/rdp-testserver`, IronRDP's own server streaming a test
pattern and a tone, and in CI's `windows-rdp` job against a real Windows.
What has already cost time there:

- IronRDP's sign-in future is not `Send`, and the certificate question is
  answered from inside the TLS handshake; so each session runs on a thread of
  its own with a current-thread runtime. A shared multi-thread runtime fails
  to compile, or blocks a worker on the user.
- The clipboard channel asks for the client's format list while it is still
  starting, and does not finish starting until it is answered: answer that
  request even before `is_ready()`, or the channel never comes up.
- IronRDP's rustls configuration sets a `KeyLogFile`; `tls.rs` replaces it
  with `NoKeyLog`. Keep it replaced.
- On Linux, sound goes through ALSA, so building needs `libasound2-dev`, and
  OpenH264 is compiled from source, which needs a C++ compiler.
- Windows Server, which GitHub's runners are, may lack Media Foundation; the
  pipeline then offers no H.264, and the tests check that against
  `lynxrdp_rdp::h264_available()` rather than assume either way.

- The iOS app links the system zlib (`libz.tbd` in `project.yml`): IronRDP's
  bulk compression needs it, and the link fails with undefined `_deflate`
  without it. The Apple frameworks the core uses link themselves.
- iOS has no certificate store rustls-native-certs can read, so IronRDP's
  strict TLS configuration fails there; `tls.rs` then completes the
  handshake unverified and checks the certificate against the pins (or asks)
  before anything is sent. `ConnectToWindowsTests` is what found this.
- Windows opens Display Control a moment after sign-in, and a window asks
  for its size at once: `session.rs` holds the latest resize until the
  channel is ready, or it would go nowhere.

**The mobile apps share a Rust core.** `crates/mobile` wraps `lynxrdp_core`
and `lynxrdp_ssh` for Swift with UniFFI. So nothing in `crates/core` or
`crates/ssh` may depend on a window system, a GUI toolkit or a desktop-only
crate: the iOS build is what breaks, and CI's "Mobile core (iOS)" job is what
says so. To build it on a Mac, with rustup's iOS targets installed:

```bash
cargo build -p lynxrdp-mobile --target aarch64-apple-ios
cargo run -p lynxrdp-mobile --features bindgen --bin uniffi-bindgen-swift -- \
  target/aarch64-apple-ios/debug/liblynxrdp_mobile.a out --swift-sources --headers --modulemap
```

`tunnel_e2e`'s `the_mobile_core_reaches_a_real_session` drives it through a real
sshd to a real session, the way the app does.

The iOS app is in `apple/ios` (its README has the detail). Its Xcode project is
generated by XcodeGen from `project.yml` and is not checked in, nor is
`Generated/` (the XCFramework and Swift bindings `build-rust.sh` makes). CI's
"iOS app" job builds the Rust, generates the project and runs the app's unit
and UI tests on a simulator:

```bash
cd apple/ios && ./build-rust.sh && xcodegen generate
xcodebuild test -project LynxRDP.xcodeproj -scheme LynxRDP -skipPackagePluginValidation \
  -destination 'platform=iOS Simulator,name=<an iPhone>' \
  CODE_SIGN_STYLE=Manual CODE_SIGN_IDENTITY=- DEVELOPMENT_TEAM=
```

Three things about that build have already cost time. Signed ad hoc, as
above, the app has a Keychain in the simulator; built with
`CODE_SIGNING_ALLOWED=NO` it has none, and importing a key fails with "A
required entitlement is not present". The UI tests start the app with
`LYNXRDP_DATA_DIR`, which gives it empty files and a PIN lock that lives in
memory (`AppFiles.isScratch`): a PIN the developer set in the simulator
would otherwise lock the tests out, and a test's PIN would lock the
developer out. UniFFI's two default
module names differ (`lynxrdp_mobile` for the modulemap, `lynxrdp_mobileFFI`
for what the Swift imports), so `--module-name lynxrdp_mobileFFI` is not
optional. And the shaders are compiled at run time from source in
`Renderer.swift` rather than from a `.metal` file, because Xcode no longer
installs the Metal toolchain by default and a build that needs it fails on a
fresh machine and on CI.

## Invariants

These are load-bearing. Breaking one is a security or compatibility regression,
not a style question.

- **Loopback only.** `lynxrdpd` refuses a non-loopback bind at two layers
  (`config.rs` validation and a check in `lynxrdpd.rs` after binding). Both
  stay. The server is reachable only through an SSH tunnel by design; there is
  no "listen on 0.0.0.0" option to add.
- **No passwords or passphrases on disk.** Saved connections hold host, user,
  port, identity *path*, and display options — never a secret. The SSH
  client asks through a `Prompter` (`crate::prompt`) each time and keeps
  nothing. `profiles.rs` has no field for one; do not add one. The one
  exception is deliberate and narrow: a Remote Desktop connection set to
  remember its Windows password keeps it in the *system keychain*
  (`crates/client/src/credentials.rs`), never in a file; the profile holds
  only the `remember_password` switch.
- **RDP certificates are refused, never argued with, too.** `crates/rdp`
  pins a Windows computer's certificate on first use (`certs.rs`) and
  refuses a different one without a prompt, exactly as `known_hosts.rs` does
  host keys; the user forgets a pin deliberately. And the password is asked
  for only after the certificate is trusted (`session.rs`, `connect`): keep
  that order, or a man in the middle gets the NLA exchange to attack.
- **Host keys are refused, never argued with.** `crates/ssh/src/known_hosts.rs`
  is the client's only defence against a man in the middle now that OpenSSH is
  not in the path. A changed or revoked key, or a host known only by other
  key types or unreadable lines, is a refusal with no option that connects
  anyway; only a host with no entries is ever asked about. Keep it that way,
  and keep `StrictHostKeyChecking=no` refused: a convenience here is the whole
  of the security of every session.
- **Unsupported SSH options are refused by name.** The built-in client
  implements the options in `lynxrdp_ssh::options::SUPPORTED` and refuses any
  other given explicitly, at save time in the launcher and at connect time;
  only `~/.ssh/config`, which other programs share, has the rest skipped.
  Adding an option means implementing it, not accepting it.
- **Monitoring reports are obfuscated, not encrypted.** The ChaCha20-Poly1305
  key is compiled in *and* printed in `reporting/seal.rs`. It stops a `tcpdump`
  from reading as an inventory of hostnames; it stops nothing else. Say so
  plainly in any docs you touch. The wire format carries a version byte so a
  real per-deployment key can be added later without a flag day.
- **Rust and Python are pinned to each other.** The report format is asserted by
  a known-answer test on both sides (`reporting/seal.rs` and
  `tools/lynxrdp-monitor/tests/test_crypto.py`). Change one, change both, or the
  suites diverge silently.
- **Every Linux binary that ships is built against the RHEL 9 glibc** inside
  an AlmaLinux 9 container — the server packages, the client packages, and
  the `linux-<arch>.tar.gz` client archive the updater downloads, which the
  `package-server` job produces from the same binary as the packages. glibc
  is backward but not forward compatible: binaries linked against the
  runner's newer glibc will not start on RHEL 9, and the updater compares
  release tags, never glibc, so an archive built on the runner would update
  an older host into a binary its loader refuses. The `build-client` Linux
  legs in CI test and build only. `packaging/check-glibc-floor.sh` enforces
  the floor in CI.
- **Nothing needs a C library installed.** x11rb, not xlib; PAM is `dlopen`ed
  at runtime (`daemon/pam.rs`) so one binary works with or without PAM present.
  Keep new dependencies in that spirit. The updater's TLS is rustls with
  bundled roots for the same reason — there is no system library to find. The
  tree is not *pure* Rust, though, and never was: `zstd-sys` compiles vendored
  libzstd into both binaries, `aws-lc-sys` compiles AWS-LC under the
  updater's TLS (rustls's provider since `ureq` 3.4; `ring`'s is deprecated
  there for lacking post-quantum key exchange), and `ring` brings C and
  assembly in under the built-in SSH client (`crates/ssh`, which uses it
  rather than AWS-LC because ring builds for iOS and Android with nothing but
  the platform's own compiler). So a build host needs a C compiler. Vendored
  C a crate builds for itself is fine; a library the operator has to install
  is not.
- **The updater matches release assets by suffix.** `update::asset_suffix`
  looks for `-linux-x86_64.tar.gz`, `-windows-x86_64.zip`,
  `-windows-x86_64-setup.exe` and so on, where the platform names come from
  `release.yml`: the `build-client` matrix for macOS and Windows, and
  `linux-<arch>` from the `package-server` job for Linux. Renaming an asset
  in `package-client.sh`, or dropping `SHA256SUMS` from the release job,
  does not fail any build: it
  makes every deployed client report "no published download for this
  platform" instead. Change one, change `update/mod.rs`.
- **`LYNXRDP_RELEASE_TAG` is how a build knows which release it is.**
  `release.yml` sets it, `build.rs` bakes it in, and a build without it
  refuses to replace itself. Do not try to derive this from
  `CARGO_PKG_VERSION`: the workspace version stays `0.1.0` across every
  candidate, so `v0.1.0-rc.6` would compare as *older* than a build that
  reported `0.1.0`. To exercise the updater locally, build with a fake older
  tag: `LYNXRDP_RELEASE_TAG=v0.1.0-rc.1 cargo run -p lynxrdp-client --bin lynxrdp`.
- **`rust-version` is the stable release current when it was last raised.**
  CI builds only with the newest stable, so a floor below that is a claim
  nothing checks: under resolver 2 the manifest said 1.80 while the lockfile
  had come to need 1.88, and an `ureq` pin meant to hold 1.80 was holding
  nothing. The workspace is on resolver 3 now, which prefers dependency
  versions that build on the declared floor, so raise `rust-version` when
  you move the toolchain on and let `cargo update` follow it -- not the other
  way round.
- **Package versions come from the release tag.** `package-server.sh` turns
  `v0.1.0-rc.26` into nfpm's `version 0.1.0` plus `prerelease rc.26`, so the
  package is `0.1.0~rc.26-1`; dpkg and rpm both rank the tilde below the bare
  version, which is what lets the repository offer each candidate over the
  last and the final release over all of them. A tag whose base disagrees
  with `Cargo.toml` fails the build. Every release before v0.1.0-rc.26
  shipped `0.1.0-1`, which sorts *above* every candidate, so `REPO_FIRST_TAG`
  in `release.yml` keeps those out of the repository; never lower it.
- **The package repositories are signed with one key, and the packages
  install its public half.** The private key is the
  `LYNXRDP_PACKAGE_SIGNING_KEY` secret of the `github-pages` *environment*,
  not of the repository: only a job that names that environment can read
  it, and the environment admits runs from `v*` tags and `main` alone, so
  neither a pull request nor any other job in any workflow ever sees it. `packaging/keys/lynxrdp-packages.asc`
  is the public half, installed by the server packages as the apt keyring
  and the RPM key, and `build-repo.sh` refuses a signing key whose
  fingerprint differs from that file. CI builds the repositories with a
  throwaway pair and installs from them, so the layout is checked on every
  run without the secret. To rotate: ship one release still signed with the
  old key whose packages carry the new public file, then replace the
  secret; a server that skipped that release reinstalls from the releases
  page.
- **A root resize is followed by compositor nudges, and they stay.** The
  session resends the whole screen after a size change, but what it resends
  is the X server's framebuffer, and a compositor caught by the change may
  never paint a full frame into it again -- a GNOME session reached this
  way was black for as long as anyone waited, with every process healthy,
  mutter pasting only newly changed rectangles onto a stage window the
  resize had emptied. `x11/repaint.rs` sends an `Expose` over the whole
  stage window (the children of the Composite overlay) after every resize
  and again when `_NET_WM_CM_S0` changes hands, spread over a few seconds so
  a compositor still starting at the resize is caught too, and once more
  whenever the screen is still all black within a minute of the compositor
  arriving. The e2e tests stand in a compositor and watch its stage for
  exactly that series. Do not "tidy" the repeats into a single nudge: the
  one sent at the resize is the one a starting compositor is guaranteed to
  miss. And do not go back to mapping a hint window: that queues a redraw
  of the hint's own pixels, which is precisely what a probe of the black
  session saw mutter do with a new window, and nothing more. To see any of
  this against a real compositor, `crates/client/examples/headless_probe.rs`
  holds a connection and prints how much of the picture is black
  (`PROBE_BURST_MS` times a resize burst into the shell's startup); painting
  the stage window black from another X client puts a healthy GNOME into
  exactly the state the field showed, and a fixed session heals it within a
  second where 0.1.3 never did.

## Platform traps

Real failures from this repo, each of which passed on Linux first:

- **NSIS wants native Windows paths.** Under Git Bash, MSYS rewrites
  `/d/a/...` to `D:/a/...` on the way to `makensis.exe`, and NSIS reads the
  forward slashes literally — "no files found" on a file that is plainly
  there. `make-setup-exe.sh` runs paths through `cygpath -w` for this reason.
  Linux `makensis` accepts forward slashes, so a local test will not catch it.
- **NSIS is not on the GitHub Windows runners.** CI installs it with
  `choco install nsis`; do not assume the image has it.
- **`[ -x "$f" ] && VAR=...` exits a `set -e` script** when the test simply
  fails. Use `if`. The packaging scripts are shellcheck-clean by convention and
  not by enforcement: no workflow runs it, so only review catches a regression.
  `check-glibc-floor.sh` already breaks the rule and gets away with it — the
  loop is a non-final pipeline stage whose exit status is discarded — so tidy
  the style if you are in the file, but do not go hunting for a failure that
  cannot happen.
- **The Windows client is built for the GUI subsystem**
  (`#![windows_subsystem = "windows"]`), so it does not flash a console from
  Explorer. `console.rs` reattaches to the parent terminal to keep the command
  line working — if you add early output, make sure it still lands there. The
  flip side: a console program started by a process *without* a console gets
  a visible one of its own, which is how the old external `ssh.exe` once kept
  a console window open for the whole session. Spawn console programs through
  `console::hide_child_console`, which applies `CREATE_NO_WINDOW` only when
  there is no console of ours to inherit; `crates/ssh` cannot reach it and
  starts a `ProxyCommand` with `CREATE_NO_WINDOW` itself.
- Clipboard file lists have no cross-platform crate: X11 `text/uri-list`,
  Windows `CF_HDROP`, macOS `NSPasteboard`, three implementations in
  `fileclip.rs` behind one interface. A change to one usually needs all three.
  The *contents* behind those lists are a second set of three, in the separate
  `crates/filecopy`: a FUSE mount on Linux, an `IDataObject` serving virtual
  `FileContents` on Windows, a loopback WebDAV server on macOS. The client
  publishes session files to the local desktop through it, and the session
  publishes client-copied files into X11 through the same type
  (`session/lazy_clipboard.rs` is one `pub use`), so a change there can land in
  two crates at once.

## Releases

Pushing a tag matching `v*` is the normal way to cut one — the workflow builds
every artifact and creates the GitHub release:

```bash
git tag -a v0.1.0-rc.4 -m "LynxRDP v0.1.0-rc.4"
git push origin v0.1.0-rc.4
```

**A hyphen in the tag marks it a prerelease** (`contains(tag, '-')` in
`release.yml`), so `v0.1.0-rc.4` is a prerelease and `v0.1.0` is not. Check the
existing tags before picking a name; releases so far are `v0.1.0-rc.1` onward.

The workflow also accepts a `workflow_dispatch` input that **creates the tag
itself** (Actions → Release → Run workflow → `tag: v0.1.0-rc.4`). That is the
fallback for an environment where pushing a tag ref is not permitted — some
sandboxed sessions hold a write grant scoped to their working branch and get an
HTTP 403 on the tag push. Reach for it only after a real tag push fails; it is
not the preferred route.

A pushed tag ships the commit the tag points at; a dispatch ships the head of
the ref you dispatch against (`main`) and creates the tag there.

CI builds the Windows `setup.exe` and macOS `.dmg` on **every** run, not only
at release time, so a broken installer script fails the pull request that broke
it rather than a release.

## Conventions

Comments explain *why*, in prose, and are worth reading before matching them —
this codebase leans harder on that than most. A comment that restates the code
is noise; a comment recording the constraint that forced the code (a
platform quirk, a protocol rule, a rejected simpler approach) is the norm here.
The same applies to commit messages: they explain the reasoning, not just the
change.

`main` uses merge commits, not squashes.
