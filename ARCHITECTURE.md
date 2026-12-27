# Architecture

## Processes

```
lynxrdpd (root)
 ├─ listens 127.0.0.1:3390 (and optionally a Unix socket)
 ├─ identifies the peer uid: /proc/net/tcp for TCP, SO_PEERCRED for Unix
 ├─ access policy (min uid, allow/deny lists, groups)
 ├─ handoff worker pool (16 workers, at most two connections per uid)
 └─ per user: lynxrdpd --supervise (root)
              ├─ pam_open_session("lynxrdp")   ← systemd-logind session, XDG_RUNTIME_DIR, limits
              └─ lynxrdp-session (setuid user, own session id)
                   ├─ Xvfb -auth <private cookie> -displayfd …
                   ├─ startwm.sh → the desktop environment
                   ├─ core thread: capture, encode, input, cursor, clipboard, flow control
                   └─ control socket: accepts client fds handed over by lynxrdpd
```

Only the first three lines run on the listening thread. They cost
microseconds, and the `/proc/net/tcp` lookup has to happen there because it
needs the peer's socket to still be in the kernel's table. The handoff itself
does not: a cold start budgets 45 seconds for Xvfb, and a session its owner
has stopped never answers at all, so it runs on a pool of sixteen workers
behind a queue of thirty-two, of which any one uid may hold two places at
once. Past that the connection is refused rather than left waiting: a queue
that grew instead would hold client sockets for as long as one stopped session
cared to stall, and would eventually hand a worker a connection whose client
gave up minutes ago. One uid's handoffs are then serialised among themselves by
a start latch -- two spawning at once would leave one supervisor holding an X
server on a socket the other had just unlinked.

The daemon never touches pixels or input. Once it has handed the client
socket to the session process (`SCM_RIGHTS` over a root-only Unix socket in
`/run/lynxrdp/sessions/`), it is out of the picture. A daemon restart
therefore does not affect running sessions; the new daemon finds the
control sockets and reuses them.

`lynxrdp-session` can also be run directly by a user with `--listen`; it
then performs the same `/proc/net/tcp` uid check itself.

## Session core

One thread owns the X connection objects and all decisions. It selects over
one event channel -- X events (forwarded by a reader thread), client messages
(forwarded by a per-connection reader thread) and the file worker's replies all
arrive on it -- a frame timer, and a housekeeping tick.

Frame pipeline:

1. `DamageNotify` sets a dirty flag. Nothing is fetched yet.
2. When a frame is allowed (client acknowledged enough frames, frame
   interval elapsed), the accumulated damage region is fetched
   (`XDamageSubtract` + `XFixesFetchRegion`), coalesced into tile-aligned
   rectangles, and captured with `XShmGetImage` (one request per
   rectangle, or the whole screen when damage is widespread).
3. Before diffing, the encoder looks for a vertical translation between
   the reference frame and the new one (row hashes propose a shift, then
   the pixels are compared to confirm it). A match becomes a `CopyRect`:
   the client moves pixels it already holds, so scrolling costs a dozen
   bytes instead of a screenful.

   The search runs **per damage region, never over their union**. A union
   spanning a scrolling pane and an unrelated change beside it contains
   rows that moved for two different reasons, and then no single shift
   explains any of them -- folding does not weaken detection, it ends it.
   Rows that did not change are compared before anything is hashed, which
   is what keeps an idle screen from paying for the search.

   Every copy found across every region is applied to the reference in
   **one batch**. The decoder reads all sources before writing any
   destination, so applying them one at a time would leave the encoder's
   reference holding a different picture from the client's framebuffer
   wherever two copies overlap -- silently, permanently, and invisibly to
   the tile pass that is supposed to catch differences.
