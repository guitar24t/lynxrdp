# LynxRDP

A small, fast, security-first remote desktop system for Linux servers with
clients for Windows, macOS and Linux.

LynxRDP gives every user their own headless desktop session on the server,
like `xrdp`/FreeRDP do, but with a much smaller and more predictable code
base and one non-negotiable rule: **the server only ever listens on
loopback**. Clients reach it through an SSH port forward, so the only thing
exposed to the network is `sshd`, and the only credentials that exist are
your SSH credentials.

```
 workstation                                  server (Linux)
 ┌──────────────┐   SSH, forwarding to 3390      ┌─────────────────────────┐
 │ lynxrdp  ────┼──────── encrypted ────────────▶│ sshd ─▶ 127.0.0.1:3390   │
 │ (client GUI) │                                │          │ lynxrdpd      │
 └──────────────┘                                │          ▼ (who is it?)  │
                                                 │   lynxrdp-session (user)│
                                                 │   Xvfb + your desktop   │
                                                 └─────────────────────────┘
```

## Features

* **No passwords in the protocol.** The daemon identifies the local user who
  owns the socket that connected to it (the sshd process that carries the
  port forward runs as that user) and starts or resumes *that* user's session.
* **Persistent sessions.** Disconnect and reconnect from anywhere; your
  desktop keeps running. Sessions also survive daemon restarts and package
  upgrades.
* **Low latency by design.** Damage tracking, shared-memory capture, tile
  diffing, local cursor rendering, ack-based flow control that never lets
  stale frames queue up, `TCP_NODELAY` everywhere.
* **A codec built for text, not video.** Lossless, so glyph edges stay
  sharp and the client's screen is bit-identical to the server's. Scrolling
  is sent as a copy rectangle rather than re-encoded (measured 40x smaller
  for line-by-line scrolling), tiles of flat colour become a palette with
  1–8 bit indices, and payloads are compressed with whichever of LZ4 or
  Zstd is smaller. An idle screen costs zero bytes.
* **Dynamic resolution.** Resize the window and the remote screen follows;
  no scaling, no blurry text. Automatic-resize windows start within the local display
  and keep control when the remote desktop changes resolution during startup.
  `--no-dynamic-resize` preserves fixed-resolution behavior.
* **Clipboard sync** in both directions: text, images (as lossless PNG,
  fetched only when the other side asks, so copying an image you never
  paste costs nothing), and files copied in the session — those paste into
  Explorer, Finder and Linux file managers alike.
* **File transfer.** Drop files or folders on the window to upload them,
  or use `lynxrdp send host ./file` and `lynxrdp get host ~/file`. Both
  reuse the same SSH tunnel; transfers are chunked and windowed so a large
  file never stalls the interactive screen stream.
* **A desktop application, not just a command.** The client opens a
  connection manager with saved connections, and installs like any other
  program: a Start Menu entry on Windows, `LynxRDP.app` on macOS, an
  applications-menu entry on Linux. Every command line option is still there.
* **Pure Rust, tiny dependency surface.** Building needs a C compiler —
  zstd and the updater's TLS each compile a little vendored C of their own —
  but no system development package: x11rb speaks X11 over a socket rather
  than through Xlib, and rustls carries its own CA roots. At runtime the
  server wants an X server (Xvfb) and finds `libpam` by `dlopen`, so the same
  binary works on a host that has no PAM at all.
* **Runs without root too.** `lynxrdp-session --listen 127.0.0.1:3390` serves
  your own session with the same security property, no daemon needed.
* **Optional fleet view.** Servers can report their hostname and address to a
  monitoring server on an interval, and `tools/lynxrdp-monitor` shows who is
  up and copies an address to the clipboard. Off by default, outbound only.

Supported server distributions: RHEL 9 (and derivatives), Ubuntu 24.04 and
26.04, and in practice any Linux with systemd, Xvfb and PAM.

## Installing the server

On a Debian- or RHEL-family host with a desktop environment installed, one
command sets up the signed package repository, installs the server through
the package manager, enables the service and checks that it is running:

```sh
curl -fsSL https://guitar24t.github.io/lynxrdp/install.sh | sudo sh
```

It checks everything it can refuse on before changing anything. In particular
it stops, untouched, on a host with no desktop environment and prints the
command that installs one: the package brings Xvfb but no desktop, and without
one every user would get a bare xterm. `--no-desktop-check` skips that for
hosts whose users start their own session from `~/.lynxrdp/session`.

To do it by hand instead, download the `.deb` or `.rpm` for your architecture
from the releases page, or build it yourself (see below).

```sh
# Debian / Ubuntu
sudo apt install ./lynxrdp-server_*_amd64.deb
# RHEL / Fedora
sudo dnf install ./lynxrdp-server-*.x86_64.rpm
```

The package installs `lynxrdpd`, `lynxrdp-session`, a systemd unit (enabled
and started), `/etc/lynxrdp/lynxrdp.toml`, `/etc/lynxrdp/startwm.sh`, a PAM
service file `/etc/pam.d/lynxrdp` and a logrotate snippet
`/etc/logrotate.d/lynxrdp` (see [Session logs](#session-logs)).

Upgrading the package restarts the daemon and leaves running desktops as they
are. Removing it ends them, since nothing could reach them again afterwards.
`apt remove` keeps `/etc/pam.d/lynxrdp` and the session logs and `apt purge`
deletes them; `dnf remove` removes the PAM file if you never edited it,
otherwise keeps it as `lynxrdp.rpmsave`, and leaves the logs.

### Keeping the server up to date

The package you installed also set up a package repository, served from
<https://guitar24t.github.io/lynxrdp/> and signed with the key it installed
alongside, so from then on the package manager updates the server the way it
updates everything else:

```sh
# Debian / Ubuntu
sudo apt update && sudo apt install lynxrdp-server
# RHEL / Fedora
sudo dnf upgrade lynxrdp-server
```

Release candidates are versioned `0.1.0~rc.N` and the final release `0.1.0`;
both package managers rank the tilde below the bare version, so a candidate
never shadows a release. To skip the download and start from the repository:

```sh
# Debian / Ubuntu
curl -fsSL https://guitar24t.github.io/lynxrdp/lynxrdp-packages.asc \
  | sudo gpg --dearmor -o /usr/share/keyrings/lynxrdp-archive-keyring.gpg
sudo curl -fsSL -o /etc/apt/sources.list.d/lynxrdp.sources \
  "https://guitar24t.github.io/lynxrdp/lynxrdp-$(dpkg --print-architecture).sources"
sudo apt update && sudo apt install lynxrdp-server
# RHEL / Fedora (curl rather than config-manager: dnf5 on Fedora 41 and
# later dropped --add-repo, and a plain file works on every version)
sudo curl -fsSL -o /etc/yum.repos.d/lynxrdp.repo \
  https://guitar24t.github.io/lynxrdp/lynxrdp.repo
sudo dnf install lynxrdp-server
```

The signing key's fingerprint is `26F8 5CC7 2E5F FF1C 64C7 8973 9B33 01E9
6C9B CF7F`; see [SECURITY.md](SECURITY.md#package-repositories) for what the
signatures do and do not prove.

A server installed from v0.1.0-rc.25 or earlier carries the package version
`0.1.0-1`, from before versions came from the tag, and the package manager
ranks that above every `0.1.0~rc.N`. Moving such a server onto the
repository is a one-time manual step, after which updates flow normally:

```sh
# Debian / Ubuntu
sudo apt install --allow-downgrades ./lynxrdp-server_*_amd64.deb
# RHEL / Fedora
sudo dnf downgrade ./lynxrdp-server-*.x86_64.rpm
```

(The downloaded file is named `lynxrdp-server_0.1.0.rc.26-1_amd64.deb` with a
dot where the version has a tilde: GitHub rewrites release asset names. The
package inside carries the tilde.)

Both server packages also install
`/usr/share/polkit-1/rules.d/02-lynxrdp-colord.rules` to suppress the
"Authentication is required to create a color managed device" prompt when a
desktop starts. The rule silently denies color-management operations in all
non-local sessions on the server, including sessions from other remote desktop
software. Local-console policy is unchanged. The virtual Xvfb display does not
need physical-monitor calibration.

Polkit loads the rule automatically on installation or upgrade, with no reboot.
It has no effect if polkit is absent and is removed when the server package is
removed. Administrators who need remote color management can override it with an
earlier rule in `/etc/polkit-1/rules.d/`.

You need a desktop environment on the server. XFCE is a good, light choice:

```sh
sudo apt install xfce4 xfce4-session dbus-x11        # Ubuntu
sudo dnf groupinstall "Xfce"                         # RHEL 9 (EPEL)
```

`startwm.sh` picks the first desktop it finds (XFCE, KDE Plasma, MATE,
Cinnamon, GNOME, LXQt, ...). Users can override it with `~/.lynxrdp/session`
or `~/.xsession`.
When GNOME is selected and Ubuntu's session is installed, the launcher uses
Ubuntu's session identity and shell mode so its wallpaper and theme defaults
apply. Generic GNOME installations, including RHEL 9, keep the generic session.
User session overrides and saved desktop settings are not rewritten.

Check the daemon:

```sh
systemctl status lynxrdpd
sudo lynxrdpd --check          # validates /etc/lynxrdp/lynxrdp.toml
sudo lynxrdpd --dump-config    # prints the effective configuration
```

`--check` reads the values, not the world they name: it will pass a
configuration whose `startwm`, `session_binary` or `xserver` does not exist on
this host, and the first sign of that is a session that will not start. If you
have pointed any of those somewhere unusual, check them yourself.

## Installing the client

The client is a desktop application. Every platform has an installer on the
releases page:

| Platform | Download | Installs |
| --- | --- | --- |
| Windows 10/11 (x86_64) | `lynxrdp-<version>-windows-x86_64-setup.exe` | Program Files, Start Menu, optional desktop shortcut |
| macOS (Apple Silicon) | `lynxrdp-<version>-macos-aarch64.dmg` | drag `LynxRDP.app` to Applications |
| Debian / Ubuntu | `lynxrdp-client_<version>_<arch>.deb` | `/usr/bin/lynxrdp` plus an applications-menu entry |
| RHEL / Fedora | `lynxrdp-client-<version>.<arch>.rpm` | the same |

Plain archives are published too, for anyone who wants only the binary. The
macOS archive contains `LynxRDP.app`, with a `lynxrdp` symlink beside it for
command line use.

Intel Macs have no prebuilt download; `cargo build --release -p lynxrdp-client`
still targets them.

### The installers are not signed

There is no Apple Developer certificate and no Windows code-signing
certificate behind this project, so both systems will object the first time:

* **Windows** shows *"Windows protected your PC"*. Click **More info**, then
  **Run anyway**. The UAC prompt afterwards says *Unknown publisher*, which
  is the same fact stated twice.
* **macOS** refuses the first launch outright. Right-click (or Control-click)
  `LynxRDP.app` and choose **Open**, then **Open** again in the dialog. That
  registers your consent; ordinary double-clicks work from then on. Under
  macOS 15 the button may instead be under *System Settings → Privacy &
  Security → Open Anyway*.

Every release also publishes `SHA256SUMS`, which is the check that actually
tells you the download is intact.

The macOS application has an **ad-hoc bundle signature**, verified during
packaging for both the archive and disk image. It seals the executable,
Info.plist and resources so macOS can identify the application responsible
for SSH connections; it does **not** authenticate the publisher or provide
Developer ID signing or notarisation. The Gatekeeper instructions above
still apply. When prompted for **Local Network** access, allow LynxRDP to
connect to servers on your LAN. You can review that permission in System
Settings → Privacy & Security → Local Network.

Apple recommends an Apple-issued signing identity for reliable Local Network
permission tracking across updates; ad-hoc signing is not a substitute for
that. See [Apple's Local Network privacy notes](https://developer.apple.com/documentation/technotes/tn3179-understanding-local-network-privacy).

### Keeping the client up to date

The connection manager can update itself. Once a day it asks
`api.github.com` for this project's release list, and if there is a newer one
it says so above the list of connections. Nothing is downloaded until you
choose **Install**.

What that costs in privacy is one HTTPS request carrying your address and a
user agent naming the release you are on — `lynxrdp/v0.1.0-rc.5 (+…)`. No
identifier, nothing about your saved connections, and no request at all if
you turn it off: **Help → Check Automatically**. The manual **Help → Check
for Updates…** still works with it off.

`SHA256SUMS` from the same release is checked before anything is unpacked,
and a download that does not match is thrown away. That catches a truncated
or corrupted file. It is not a signature: it arrives from the same place over
the same connection, so what you are trusting is GitHub and your TLS
connection to it, exactly as if you had downloaded the file yourself.

What happens then depends on how the client was installed:

| Installed as | Update |
| --- | --- |
| Archive, or Windows installer in a folder you can write | Replaced in place. Restart to use it. |
| Windows installer in `Program Files` | Downloads `setup.exe` and runs it — Windows asks for administrator. After installation, reopen LynxRDP normally from Start. |
| macOS `LynxRDP.app` | The whole bundle is replaced. Because your machine did the download rather than a browser, Gatekeeper does not re-quarantine it and you are not asked to allow it a second time. |
| `.deb` / `.rpm` | **Not** replaced. The package manager owns those files, so the window says so and points you at `apt` or `dnf`. |

Run LynxRDP normally, including when checking for or downloading updates.
On Windows, only installing into a protected folder requests administrator
permission. Cancelling that prompt leaves the client open. After installation,
open LynxRDP from Start so sessions can accept file drops from Explorer.

Release candidates are offered to anyone already running one, and only to
them; **Help → Include Prereleases** overrides that either way. A client
built from source rather than downloaded never replaces itself, and does not
check on its own.

One thing worth knowing before updating a client on its own: a client can
speak to an older server, but only back to its own protocol floor. If the
server is older than that, the session is refused with a message naming both
versions, and the server needs updating too.

### No SSH client is needed

The client has its own SSH implementation built in, so nothing else has to
be installed for it to connect: not `ssh.exe` on Windows, not
`openssh-client` on Linux. On Linux it does need `libxkbcommon-x11` and
Mesa's `libGL`/`libEGL`, which the connection manager draws with (the
`.deb`/`.rpm` client packages declare them).

## Connecting

### From the connection manager

Open LynxRDP from the Start Menu, Applications or your desktop's menu — or
run `lynxrdp` with no arguments — and you get the connection manager: a list
of saved connections with **Connect**, **New**, **Edit** and **Delete**.
Double-clicking a connection opens it.

A saved connection holds the host, user, SSH port, identity file, extra
SSH options, the LynxRDP port on the server's loopback interface, screen
size, magnification, and the fullscreen, dynamic-resize and clipboard
switches. **It never holds a password or a passphrase**: the SSH client asks
for whatever it needs each time it connects, and nothing is worth a second,
weaker copy of your SSH credentials on disk.

They live in one editable TOML file:

| Platform | Path |
| --- | --- |
| Linux | `~/.config/lynxrdp/connections.toml` (or `$XDG_CONFIG_HOME`) |
| macOS | `~/Library/Application Support/LynxRDP/connections.toml` |
| Windows | `%APPDATA%\LynxRDP\connections.toml` |

On Windows and Linux each session opens as its own process, so several can
run at once and one crashing cannot take the manager with it; on macOS the
manager and its session windows are one application instead. Either way,
closing the manager leaves running sessions alone.

### From the command line

```sh
lynxrdp user@server.example.org
```

That is all. The client makes an SSH connection of its own, opens a
forwarded channel to `127.0.0.1:3390` on the server over it, and opens a
window. It reads what a shell login would: your keys in `~/.ssh` (asking for
a passphrase only for the key the server accepts), your agent (`ssh-agent`,
or on Windows the OpenSSH agent or Pageant), `~/.ssh/config` aliases and its
`Include`s, `~/.ssh/known_hosts`, jump hosts and multi-factor prompts.

Host keys are checked as OpenSSH checks them, and more strictly in one
respect. A host seen for the first time shows its fingerprint and is
recorded in `~/.ssh/known_hosts` only if you accept it. A host whose key no
longer matches is refused outright, with both fingerprints, and never turned
into a question; if the key really did change, remove the old entry with
`ssh-keygen -R host` and connect again.

What the built-in client does not do: Kerberos/GSSAPI logins, PKCS#11
smartcards, FIDO security keys kept as key files (they work through an
agent), host certificates, and `Match` blocks in `~/.ssh/config`. If you
need one of those for a host, connect with `--connect` through a tunnel
you start yourself with OpenSSH (`ssh -N -L 3390:127.0.0.1:3390 host`).

On Windows the client is a GUI application, so opening it from Explorer never
flashes up a console. Typed at a prompt it still prints normally — it
reattaches to the terminal it was started from — but `cmd.exe` returns to the
prompt without waiting for it to finish, which is inherent to a windowed
program rather than something the client chooses.

Useful options:

```
lynxrdp -p 2222 user@host           # SSH port
lynxrdp -i ~/.ssh/work user@host    # identity file
lynxrdp -o ProxyJump=bastion host   # an SSH option (repeatable; the
                                    # manager's SSH options field takes them
                                    # one per line, without the -o)
lynxrdp --size 2560x1440 host       # initial remote screen size
lynxrdp --scale 2 host              # magnify by a whole factor, 1 to 4
lynxrdp -f host                     # fullscreen (toggle: Ctrl+Alt+Enter)
lynxrdp --remote-socket /run/lynxrdp/lynxrdp.sock host   # if the server
                                    # is configured with listen.unix_socket
lynxrdp --connect 127.0.0.1:3390    # use a tunnel you started yourself
```

The SSH options the client understands are `User`, `Port`, `HostName`,
`IdentityFile`, `IdentitiesOnly`, `ProxyJump`, `ProxyCommand`,
`UserKnownHostsFile`, `StrictHostKeyChecking` (`yes`, `ask` or
`accept-new`; never `no`), `HostKeyAlias`, `ConnectTimeout`,
`ServerAliveInterval`, `ServerAliveCountMax` and `Compression`. Any other
option given here or in a saved connection is refused by name rather than
quietly ignored; in `~/.ssh/config`, which other programs share, other
options are left for them.

Closing the window disconnects but leaves the session running. Reconnect
later to pick up where you left off. Connecting again from another device
takes the session over.

### Windows computers (Remote Desktop)

The same client connects to a Windows computer's own Remote Desktop, with no
LynxRDP server: in the connection manager choose **Windows Remote Desktop**
as the connection's kind, or on the command line:

```sh
lynxrdp --rdp me@outlook.com@my-pc        # port 3389 unless given
lynxrdp --rdp my-pc --user 'CORP\rob' --remember-password
```

Turn on Remote Desktop on the computer (Settings > System > Remote Desktop,
on Windows Pro, Enterprise or Server) and reach it over your network, a VPN
or similar. Sign in with the account as Windows has it: a local account's
name, `DOMAIN\user`, or a Microsoft account's e-mail address and its
password (not the PIN). The session follows the window's size, at the display's own
resolution with Windows scaling it, so text is sharp on a high-density
screen. Video plays over Windows' graphics pipeline as H.264, decoded by the
platform (VideoToolbox, Media Foundation, or OpenH264 on Linux); the
computer's sound plays here, and clipboard text is shared both ways.
**Ctrl+Alt+Del** goes to the computer with the same accelerator as for a
LynxRDP session.

The first connection shows the computer's certificate and asks whether to
trust it -- compare its thumbprint with the one in Certificates (Local
Computer) > Remote Desktop on the computer. A different certificate later is
refused; if Windows renewed it, use **Forget this computer's certificate** in
the connection's settings. The password is asked for each time unless the
connection is set to remember it, which keeps it in the system keychain. See
[SECURITY.md](SECURITY.md).

### Macs and other VNC servers

The client connects to a Mac's Screen Sharing and to any VNC server: choose
**VNC (Mac or other)** as the connection's kind, or on the command line:

```sh
lynxrdp --vnc rob@my-mac.local          # a Mac: its account and password
lynxrdp --vnc pi.local::5901            # any VNC server: its VNC password
lynxrdp --vnc rob@my-mac.local --through-ssh   # encrypted, over SSH
```

On a Mac, turn on **Screen Sharing** in Settings > General > Sharing and
sign in with your account's name and password, as Apple's own Screen
Sharing app does; the client sees the Mac and asks for both. Any other
server asks only for its VNC password, if it has one. The port is 5900
unless given (`host::port`, or `host:N` for display N).

VNC is not encrypted. On a network you do not trust, use **Through SSH**:
the connection then goes through SSH to the computer -- a Mac needs
**Remote Login** on too -- with its host key checked, and on to its VNC
port. See [SECURITY.md](SECURITY.md).

A Mac's screen is shown at its own resolution, pixel for pixel, and shrunk
to fit when it is bigger than the window; it does not change size with the
window. A server that can resize -- TigerVNC and other Linux servers --
follows the window instead. Clipboard text is shared both ways (plain ASCII
to the server), and **Ctrl+Alt+Del** goes as its three keys.

### Terminals over SSH, and rterm sessions

A connection can be a terminal instead of a desktop: choose **SSH terminal**
as its kind, or on the command line:

```sh
lynxrdp --terminal rob@build-box               # its login shell
lynxrdp --terminal rob@build-box --rterm       # pick an rterm session
lynxrdp --terminal rob@build-box --rterm --session main   # attach to "main"
```

It is the same SSH connection a LynxRDP desktop makes -- the same keys,
`~/.ssh/config`, host key checks and questions -- and nothing has to be
installed on the host. The terminal is drawn in a LynxRDP window, which
follows the window's size; colours, the mouse in programs that use it, and
scrollback (the wheel, or Shift with Page Up and Down) all work as in any
terminal.

With **Use rterm sessions** (`--rterm`), connecting lists the host's
[Rob Terminal](https://github.com/guitar24t/rterm) sessions to attach to, or
starts a new one. An rterm session keeps running when the window closes or
the network drops: reconnecting attaches to it again, as it was.
**Ctrl+\\** detaches and leaves it running. A host without rterm says so,
and offers a plain shell instead.

| | macOS | Windows and Linux |
| --- | --- | --- |
| Copy the selection | Cmd+C | Ctrl+Shift+C |
| Paste | Cmd+V | Ctrl+Shift+V |
| Larger, smaller, usual text | Cmd+=, Cmd+-, Cmd+0 | Ctrl+Shift+=, -, 0 |

Drag to select; a program that uses the mouse gets it, and Shift-drag selects
anyway. A program on the host can copy to this computer's clipboard (OSC 52,
as rterm, tmux and vim do) unless the connection's **Share the clipboard**
is off. Copying files to a terminal is not supported yet.

The iPhone and iPad app has terminals too: choose **Terminal** as the
connection's kind. Its keyboard bar has Esc, Ctrl, Tab and the arrows;
pinch to change the text size. An rterm session is attached to again when
the app comes back from the background.

## Managing running desktops

Select a saved connection and choose **Connection > Running Desktops**.
The list shows the SSH user's existing sessions without creating a desktop or
taking over an active connection. **Reconnect** opens that desktop;
**Terminate** asks before closing its applications. Unsaved work may be lost.
Refresh the list after a termination request.

```sh
lynxrdp sessions user@host
# Use the PID and start token printed by the list:
lynxrdp terminate user@host 1234 --started 987654 --yes
```

These commands run `lynxrdp-session` over SSH and need the updated server
installed on the remote host's PATH. They only manage processes owned by the
SSH user. The start token prevents a stale list from terminating a reused PID.
For a directly served session, Reconnect uses its reported listening port.

## Transfer controls

Drop files or folders onto the intended remote folder or desktop to copy them there.
Clipboard text, images, and file copies synchronize automatically when enabled.
A compact progress bar appears while files copy and disappears afterward.
Successful copies are silent; error messages disappear automatically after four seconds.
The detailed transfer window opens only when you choose **Transfers**.
You can keep typing, clicking, and dragging in the remote desktop while files copy.

Copy files in Explorer, Finder, or an X11 Linux file manager and paste into the
remote folder or desktop, or copy in the session and paste locally. Both directions
share only names and sizes when you copy. File contents transfer when the destination
reads the file for Paste; repeated pastes reuse the fetched contents. Copying opens
no transfer window or readiness notification. Keep the session connected until the
paste finishes. A newer clipboard copy replaces the previous offer.

Windows uses native virtual-file clipboard streams. macOS uses its built-in WebDAV
filesystem with a private, read-only loopback mount; no extra filesystem extension
or administrator prompt is needed. Linux uses FUSE 3 (`/dev/fuse` and `fusermount3`),
included in client and server package dependencies. Missing native support reports
an error, without falling back to transferring files on Copy. Linux file clipboard
integration requires X11 or XWayland. Both endpoints must run a version with deferred
clipboard support; older servers can still fetch offers immediately.

File clipboard operations copy originals; they do not move or delete them.
Folder clipboard copies are not supported yet: drag folders into the session
to copy them. Unreadable files and unsupported selections show a brief error.


Choose **Transfers** on the connection bar for a movable,
non-modal graphical window with per-file progress bars and **Cancel** buttons.
**Cancel all** also clears files waiting to upload. Closing this window does not
stop transfers. Under **Download a remote file**, enter the remote path and local
destination using normal text fields, then click **Download**. Standard text
selection, editing, clipboard shortcuts, and Tab navigation work in these fields.
Click the remote desktop to return keyboard focus to it.

Files are received into temporary files beside their destinations and published
only after complete receipt. With an updated client and server, drop files onto
a remote file manager folder, folder icon, or desktop to copy them there. The
receiving application chooses the destination and handles name conflicts using
its normal graphical controls. Unsupported targets show a notification; files
are never silently redirected to Downloads. Keep the destination open while the
files transfer. Older servers require an update for targeted drops.
On GNOME desktops without an icon handler, dropping on the background copies to
the configured Desktop folder. Existing names receive a numbered suffix. Panels
and unrelated application windows are excluded. Nautilus and other GTK file
managers may inspect the file list before accepting the drop; LynxRDP waits for
that negotiation. On affected Nautilus versions, an accessibility-assisted retry
avoids the non-droppable empty-folder illustration while remaining inside the
same empty file pane. It never redirects drops from the sidebar or toolbar.

Manual downloads can explicitly **Replace an existing destination file**. The CLI's `--overwrite` option remains available for
uploads and downloads. Cancellation or failure preserves existing files; a file
already published before cancellation cannot be rolled back.

The connection bar uses antialiased text, vector icons, and rounded buttons.
Narrow windows retain icon buttons for every action. Connection loss and reconnect
prompts use graphical dialogs with a **Reconnect now** button.
Logging out of the remote desktop automatically closes its viewer window.
Temporary connection failures keep the viewer open so it can reconnect.

On macOS, the connection manager, session viewers, and SSH prompts belong to one
application with one Dock icon. **Cmd+W** closes the current window and
**Cmd+Q** quits the application. Closing the manager while viewers are open
keeps those viewers running; the Dock icon, Mission Control, or Cmd+Tab bring it
back, and a fullscreen session sits on its own Space you can swipe away from.
Reaching the screen's top edge also reveals the connection bar below macOS's
title bar, without needing a second hover inside the remote desktop.
Quitting disconnects viewers without logging out of the remote desktops. The
manager shows live connecting and session counts.

```sh
lynxrdp send user@host report.pdf
lynxrdp send user@host report.pdf --overwrite
lynxrdp get user@host /home/user/report.pdf ./report.pdf --overwrite
```

Command-line transfers print progress and support Ctrl+C to cancel. Updated
clients refuse uploads without overwrite consent to older servers that cannot
guarantee safe file delivery; update the server to enable atomic uploads.
Explicit `--overwrite` permits the older server's existing upload behavior.
Downloads are staged atomically by the updated client regardless of server version.

### A file drop shows a prohibited cursor on Windows

Close all LynxRDP session windows and the launcher, then reopen the client normally
from Start or its installation folder. Do not use **Run as administrator**.
Versions through v0.1.0-rc.8 offer **Open LynxRDP** at the end of installation;
that launches the client with the installer's administrator privileges, which
can block file drops from a normal Explorer window. Restarting from Start avoids
that inherited elevation. New installers finish without starting the client.

Drag local files or folders from Explorer into the remote session to upload them.
Dragging a remote file out of the session is not currently supported; copy it in
the remote file manager and paste it locally, or use **Transfers** to download it.

## Running without the daemon ("user mode")

If you cannot or do not want to install a system service, run your own
session process on the server:

```sh
lynxrdp-session --listen 127.0.0.1:3390 --startwm /etc/lynxrdp/startwm.sh
```

It refuses connections from sockets not owned by your uid, which is the same
guarantee the daemon provides, so `lynxrdp you@server` works unchanged. The
one switch that gives that up is `--insecure-skip-peer-check`, which accepts
any local uid and exists for tests.

## Configuration

`/etc/lynxrdp/lynxrdp.toml` is documented inline. Highlights:

| Key | Default | Meaning |
| --- | --- | --- |
| `listen.address` | `127.0.0.1` | Must be loopback; anything else is refused at startup. |
| `access.min_uid` | `1000` | System accounts and root cannot open sessions. |
| `access.allow_users`, `allow_groups` | empty | Restrict who may connect. |
| `session.default_width/height` | `1920x1080` | Size when the client does not ask for one. |
| `session.max_width/height` | `4096x2160` | Upper bound (Xvfb virtual screen). |
| `session.max_fps`, `max_in_flight` | `60`, `2` | Latency/smoothness knobs. `max_in_flight` is a floor rather than a ceiling: a session raises its own window towards the round trip it measures, up to 8. |
| `session.idle_timeout_secs` | `0` | Seconds without a connected client before a session is ended. `0`, the default, means never: a desktop nobody comes back to keeps running until the user logs out of it. |

`session.max_in_flight_auto = false` holds that window at exactly the number
configured, for tuning latency rather than smoothness. It takes effect on the
next daemon restart. A session in user mode never reads this file, so there the
same thing is asked for with `lynxrdp-session --no-auto-in-flight`.

### Session logs

Each session writes to `/var/log/lynxrdp/<user>.log`. That file is the session
process's standard output and error, and the desktop inherits it, so it also
collects the warnings of every application the user launches -- which on a
normal desktop is most of what ends up in there.

`/etc/logrotate.d/lynxrdp` keeps that bounded: it rotates a log once it passes
20 MB and keeps five compressed generations, roughly 30 MB per user. Leave it
installed. Without it one talkative application fills `/var`, and a full `/var`
stops the daemon from opening a session log at all, which stops everyone from
logging in -- the log is not optional to the session, so failing to open it
fails the login.

The snippet uses `copytruncate`, and that is not a preference: the session
holds the log open for its whole life and cannot be told to reopen it, so a
rotation that renamed the file would leave every running desktop writing to a
file with no name left. If you point `session.log_dir` somewhere other than
`/var/log/lynxrdp`, edit the snippet to match -- nothing derives the path from
the configuration.

## Building from source

Requirements: Rust 1.100+ (stable). For the Linux end-to-end tests: `Xvfb`,
`xterm`, `xdotool`, `xclip`, `x11-utils`, `x11-xserver-utils`.

```sh
cargo build --release --workspace
cargo test --workspace                 # unit tests + Xvfb end-to-end tests
```

Both of those are Linux commands: `crates/server` is
`#![cfg(target_os = "linux")]` from its crate root down, so elsewhere its
binaries have no `main` and the workspace does not build at all. On Windows
and macOS build and test the client crates alone instead, which is what CI
runs on those runners:

```sh
cargo build --release -p lynxrdp-client
cargo test -p lynxrdp-proto -p lynxrdp-ssh -p lynxrdp-core -p lynxrdp-mobile -p lynxrdp-client -p lynxrdp-filecopy
```

Packages (needs [nfpm](https://nfpm.goreleaser.com/)):

```sh
packaging/package-server.sh amd64      # dist/*.deb, dist/*.rpm
packaging/package-client.sh x86_64-unknown-linux-gnu linux-x86_64 lynxrdp
```

Installers:

```sh
# Windows, needs makensis (NSIS); works on Linux too.
packaging/make-setup-exe.sh target/release/lynxrdp.exe dist

# macOS, needs a Mac.
packaging/make-app-bundle.sh target/release/lynxrdp stage
packaging/make-dmg.sh stage/LynxRDP.app dist
```

The application icon is committed in every form the packages need, so a
normal build rasterises nothing. After changing `assets/lynxrdp.svg`, run
`assets/generate-icons.sh` (needs `librsvg2-bin`, `icoutils`, `icnsutils`)
and commit what it produces.

If those packages are meant to run on RHEL 9, build the binaries against its
glibc rather than your own. glibc is backward compatible but not forward, so
a binary linked on Ubuntu 24.04 (glibc 2.39) will not start on RHEL 9 (2.34):
the loader rejects it outright with ``version `GLIBC_2.39' not found``. CI
builds the server inside AlmaLinux 9 for this reason, and

```sh
packaging/check-glibc-floor.sh target/release/lynxrdpd
```

fails if a binary needs anything newer than the floor.

## Watching a fleet

Servers can send a heartbeat to a monitoring server so you can see which
machines are up and what address to reach them on:

```toml
# /etc/lynxrdp/lynxrdp.toml
[reporting]
enabled = true
destination = "monitor.example.org:9999"
interval_secs = 60
#node_name = "desk01"          # if you name hosts differently
```

Each interval the daemon sends one small datagram with its hostname, the
address it would be reached on, the version and how many sessions are
running. It only ever sends — nothing listens, and the socket a report goes
out on is connected to the monitoring server and never read — so the
loopback-only rule is unchanged.

Reports are sealed with ChaCha20-Poly1305 so a packet capture does not read
as a list of your hostnames. The key is baked into the software, so this is
obfuscation rather than confidentiality — anyone holding the binary can
recover the key. Keep reports on a management network; see
[SECURITY.md](SECURITY.md) for exactly what that does and does not buy.

[`tools/lynxrdp-monitor`](tools/lynxrdp-monitor) is a small PySide6 viewer
that listens for them, lists the hosts and copies an address to the clipboard:

```sh
cd tools/lynxrdp-monitor && pip install -r requirements.txt && ./lynxrdp-monitor
```

## Repository layout

| Path | What |
| --- | --- |
| `crates/proto` | Wire protocol, framing, tile codec, copy detection, keysyms. Shared by both sides. |
| `crates/core` | The protocol client and the way to the server (`connection.rs`, `tunnel.rs`), with no user interface: what the desktop client and the mobile apps share. |
| `crates/mobile` | The mobile apps' core, exported to Swift with UniFFI: a remote desktop session, keys, and the key table for hardware keyboards. |
| `crates/rdp`, `crates/vnc` | The Windows Remote Desktop and VNC clients, with no UI, and their test servers (`crates/rdp-testserver`, `crates/vnc-testserver`). |
| `crates/rterm` | rterm-connect for LynxRDP: a host's Rob Terminal sessions listed over SSH, and the command that attaches to one. |
| `crates/term` | The desktop client's terminal: an emulator (alacritty_terminal) drawn into a framebuffer, so a terminal is shown by the same window as a desktop. |
| `crates/ssh` | The built-in SSH client the client connects through: host key checks against `known_hosts`, authentication, `~/.ssh/config`, forwarding. No UI; shared with the mobile apps. |
| `crates/filecopy` | Clipboard file offers whose contents are fetched only when something reads them: FUSE on Linux, `IDataObject` on Windows, a loopback WebDAV mount on macOS. Used by both sides. |
| `crates/server` | `lynxrdpd` (daemon) and `lynxrdp-session` (per-user session). Linux only. |
| `crates/client` | `lynxrdp` GUI client and the headless client library. |
| `apple/ios` | The iPhone and iPad app (SwiftUI) over `crates/mobile`; see its README for building. |
| `vendor/vnc-rs` | The VNC protocol library `crates/vnc` uses, with LynxRDP's changes; see its `LYNXRDP.md`. |
| `packaging/` | nfpm configs, systemd unit, PAM files, `startwm.sh`, the logrotate snippet, the NSIS installer, the macOS bundle and disk image scripts. |
| `assets/` | The application icon: one SVG and the PNG, `.ico` and `.icns` forms generated from it. |
| `tools/lynxrdp-monitor` | PySide6 viewer for the optional heartbeat reports. |
| `.github/workflows` | CI (lint, tests, multi-OS client builds, packages) and releases. |

See [ARCHITECTURE.md](ARCHITECTURE.md) for how it works and
[SECURITY.md](SECURITY.md) for the threat model.

## License

MIT.

The client includes IronRDP (MIT or Apache-2.0), alacritty_terminal
(Apache-2.0), the Hack font (MIT, with the Bitstream Vera licence) and
Noto Emoji (OFL-1.1) by way of egui, vnc-rs 0.6.1 (MIT), symphonia's AAC
decoder (MPL-2.0) and, on Linux, Cisco's OpenH264 (BSD-2-Clause), which the
client builds from source. Cisco's H.264 patent licence covers only the OpenH264
binaries Cisco itself distributes, not a build like this one; on Windows and
Apple platforms H.264 is decoded by the operating system instead.