4. The encoder then compares each 64×64 tile against the reference frame
   and trims to the bounding box of changed pixels. Each tile is stored
   either as packed 24-bit RGB or, when it has at most 256 distinct
   colours, as a palette plus 1/2/4/8-bit indices — whichever is smaller —
   and then compressed with LZ4 or Zstd if that shrinks it further. A
   single-colour tile short-circuits to three bytes.

   The codec is lossless throughout: the client's framebuffer is always
   bit-identical to the server's, which is what keeps text crisp and lets
   the property tests assert exact round-trips.
5. The copies and tiles are batched into one `ScreenUpdate`, which is
   queued to the writer thread. A bounded number of frames may be
   unacknowledged; further damage accumulates and is sent as one frame
   after the next ack. The client therefore never has a backlog of stale
   frames.

   `max_in_flight` (default 2) is the *floor* of that bound rather than
   the bound itself, because two frames per round trip is 20 fps at 100 ms
   on a transport that is by design a WAN SSH tunnel, and a bigger
   constant is no answer either: the right number is the bandwidth-delay
   product measured in frames, and only the link knows it. Each
   acknowledgement therefore moves the window one slot towards the number
   of frames that fit in the measured round trip, and one slot back when
   the path has shortened or a sample says the frames already out there
   are queueing — never below the configured value, and never above eight,
   past which it would be buffering rather than pipelining. The estimate
   behind it is a windowed *minimum* of recent samples, so the window
   tracks the path rather than the backlog it created itself.
   `max_in_flight_auto = false` turns the adaptation off and holds the
   window at the configured value; a session reads no configuration file of
   its own, so that reaches it as `--no-auto-in-flight` on the argument
   list the daemon builds.

Input is applied the moment it arrives, ahead of frame work. Pointer motion
is injected with `XTestFakeInput`; keys are mapped from keysyms using the
server's keyboard mapping, with temporary Shift/AltGr presses when the
client's layout differs, and dynamic binding of unmapped keysyms to spare
keycodes (how `xdotool` types Unicode).

The cursor is not captured into frames: XFIXES cursor images are sent when
the shape changes and the client draws the pointer itself at its local
mouse position, so pointer feedback is independent of network latency.

Root resizes are adopted from `RRScreenChangeNotify`, whoever caused them
(the client's viewport, an `xrandr` in the session, or the desktop applying
a saved layout), and every adoption is followed by a full refresh. That
resends what the X server holds -- which is only a desktop once the
compositor has painted one. A resize that lands while GNOME Shell is
starting can leave its stage window empty with no full frame ever queued
-- mutter presents only the rectangles that changed, and software GL
gives it no buffer age to notice the loss by -- and the session then
faithfully serves a black screen from a healthy desktop. `x11/repaint.rs`
is the answer: after every root size change, and again when a compositing
manager takes `_NET_WM_CM_S0`, the session sends an `Expose` over the
whole of the compositor's stage window (the children of the Composite
overlay) a few times over the next seconds, which mutter answers with a
full redraw and a full swap. For a minute after the compositor arrives an
entirely black screen earns another. Without a compositor there is no
stage and nothing is sent.

## Protocol

Length-prefixed binary messages (see `crates/proto/src/message.rs`),
little endian, no TLS (the SSH tunnel provides confidentiality and
integrity). Handshake: `ClientHello` → `ServerHello | Rejected` → full
`ScreenUpdate`. `PROTOCOL_VERSION` rises whenever the protocol gains
anything, but the two ends are not required to match it:
`MIN_COMPATIBLE_VERSION` is a separate floor that moves only for a change an
older peer cannot survive, and the server answers with the older of the two
numbers so that an old client's plain equality check still passes. The agreed
number is then put aside; what each side may actually do is carried by the
feature bits the two hellos exchange, not by the version.

Message tags below 128 are **structural**: a peer that cannot decode one
cannot stay in sync, so an unknown tag there is fatal. Tags at or above 128
are **skippable extensions**, discarded whole by the framing layer, which
costs nothing because the length prefix already says how much to throw
away. That range exists so a newer peer can send an optional message
without dropping the connection to an older one -- its value is entirely in
the *older* peer, which is why it is worth having before anything uses it.

Pixels travel as tightly packed 24-bit RGB. The client keeps a framebuffer
in `0x00RRGGBB` and presents it with `softbuffer`, which maps directly to
the window system's native format on all three platforms.

## Transfer channel

Clipboard images, clipboard file copies and explicit file transfers all
share one mechanism (`crates/proto/src/transfer.rs`): an offer the peer may
accept or refuse, then numbered 64 KiB chunks, then an end marker. Both
directions run over the same connection as the screen stream, so it must
never stall interaction:

* Chunks are capped at `CHUNK_SIZE`, so a frame waits for at most one chunk
  to drain rather than a whole file.
* The sender keeps at most `WINDOW_CHUNKS` chunks of any one transfer
  unacknowledged, which bounds how much of a large file can be in flight.
* `GLOBAL_WINDOW_CHUNKS` bounds the total across *all* transfers. The
  per-transfer window alone says nothing about how many transfers there
  are, and staging a clipboard file copy fans out one per file -- so the
  guarantee above is about the queue only because this third bound exists.
* Transfers that land in memory rather than on disk are capped separately,
  in size and in number: `MAX_TRANSFER_SIZE` is the right bound for
  something streaming to a file and the wrong one for a `Sink::Memory`.

A receiver decides what to do with each offer through a `TransferPolicy`,
which returns either an in-memory sink or a file. That is the single place
each side enforces what it is willing to receive, so the rules live in one
readable function per side rather than spread through the message loop.

An offer names the formats available; what then moves depends on the
format, and it is the same in both directions. Text is sent eagerly, being
small. File copies are the on-demand case: the offer publishes names and
sizes, and each file's contents cross only when something on the receiving
side reads it (the next section). Images are not: the session (`engine.rs`)
and the client (`connection.rs`) each request the PNG as soon as an offer
advertises one, so a large screenshot copied while a session is open crosses
the tunnel whether or not it is ever pasted. A copy you never paste is
therefore free for files and costs the whole image for an image.

## File I/O and clipboard batches

The session's bounded file worker owns all file handles. The core submits jobs
without waiting for a queue slot; overload fails a transfer rather than stopping
input and capture. Read adapters return `WouldBlock` until data arrives, preserving
partial chunks in the transfer sender. Final publication is also polled: the
receiver retains its sink until the worker confirms the rename, then reports
success. Worker events wake the core, with housekeeping retries and a timeout
for stalled reads and publication. Pending opens are capped at 64 per session.
Dropping an adapter cancels queued work without sending a blocking cleanup job;
the worker releases cancelled handles when it can next run.

Both sides share `proto::clipboard_batch`'s naming rules, which sanitise and
deduplicate on every platform rather than under `cfg(windows)`, so that the set
of collisions is the same everywhere and the case that silently overwrites a
file cannot appear only on the platform nobody tested on. The `ClipBatch` type
itself now backs drag-and-drop alone (`session/drop.rs`): one slot per file, at
most eight requests outstanding, every id resolved exactly once whether it
arrived or failed, and a batch that lost a file cancelled whole rather than
delivered short. A clipboard copy plans no batch -- it publishes names and
sizes at once through `lynxrdp_filecopy::Files` and fetches contents only when
the native reader asks. Disconnect clears transfer state but keeps the server's
ID allocator advancing. Open callbacks are generation-checked before their
pending entry is removed.

`proto::atomic_file` stages on the destination filesystem and publishes only on
successful completion. The server resolves upload parents using directory
handles and `openat(O_NOFOLLOW)`, then retains the parent handle through the
rename. Both sides preserve existing destinations unless explicitly instructed
to replace them. The `ATOMIC_FILES` feature bit negotiates the optional
`TransferOptions` message (extension tag 129); every existing wire layout and
the protocol floor remain unchanged. Unknown extensions are still skipped;
known extensions are decoded normally.

Session administration uses a separate SSH command, not a desktop connection.
`lynxrdp-session --list-sessions` inspects only the caller's process ownership
and session executable identity. Termination opens a pidfd and rechecks the
process start token and owner before sending SIGTERM, avoiding PID reuse.
The launcher performs these commands on a worker and exposes reconnect and
confirmed termination in its Running Desktops window.

## Client

`crates/core/src/connection.rs` is a UI-free protocol client used by the
GUI, the mobile apps and the tests; it lives in `crates/core`, with
`tunnel.rs` and `outbound.rs`, so that nothing it needs drags in a window
system, and the desktop client re-exports it as `lynxrdp_client::connection`.
`app.rs` is a winit `ApplicationHandler` on top of it.

### SSH

The client speaks SSH itself (`crates/ssh`, on `russh`), on every platform:
iOS cannot start another program and Android ships no `ssh`, and one
implementation everywhere cannot drift from another. `tunnel.rs` makes an SSH
connection and opens a `direct-tcpip` channel to the server's loopback port
(or a `direct-streamlocal` one to its socket) for each connection the client
makes; a reconnection opens a new channel on the same SSH connection while it
lives, and makes the SSH connection again when it has gone. The channel comes
back as a `ChannelStream`, which does what `connection.rs` asks of a socket --
clones, read and write timeouts, a shutdown that wakes a blocked reader -- so
the protocol client cannot tell the difference. There is **no local listening
socket**: the forward ends inside this process, so there is no port or socket
path for another process, or another user, to reach in place of the client.

The SSH crate's API is synchronous over a small private tokio runtime, because
everything above it is threads. What OpenSSH used to own is now its own,
written out rather than left to library defaults:

* `known_hosts.rs` checks host keys against `~/.ssh/known_hosts` (hashed
  entries, `[host]:port`, patterns and negation, `@revoked`, `HostKeyAlias`).
  A changed key, a revoked one, and a host known only by keys of other types
  or by lines that cannot be read are all refusals, never questions; the key
  types a host is known by are offered first in the handshake, so an honest
  server always answers with the key on file. Only a host with no entries is
  asked about, and recorded if accepted.
* `auth.rs` authenticates in OpenSSH's order -- keys held in memory (the
  mobile apps'), the agent, key files, keyboard-interactive, password --
  following partial success for key-and-code setups. A key file is offered
  before it is used, so only the key the server accepts has its passphrase
  asked for.
* `options.rs` and `config.rs` take a fixed set of OpenSSH options from a
  saved connection, the command line and `~/.ssh/config` (with `Include`,
  without `Match`). An explicit option outside the set is refused by name.

Questions go through a `Prompter`. `crate::prompt` picks one per process: the
macOS broker (shown in the manager window), a helper window (this binary run
as a separate process, since a session on Windows or Linux makes its first
connection before it has a window and a process may create only one event
loop), or the terminal.

Nothing on the winit thread waits for the network. Sends are queued to a writer
thread (`outbound.rs`) behind a bound on both messages and bytes, and an
overloaded link is **closed rather than trimmed**: dropping a message to relieve
pressure would eventually drop a key or button *release*, and a modifier stuck
down on the remote desktop is worse than a connection that ends and says so.
Reads are drained under a few milliseconds' budget per turn of the event loop,
because transfer chunks, acknowledgements and pings produce no UI event at all
and a fast transfer could otherwise keep a zero-timeout poll running
indefinitely; whatever is left is picked up next turn rather than waiting on the
idle timer. The reader wakes the loop once per burst instead of once per
message, for the same reason.

The binary has two entry points. Started with a destination it opens a session
window directly; started with no arguments it opens the connection manager
(`launcher.rs`, an egui window over `profiles.rs`), and **connecting re-invokes
the same executable as a child process** (`launch.rs`).

On Windows and Linux that split is forced and then useful. Forced, because a
process may hold only one winit event loop, and the launcher already holds
one — a session cannot open its window in the launcher's process. Useful,
because several sessions can then run at once, a session that dies cannot take
the manager with it, and the argument list a saved connection produces is
exactly what a user could have typed, so the GUI and the command line cannot
drift apart.

macOS is the exception. There one application owns the manager and every
session window in a single event loop (`app/desktop.rs`, reached from
`launcher::run`), and connecting queues a profile for that host rather than
spawning anything -- so anything that assumes a child process on this path
(a pid, an exit status, a tail of the session's stderr) is inert there.

`profiles.rs` holds no credentials of any kind. The SSH client asks for what
it needs at connect time, and a second, weaker copy of it on disk would be a
liability with no benefit.

`update/` is the connection manager's self-updater, and it lives on the
launcher side only — the menus that could offer an update are the launcher's,
and replacing an executable under a desktop that is mid-keystroke would be
rude.
Its shape follows the same rule as the rest of the client: everything that
decides anything is a pure function taking its inputs as arguments — which
release, which asset, whether this installation may be replaced and how —
because none of the interesting cases (a `.deb` install, an Intel Mac with no
download, a working copy) exist on the machine running the tests. Only
`update/fetch.rs` and `update/install.rs` touch the world, and the swap they
perform always unpacks to a staging name on the target's own filesystem and
then renames, so nothing is ever half an executable. On Linux the new file is
renamed over the old one and on macOS APFS exchanges the two bundles in one
step, so there is never a moment without a working application; Windows, and
a macOS volume that cannot swap, move the old build aside just before the new
one lands, and an update interrupted in that instant leaves both under
staging names beside an empty slot, which the next start of either puts
right.

The version a build believes it is comes from `LYNXRDP_RELEASE_TAG`, stamped
in by `build.rs` from the release workflow. The Cargo version cannot answer
that question: it stays `0.1.0` across every release candidate, so a build
from `v0.1.0-rc.5` would read itself as `0.1.0` and conclude that
`v0.1.0-rc.6` was a downgrade. A build without the tag is not a release build
and will not replace itself.

## Windows Remote Desktop

`crates/rdp` (`lynxrdp-rdp`) is a Microsoft RDP client on IronRDP's crates,
with no user interface, for the desktop client and the mobile core alike.
`RdpClient::connect` runs the connection on a thread of its own with a
single-threaded tokio runtime -- IronRDP is async, its sign-in is not
`Send`, and connecting waits inside the TLS handshake while the user decides
about a certificate -- and returns once the desktop is up:

* TCP, the RDP negotiation, TLS with the certificate checked
  (`tls.rs`, `certs.rs`), then NLA with the password, asked for only then.
* The session task owns IronRDP's `ActiveStage` and selects between the
  server's messages and the client's commands (input, resizes, clipboard).
  IronRDP composites legacy bitmaps and the graphics pipeline (MS-RDPEGFX)
  into an image of its own; each changed rectangle is copied into a
  `Framebuffer` shared with the user interface, which is told a frame is
  ready, coalesced.
* H.264 for the graphics pipeline is decoded by the platform's own decoder
  (`h264.rs`): VideoToolbox on macOS and iOS (`vt.rs`, returning YUV planes,
  so AVC444 works), Media Foundation on Windows, OpenH264 built from source
  elsewhere. Without one, the pipeline is offered without H.264 and Windows
  uses RemoteFX Progressive, ClearCodec or planar bitmaps.
* Keys go as scancodes of the physical keys, so Windows applies its own
  layout; text with no key behind it goes as Unicode (`input.rs`).
* Clipboard text over CLIPRDR (`clipboard.rs`), sound over RDPSND through
  IronRDP's `cpal` player, with AAC decoded here (symphonia) where that
  player cannot (`sound.rs`), and resizes through Display Control.

`crates/rdp-testserver` is IronRDP's own server streaming a test pattern and
a tone, ported from WRHS; it is a test fixture, never shipped.

## VNC

`crates/vnc` (`lynxrdp-vnc`) is a VNC client on vnc-rs (a copy with a few
changes, in `vendor/vnc-rs`; its `LYNXRDP.md` says what and why), with no user
interface, like the RDP one. `VncClient::connect` runs on a thread of its
own with a single-threaded tokio runtime, making the SSH connection first
when the server is reached through SSH (`Session::forward_stream` gives a
channel as a tokio stream, pumped by the SSH connection's runtime):

* A first connection reads the greeting and the security types and hangs
  up: a Mac (type 30, behind Apple's `RFB 003.889`) is asked for its
  account and password, any other server for its VNC password only if it
  wants one. The connection that signs in then has nothing to wait for but
  the server, and is bounded by the timeout throughout.
* The session asks for incremental updates on a 25 ms clock -- vnc-rs asks
  only for the first -- and copies each rectangle (Raw, CopyRect, ZRLE,
  TRLE, Tight with its JPEG decoded by zune-jpeg) into the shared
  `Framebuffer`, as the RDP session does.
* Keys go as keysyms, as a LynxRDP session's do. A server that says it
  resizes (ExtendedDesktopSize) follows the window; one that does not, such
  as a Mac, keeps its size, and the window shows it pixel for pixel or,
  when it is bigger, shrunk to fit (`View` and `blit_rect_shrunk` in
  `app.rs`: the one place the client resamples). Connecting waits for the
  first picture, briefly, so which it is is known before the window opens.

`crates/vnc-testserver` is LynxRDP's own RFB server, since no open one
serves a Mac's sign-in: the three sign-ins, Raw, ZRLE and Tight's JPEG, a
rich cursor, and fixed or resizable. A test fixture, never shipped.

## Terminals

A terminal connection is a program on the host -- the account's shell, or
`rterm attach NAME` -- on a session channel of the built-in SSH connection
with a pseudo-terminal (`Session::open_pty` in `crates/ssh/src/pty.rs`).
A pump task on the connection's runtime turns the channel into
`PtyEvent`s -- output, the exit status, and whether the host closed the
channel (`Closed`) or the connection went with it open (`Lost`) -- and
takes writes and window-size changes the other way.

On the desktop the terminal is another `Remote` (`crates/core/src/
terminal.rs`), so it is shown by the same session window as a desktop, with
its fullscreen, bar, resizing and reconnecting:

* `crates/term` (`lynxrdp-term`) is the terminal: alacritty_terminal's
  emulator fed the output, and a renderer that draws its grid into a
  `Framebuffer` -- glyphs from Hack, egui's monospace font, and for what
  Hack lacks the system's own fonts, rasterised by ab_glyph and cached --
  redrawing only the rows the emulator reports changed, and the ones the
  cursor left. Keys become xterm's sequences for the modes the program set;
  the mouse is reported if the program asked, and otherwise selects.
* A reader thread feeds the output in, answers what the emulator is asked
  on the channel, and tells the window a frame is ready, coalesced as Remote
  Desktop's are. OSC 52 copies arrive as `ClientEvent::Clipboard`; the
  window's clipboard text, which it already sends a desktop, is what a paste
  types.
* The text is drawn at the display's pixels: the window magnifies by 1, and
  the display's scale sets the font size, keeping the grid when it changes.
  A window resize becomes a grid size and a window-change request.
* A program that ends -- the shell exits, or rterm is detached from --
  ends the session with a reason the window does not reconnect after
  (`terminal::program_ended`); a lost connection is redialled as any other
  is, and for rterm that attaches to the same session, chosen once.

`crates/rterm` (`lynxrdp-rterm`) is rterm-connect's host side: `rterm ls
--json`, or the table of an rterm that has no `--json`, read over an exec
channel; the paths an MSI install uses on a Windows host; and the quoted
attach command. Which session is asked with `Prompter::choose`, a list in
the same helper window or broker that asks SSH's questions.

## Mobile apps

The iOS app (and the Android one to come) is a view over `crates/mobile`, a
Rust core exported with UniFFI: the same protocol client and SSH client the
desktop uses, wrapped in a `RemoteDesktop` object, with the app supplying
two traits -- `Questions`, which puts SSH's prompts to the user, and
`SessionEvents`, which hears frames, size changes, the cursor, the clipboard
and the end of the session.

* **Threads.** `RemoteDesktop::connect` blocks, prompts included, and is
  called off the app's main thread. Afterwards one thread of the core's own
  delivers every event, never while holding the session's lock, so a handler
  may call straight back in. Input may come from any thread.
* **Pixels** stay in Rust. A `frame` event names the changed rectangle, and
  the app copies just that out with `pixels`, as BGRX bytes -- the
  framebuffer's `0x00RRGGBB` words in little-endian order, which is exactly
  Metal's `bgra8Unorm`, so the copy is all the work the app does on them.
* **Keys.** A typed character goes as its keysym, whatever layout produced
  it; a key with no character goes by its USB HID usage through the core's
  table, shared with Android.
* **SSH.** No `~/.ssh`, no agent, no `~/.ssh/config`: the app keeps its own
  known_hosts file in its container, and its private key in the platform
  keystore, handed to the core in memory for each connection. The app asks
  only for what it can show -- the local cursor, the text clipboard and
  resizing -- so the server never offers it files, images or drops.
* **Terminals** are an `SshTerminal` (`crates/mobile/src/terminal.rs`): the
  SSH connection, the host's rterm sessions, and a program on a terminal
  whose bytes go both ways through `TerminalEvents`. The emulator is the
  app's own -- SwiftTerm on iOS -- since a terminal view is what each
  platform does best; what the core keeps is everything else, the same as
  the desktop's, down to how an end is worded and whether it is final
  (rterm's last line is read from the output's tail).

## Monitoring reports

`crates/server/src/reporting/mod.rs` is optional and off by default. When it is
on, the daemon sends one JSON datagram per interval to a monitoring server.

It runs on its own thread rather than in the accept loop, for one reason:
resolving a name can block for seconds and the accept loop cannot afford to
wait. The thread reads the live session count through an `AtomicUsize`, so it
never contends with connection handling.

The source address in the report is not guessed. The thread connects a UDP
socket to the destination and asks the kernel what local address it chose,
which is the address the monitoring server will actually see -- correct on a
multi-homed host, where picking the "first" interface would not be.

UDP is deliberate: a monitoring server that is down, slow or absent must cost
the daemon nothing, and a lost report costs one interval of staleness.

`reporting/seal.rs` wraps each datagram in ChaCha20-Poly1305 under a key
derived from baked-in constants, mirrored by the viewer's `crypto.py`. The
two are pinned to each other by a known-answer test on the derived key on
both sides, plus a datagram captured from a real server that the Python tests
must be able to open -- drift between the implementations fails a test rather
than silencing every deployed viewer at once. The format carries a magic and
a version byte, authenticated as associated data, so a later change to the
scheme need not be a flag day.

## Testing strategy

* Pure logic (codec, framing, key mapping, `/proc/net/tcp` parsing, access
  policy, config) has unit and property tests.
* `crates/server/tests/e2e.rs` starts real `lynxrdp-session` processes on
  Xvfb and drives them with the headless client: first frame, incremental
  updates, keyboard (verified with an in-process X11 window that receives
  the events), pointer (`xdotool`), resize (RandR), clipboard text, images
  and file copies (`xclip`), file upload and download including refusal of
  a path-traversing destination, targeted drops onto the application under
  the pointer and onto the bare desktop, reconnection, lifecycle.
* `crates/server/tests/daemon.rs` runs `lynxrdpd --allow-non-root` and
  checks identification, handoff, session reuse and policy rejections.
* `crates/server/tests/tunnel_e2e.rs` stands up a throwaway `sshd` and
  connects through it with the built-in SSH client, to a real session. It is
  the only test that exercises the transport the product actually ships
  over end to end; `crates/ssh/tests` cover the SSH client itself, against
  russh's own server in-process (every policy case) and a private OpenSSH
  sshd (key types, forwards, exec, ProxyCommand).
* `crates/rdp/tests/e2e.rs` runs the RDP client against
  `crates/rdp-testserver` over real TCP, TLS and NLA: certificate trust,
  pinning and refusal, a refused password, the picture's colours through each
  platform's H.264 decoder and without the graphics pipeline, keys, text,
  pointer and wheel, clipboard text both ways, and AAC sound.
  `crates/rdp/tests/windows.rs` runs in CI's `windows-rdp` job against the
  runner's own Remote Desktop: NLA sign-in, a drawn desktop, an active
  `rdp-tcp` session, and a resize.
* `crates/vnc/tests/e2e.rs` runs the VNC client against
  `crates/vnc-testserver`: a Mac's sign-in, VNC passwords and none, refused
  passwords, each encoding, keys, pointer and wheel, clipboard both ways,
  the cursor and resizing; `ssh.rs` runs a session through a private sshd,
  `xvnc.rs` against TigerVNC's Xvnc in CI, and `mac.rs` -- in CI's
  `mac-vnc` job, if the runner allows Screen Sharing, or by hand -- against
  a real Mac's.
* `crates/rterm/tests/e2e.rs` runs a shell and the real `rterm` over a
  private sshd -- a terminal's size and resizing, the exit status, a host
  without rterm, and listing, attaching, detaching and attaching again --
  with `RTERM_SOCKET_DIR` pointed at a directory of the test's own, so the
  sessions of whoever runs it are never listed or touched.
  `crates/core/tests/terminal_remote.rs` drives the same through `Remote`,
  as the window does: keys to the screen, a resize, the reason a session
  ended, and reattaching on redial without asking again.
* CI builds the client on Windows, macOS (Apple Silicon) and Linux
  (x86_64, aarch64), builds the `.deb`/`.rpm`, installs the `.deb` and
  checks the service starts.
* The Windows and macOS clipboard file backends are the one part CI cannot
  exercise fully: they are built and their unit tests run on their own
  runners -- the CF_HDROP block builder is pure and tested there -- but
  pasting into a real Explorer or Finder is a manual check, and
  `clippy -D warnings` runs only on Linux, so it never sees either of them.

### Session controls

The session presents graphical controls without requiring a GPU context. The
connection bar uses vector icons and proportional fonts. Transfer details and
connection notices use the same egui widgets and theme as the launcher, with
`egui-winit` handling text editing, selection, clipboard shortcuts, and IME input.
`gui_paint` composites egui's antialiased meshes into the softbuffer presentation
buffer; it never writes into the decoded remote framebuffer. Widget bounds,
including shadows and antialiasing, enter the damage history before the remote
pixels are restored, so closing or moving a panel leaves no stale pixels.

Local controls capture only their own pointer gestures and keyboard focus.
Clicking the remote desktop returns keyboard focus to it; a remote drag retains
its release even when crossing local controls. A file dropped on the window goes
to the remote application under the pointer, or to the session's desktop folder
when it lands on the bare desktop; a target that accepts neither is told so
("that location does not accept copied files") rather than being sent the file
anyway or silently swallowing it. A dismissible notification replaces the former
full-window transfer menu, and the optional details window includes progress,
cancellation, download fields, and recent activity. Failed transfers remain
visible in recent activity when later files in a batch finish successfully.
