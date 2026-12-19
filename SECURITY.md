# Security model

## Threat model

LynxRDP assumes the server is reachable only via SSH and treats the SSH
server as the sole authentication and transport-security boundary.

* The daemon binds loopback addresses only and refuses to start otherwise.
  There is no option to expose it.
* No credentials are transmitted inside the LynxRDP protocol. A client that
  reaches the daemon has already proven its identity to `sshd`.
* Identity is derived from the kernel, not from anything the client says:
  for TCP the daemon reads the owner uid of the peer socket from
  `/proc/net/tcp` (the same mechanism as an ident daemon); for the optional
  Unix socket it uses `SO_PEERCRED`. OpenSSH's post-authentication process,
  which performs port forwards, runs as the authenticated user, so the
  socket's owner is that user.
* A session is created for exactly that uid. A user cannot obtain another
  user's session; there is no username field to tamper with.
* Root and system accounts are refused by default (`access.min_uid`,
  `access.deny_users`), and `allow_users`/`allow_groups` can restrict
  access further. Those checks always run. The PAM account check
  (`pam_acct_mgmt`) does not: it happens only where the supervisor is
  root, `session.pam_service` names a service, `/etc/pam.d/<service>`
  exists and libpam can be `dlopen`ed, and if any of those is missing the
  session starts without one. Where it does run, locked and expired
  accounts cannot open sessions; where it does not -- a daemon started
  `--allow-non-root`, or a host with no PAM file for the service --
  nothing else in LynxRDP enforces account expiry, and the access lists
  above are the whole of the policy.

## Local users on the server

A local, unprivileged user can also connect to `127.0.0.1:3390` directly.
They get their *own* session, which they are entitled to anyway. They
cannot reach anybody else's session:

* Session control sockets live in a root-only directory
  (`/run/lynxrdp/sessions`, mode 0700).
* Each session's X server is started with a private, randomly generated
  MIT-MAGIC-COOKIE-1 in an authority file readable only by that user. Xvfb
  would otherwise accept any local connection.
  With the standard logind runtime, that file is a unique
  `/run/user/<uid>/xauth_lynxrdp-*`, which desktop Snaps may read under their
  existing X11 policy. The parent must be private and owned by the session
  user; the file stays mode 0600 and is removed on shutdown or startup failure.
  Custom runtime directories retain their authority file inside that directory.
* The session process verifies the uid in every handoff it receives and
  that the handoff comes from root or itself.

One flag turns part of this off. `--insecure-skip-peer-check` drops the uid
check on a session's own `--listen` socket, so any local user may connect to
it; its own help calls it testing only, and it is listed in
`lynxrdp-session --help` rather than hidden. `lynxrdpd` never passes it, and
never gives a session a `--listen` address at all -- the sessions it starts
are reachable only over the control socket, whose checks the flag does not
touch. So it can only be in play on a session someone started by hand, and
on a multi-user host it should not be in play at all.

## SSH on the client

The client speaks SSH itself (`crates/ssh`, on `russh` with `ring`'s
cryptography) rather than running OpenSSH, so the checks OpenSSH made on the
client's side are now this project's to get right. They are:

* **Host keys.** Every connection, jump hosts included, is checked against
  `~/.ssh/known_hosts` (and `known_hosts2`, and `/etc/ssh/ssh_known_hosts`),
  or the files `UserKnownHostsFile` names. A host seen for the first time is
  shown with its SHA256 fingerprint and recorded only if the user accepts
  it, or if they asked for `StrictHostKeyChecking=accept-new`;
  `StrictHostKeyChecking=yes` refuses it instead. A key that does not match
  the host's entry, a key marked `@revoked`, and a host known only by keys of
  other types or by lines that cannot be read are all **refused**, with no
  setting that connects anyway: `StrictHostKeyChecking=no` is refused when a
  user types it, and read as `ask` when `~/.ssh/config` says it. The known key
  types are offered first in the handshake, so an honest server answers with
  the key on file and an attacker cannot turn a mismatch into a
  first-connection question by switching key type.
* **Not supported**, so not trusted: host certificates (no certificate host
  key algorithm is offered, and `@cert-authority` lines vouch for nothing),
  Kerberos/GSSAPI, PKCS#11 and FIDO key files (FIDO keys work through an
  agent).
* **A known gap, in russh:** it does not check that the host key presented
  at a rekey is the one accepted when the connection was made, which OpenSSH
  does. A rekey runs inside the already encrypted and authenticated
  connection, so only the server that was verified could present a
  different key there; it is defence in depth that is missing, not the
  first check.
* **Credentials** are asked for through a prompter and never stored. A
  passphrase is asked only for the key the server says it would accept, is
  held in zeroizing memory, and is dropped once the key is decrypted;
  passwords and one-time codes are passed to russh, which copies them into
  the request it sends, and are otherwise not kept. The agent is used where
  one is running (`SSH_AUTH_SOCK`; on Windows the OpenSSH agent's pipe, then
  Pageant); no key is ever added to it.
* **Options.** Only a fixed set of OpenSSH options is implemented, and one
  outside it given in a saved connection or on the command line is refused
  by name: an option the user asked for and the client silently ignored
  could be a `ProxyJump` that never happened. `ProxyCommand` runs a command
  through the shell, exactly as OpenSSH does, and so is as trusted as the
  file or profile it came from.

### On iPhone and iPad

The app has no `~/.ssh`. Its private keys are generated in the app or
imported, and kept only in the Keychain as items readable while the device
is unlocked and only on this device -- never synced to iCloud, never
restored to another device from a backup -- and, if the user asks, locked to
the current Face ID or Touch ID enrolment. The app's own files (its
connections, its keys' public halves and fingerprints, and its
`known_hosts`) hold no secret. An imported key's passphrase is used once to
decrypt it and is not kept: the Keychain is its protection from then on. A
connection with no key asks for the password at each connection, as the
desktop does. There is no agent and no `ProxyCommand` (an iOS app cannot
start a program); `ProxyJump` works. A key pasted in to import it is taken
off the clipboard once imported, unless something else has been copied
since.

The app can also be locked with a PIN, with Touch ID or Face ID to unlock
it if the user wants. It is off until turned on in Settings, and it is
there for someone holding the phone while it is unlocked: what protects the
keys from anyone who gets at the device's data is the Keychain, and
biometrics on a key that asks for them, not the PIN.

* The PIN is not stored. A salted PBKDF2-SHA256 hash of it (600,000 rounds)
  is kept in the Keychain, on this device only, with the count of wrong
  guesses, so quitting the app does not reset the count. After five wrong
  guesses each further one must wait, from 30 seconds doubling to 15
  minutes; the waits go by the device's clock.
* Touch ID or Face ID unlock is tied to the fingers or faces enrolled when it
  was turned on. If one is added it stops, until the PIN is given and it is
  turned on again. The PIN always works; the device passcode does not.
* The lock is drawn in a window above everything else in the app, a
  session's desktop included, and also covers the app while it is out of
  sight, so the app switcher's snapshot shows nothing. A session the lock
  interrupts reconnects only once it is unlocked.
* A forgotten PIN cannot be recovered. The lock screen offers to erase the
  app's keys, connections and trusted hosts and start again, which gives
  away nothing it protected. Deleting and reinstalling the app does the
  same: iOS keeps an app's Keychain items when the app is deleted, so the
  first launch of a new install deletes the last install's PIN and keys.

## Windows Remote Desktop

The client can also connect to a Windows computer's own Remote Desktop
(`crates/rdp`, on IronRDP). There is no LynxRDP server and no SSH in that
path: the client speaks RDP to Windows directly, over TCP to port 3389, so
the computer's Remote Desktop is what is exposed, as it is to Microsoft's
own client. Reach it over the local network, a VPN or similar; RD Gateway
is not supported.

* **TLS, then NLA.** The connection is upgraded to TLS (rustls, ring), and
  the user signs in with Network Level Authentication: CredSSP with NTLM,
  which covers local and Microsoft accounts. A Microsoft account is given
  by its e-mail address; refused as typed (as a company login would be
  taken), the same password is tried once more as
  `MicrosoftAccount\address`, the form Windows knows it by, before the
  password is asked for again. Kerberos and smart cards are
  not supported. A server that offers TLS without NLA is accepted too, as
  `mstsc` accepts it. The client never writes TLS secrets to a key log, even
  with `SSLKEYLOGFILE` set.
* **The computer's certificate is checked before any password is sent.**
  Windows signs Remote Desktop with a certificate it makes for itself, which
  no authority vouches for, so the first connection to a computer shows the
  certificate -- its SHA-256, and the SHA-1 thumbprint Windows' certificate
  manager shows, to compare on the computer -- and asks. Accepted, it is
  pinned for that `host:port` in `rdp_hosts`. From then on a different
  certificate is refused without a prompt, as SSH refuses a changed host key:
  "Windows renewed its certificate" and "someone is in the middle" look the
  same from here. The user can forget a computer's certificate, deliberately,
  to be asked again. A certificate a certificate authority vouches for, for
  the name connected to, is accepted without a pin.
* **The password is asked for after the certificate is trusted**, and is
  kept in memory, wiped on drop, only for the life of the window, so a
  reconnection need not ask again. A refused password is asked for again,
  three times at most.
* **Remembered passwords are the one exception to "no stored secrets".** A
  saved Remote Desktop connection can be set to remember its Windows
  password; it is off unless the user turns it on. The password is then kept
  by the operating system's keychain -- the macOS Keychain, Windows
  Credential Manager, the Secret Service on Linux, the Keychain behind
  Face ID or Touch ID on iOS -- under the account and `host:port`, and never
  in a file of LynxRDP's. It is stored only after it signs in, replaced when
  a new one signs in, and removed with **Forget the saved password**.
* **Clipboard text** is the only clipboard format exchanged, and only when
  the connection allows it. Files, drives, printers and smart cards are not
  redirected; the device redirection channel is opened with no devices,
  because Windows only sends sound when it is present.

## VNC

The client can also connect to a VNC server (`crates/vnc`, on vnc-rs): a
Mac's Screen Sharing, or any other. Unlike Remote Desktop, **VNC itself is
not encrypted, and nothing in it proves which computer answered.** Two
ways to reach one, chosen per connection:

* **Directly**, over TCP to the server's port (5900 unless set): the
  picture, every key typed and the clipboard cross the network in the
  clear. Use it on a network you trust, or a VPN or similar that encrypts
  it for you.
* **Through SSH** ("Through SSH" in the connection, `--through-ssh`): the
  VNC connection is a channel of an SSH connection to the computer, with
  the host key checked as for a LynxRDP session, and goes on to the
  server's port on the computer's own `127.0.0.1`. Encrypted end to end,
  and the computer is the one whose key was trusted. A Mac needs Remote
  Login on for this.

Signing in:

* **A Mac** (Apple's security type 30) takes the Mac account's name and
  password, sent encrypted with AES-128 under a key agreed by
  Diffie-Hellman. That keeps them from someone who only listens, but not
  from someone in the middle -- directly, nothing proves the other end is
  the Mac -- so off a trusted network, go through SSH.
* **Any other server** takes a VNC password (type 2): the server sends a
  challenge and the client answers it encrypted with DES keyed by the
  password. Only the first eight characters count, and a listener who sees
  the exchange can try passwords against it offline. Through SSH there is
  nothing to see.
* The client first connects only to see which of these the server offers --
  it reads the greeting and the list, sends nothing of the user's, and hangs
  up -- so it asks for exactly what is needed, and asks before the
  connection that signs in. Servers that want something else (TLS, other
  schemes) are refused with a message saying so.
* The password, and a Mac's account, are kept in memory for the life of the
  window and asked for again if refused, three times at most, as for
  Remote Desktop. **Remembering it** is the same exception, with the same
  rules: off unless chosen, in the system keychain only, under
  `vnc://host:port` and the account.
* **Clipboard text** is shared both ways if the connection allows it; only
  plain ASCII is sent, since what the protocol carries (Latin-1) is not what
  the library writes, and the user is told when something was replaced.

## Terminals over SSH, and rterm

A terminal connection (`--terminal`, or **SSH terminal** in the connection
manager) is a session channel of the same built-in SSH connection a
LynxRDP desktop makes, with a terminal on it: the same host key checks,
keys, agent, `~/.ssh/config` and questions, and nothing else to trust.
What it adds is what any terminal has to answer for:

* **What the host's programs write is drawn, not run.** The emulator
  (`crates/term`, on alacritty_terminal) interprets the escape sequences in
  the output: colours, cursor movement, the title. Those that ask the
  terminal something -- where the cursor is, what colours it uses, how big
  it is -- are answered on the same channel, as xterm answers them; none
  reads a file, starts a program or reaches the network on this side.
* **A program on the host can put text on this computer's clipboard** with
  OSC 52, as rterm, tmux and vim do to copy across SSH. That is a host
  writing to your clipboard, so it follows the connection's **Share the
  clipboard**: off, nothing is copied. It cannot read the clipboard -- the
  query form of OSC 52 is ignored -- and nothing is pasted unless you paste
  it.
* **Paste** is bracketed when the program asks (`ESC [200~` ... `ESC
  [201~`), so a shell can tell pasted text from typed text and not run a
  pasted line on its own; an end marker inside the pasted text is removed,
  so the text cannot end the bracketing early and type the rest.
* **rterm** ("Use rterm sessions", `--rterm`): connecting runs `rterm ls
  --json` on the host to list its sessions and `rterm attach NAME` to join
  one, as rterm-connect does. A name typed for a new session is checked
  on this side against rterm's own rule (letters, digits and `-_.@+`, not
  starting with `-` or `.`), and every argument, listed names included, is
  quoted for the remote shell, so a name cannot become a command. The sessions are the host account's own, on the host; a
  session's screen, scrollback and the programs in it stay there when the
  window closes, which is the point of them, and anyone who can sign in as
  that account can attach to them.
* rterm's file transfers (`rterm get`, `rterm put`) are not offered: the
  client opens no channel for them and runs nothing on the host to serve
  them.
* **On iPhone and iPad** the terminal is SwiftTerm's, with the same SSH
  connection as the app's desktops. A program's OSC 52 copy goes to the
  pasteboard, which writing does not ask the user about; SwiftTerm refuses
  the form that reads it. Paste is the app's own, bracketed as above. A link
  in the output opens only if it is `http` or `https`, and only when tapped.
* rterm itself is not checked by the client. A host's `rterm` is whatever
  the account runs by that name -- on its PATH, or where cargo, Homebrew or
  a user install puts it -- as it is when rterm-connect runs it.

## Local users on the client

The client opens local endpoints of its own while it is running, and the
same question applies to them: what stops another user of the same machine
reaching in? None of them speaks the LynxRDP protocol, and none is reached
from the network.

* **The SSH forward has no local end.** The client's connection to the
  server is a channel of its own SSH connection, read and written inside the
  process. There is no listening port or socket for another user to connect
  to in its place, which a forward made by an external `ssh` always had:
  a loopback port belongs to nobody while the user is still answering
  authentication prompts, and is reachable by every user once bound.
* **SSH prompts, on macOS.** One process there hosts the connection manager
  and every session window, and SSH's questions are queued to that window
  in memory; no socket or second process is involved. On Windows and Linux a
  session the manager started asks through this same binary run as a child
  process, whose answer comes back down a pipe from parent to child.
* **The clipboard's WebDAV server, on macOS.** Pasting files from a session
  mounts a read-only WebDAV volume, which means a loopback TCP listener any
  local user can connect to. Its URL is no secret: `mount_webdav` records
  it as the volume's source and the `webdavfs_agent` it execs carries it in
  argv, so `mount` and `ps` show it to every uid on the machine. What a
  request needs is a credential the URL does not carry. Every request must
  present HTTP Basic authentication with a password generated for that copy
  from the OS random generator; the server checks it before it looks at the
  path and answers 401 to anything without it, so a probe learns nothing
  about the path either. The agent receives the password through a file
  descriptor (`mount_webdav -a0`, an unlinked 0600 file passed as its
  stdin), never on its command line, and the 24-character random path
  prefix stays as a second layer. Only `OPTIONS`, `PROPFIND`, `HEAD` and
  `GET` are answered at all, and what they can reach is what the session
  had already offered.

  What a local user can still see, from the mount table, is that a copy is
  in progress: the port, the URL with its prefix, the volume name and the
  mount point. What they can still do is connect. A connection holds one of
  the four workers for at most ten seconds whether or not a request arrives,
  and nothing it sends is read past a 16 KiB head and a 64 KiB body, so
  someone keeping the workers busy delays a paste rather than stops one. A
  user who can read the client's or the agent's memory has the password,
  as they would have everything else.
* **The FUSE mount, on Linux.** The same paste is a read-only FUSE mount
  instead, made without `allow_other`, so the kernel refuses every uid but
  the one that mounted it.

## Privilege separation

`lynxrdpd` runs as root but does very little: accept, identify, decide,
spawn, hand over. Per session it forks a supervisor that opens the PAM
session and then `exec`s `lynxrdp-session` after `setgroups`/`setgid`/
`setuid` (and verifies that regaining root fails). The group list handed
to `setgroups` is resolved in the parent, before the fork, rather than by
calling `initgroups(3)` in the child: that lookup goes through NSS, which
may dlopen a module and allocate, and neither is legal between `fork` and
`exec` -- least of all in a process that has just pulled the whole name
service stack in through libpam. All X11, image and protocol parsing code
runs with the user's privileges only.

The protocol crate is `#![forbid(unsafe_code)]`, so that is compiler
enforced rather than a convention: every length is bounds-checked, message
sizes are capped before allocation, and random input is thrown at the
parser with property tests. That guarantee stops at the crate boundary.
Outside it, `unsafe` is used wherever the code has to reach an interface
Rust cannot describe: the daemon's `libc` and PAM calls and the credential
switch itself, descriptor passing, the session's raw socket, `openat` and X
shared-memory calls, the process control around Xvfb and the desktop, and
the platform calls the client makes for the clipboard, drag-and-drop, the
Windows console it reattaches to, cancelling a socket write Winsock has left
blocked, and its own installer. One use is not like
the others: the blocks in the client's askpass path that overwrite an SSH
passphrase with zeroes in place, which are there to bound how long the
secret survives in the heap -- the one place here where `unsafe` is what
makes the code safer rather than the price of calling C.

## Remote color management

The server packages install
`/usr/share/polkit-1/rules.d/02-lynxrdp-colord.rules`. It returns an explicit
denial for `org.freedesktop.color-manager.*` operations from non-local sessions,
so desktop startup does not prompt for administrator authentication to register
an Xvfb monitor. It grants no additional permissions. The rule affects all
non-local sessions on the host, including other remote desktop software, and
leaves local-console sessions and unrelated actions to the existing policy.
Administrators can override it with an earlier local polkit rule. Package
removal removes the rule too.

## File transfer and clipboard

Files move over the transfer channel in both directions, so each side
decides for itself what it will accept. Neither side trusts a name or an
offer from the other:

* **Upload destinations are relative and cannot escape.**
  `safe_relative_path` rejects any `..` component, rejects embedded NULs,
  and treats `\` as a separator as well as `/` so a Windows client cannot
  smuggle a path through as one odd filename. The result is always joined
  onto the session's upload directory. Parent components are opened relative
  to directory handles with `O_NOFOLLOW`, and the parent handle is retained
  through atomic publication, so a symlink cannot redirect the write.
* **Neither side accepts a download it did not ask for.** A transfer is
  only written to disk if its id is already registered as one this side
  requested; anything else is refused as an "unsolicited download". This
  is what stops a compromised session from pushing files onto the client.
* **The client serves only what it published.** When the session asks for
  a file by path, the client answers only for paths it explicitly put on
  the clipboard or named in a drag-and-drop it started, so a file request
  cannot be turned into a read of arbitrary client files.
* **Sizes are bounded everywhere.** Transfers are capped at
  `MAX_TRANSFER_SIZE`, clipboard text at 4 MiB, clipboard images at 64 MiB
  and decoded images at `MAX_PIXELS`, so a hostile peer cannot make either
  side allocate without limit. A drag-and-drop is capped at
  `MAX_DROPPED_FILES` and does not follow symlinks.

  Anything a transfer holds in memory rather than streaming to a file is
  bounded twice over, by `MAX_MEMORY_TRANSFER_SIZE` and by how many such
  transfers may run at once. Both are enforced in the transfer manager
  rather than in each side's policy: there are two policies, and a rule
  that has to be repeated on both ends of a protocol is one that will
  eventually be applied on only one of them.

  The screen dimensions in `ServerHello` and `ScreenResized` are checked
  against `MAX_SCREEN_DIM` before they reach an allocation. They are two
  `u16`s in a very small message, and unchecked they are a 17 GB request.

None of this replaces trusting the server: a session you log in to runs
your own code as you. The boundary these rules defend is the *client's*
filesystem against a server that turns out to be hostile, and the server's
upload directory against a malformed name.

## File publication and session administration

Transfers preserve existing destination files unless replacement is explicitly
chosen. Files are staged beside the destination and only renamed after all
promised bytes have arrived. Failure and cancellation remove the staged file
when the file worker can run; killing the entire process may leave a temporary
file. A successful rename is atomic visibility, not a power-loss durability
guarantee. A published file has the mode the process umask gives any new
file, because the staging file is created 0666 for the umask to apply to,
rather than the private 0600 a temporary file would keep. The server refuses
symlink parent components; replacing a final symlink replaces the link itself
rather than writing its target.

The session list and termination helpers run through SSH as the authenticated
user and inspect only that user's processes. Termination requires both PID and
process start token, rechecks ownership and executable identity, and signals a
pidfd. It provides no cross-user administration privilege and opens no network
listener. Reconnect retains the existing loopback-only SSH transport.

## Monitoring reports

The optional `[reporting]` section is the only part of LynxRDP that speaks to the network of its
own accord, and it is off unless you switch it on. What it does and does not
change:

* **It opens nothing that answers.** The daemon only sends, but it does bind:
  the socket a report goes out on takes a wildcard address and an ephemeral
  port, and an `ss -lun` will show it. It is `connect`ed to the collector
  before anything leaves, which is what makes the kernel drop a datagram from
  anywhere else; nothing is ever read back from it; and it is closed as soon
  as the report is away, one socket per report rather than one for as long as
  reporting is on. The wildcard bind is how the kernel is asked which source
  address it would really route from, which is the address the report claims
  the host is reachable on and the one thing that cannot be guessed on a
  multi-homed host. The loopback-only rule above is untouched, and enabling
  reporting does not make the host reachable in any way it was not already.
* **It does disclose.** Each interval the hostname, the address the host
  would be reached on, the LynxRDP version and the number of running sessions
  leave the machine. They are sealed (see below), which stops a casual
  capture reading them, but the traffic pattern itself still says a LynxRDP
  host is here and talking to that collector. Keep it on a management network
  or a VPN rather than pointing it across the public internet.
* **Reports are obfuscated, not confidential.** Each datagram is sealed with
  ChaCha20-Poly1305 under a key derived from constants compiled into
  `lynxrdpd` and written in `crates/server/src/reporting/seal.rs`. That means
  a packet capture no longer reads as a list of hostnames and addresses,
  which is what this was added to prevent.

  It does **not** mean the reports are secret. The key ships in the binary
  and in this repository: anyone who can run `strings` on `lynxrdpd`, or read
  the source, can recover it and then decrypt every report and forge
  convincing ones. Treat the sealing as a lock on a garden gate -- it stops
  the casual passer-by looking in, and stops nobody who wants in.

  If reports ever need to withstand someone who has the software, the baked
  constants must become a per-deployment key that is not in the repository.
  The wire format carries a version byte so that change does not have to be a
  flag day.
* **So nothing meaningfully authenticates a report either.** Because the key
  is not secret, a forged report is indistinguishable from a real one. The
  viewer shows claims, not facts. Do not make an access decision from that
  list.
* **It is not a control channel.** Reports flow one way. Nothing the
  monitoring server sends can reach the daemon, because the daemon never
  reads from the socket.

The viewer treats every datagram as hostile input. It is unsealed first --
anything that fails the authentication tag is dropped without further
inspection -- and what survives is then size-capped, strictly parsed, and
stripped of control characters before it reaches a widget, so a malformed or
malicious report cannot corrupt the display.

If you do not need any of this, leave `reporting.enabled = false`, which is
the default, and the code never runs.

## Client updates

The connection manager can check `api.github.com` for a newer release and
replace itself with it. Three things are worth stating plainly.

* **It is the client only, never the server.** `lynxrdpd` runs as root and is
  installed from a package; a root daemon that downloads its own replacement
  would be a far larger thing to trust than a desktop application swapping a
  file in a directory its own user can write. There is no code path that
  updates the server, and a client installed from a `.deb` or `.rpm` refuses
  to update itself too, because those files belong to the package manager.
* **What it verifies is integrity, not authorship.** The download is checked
  against the `SHA256SUMS` published in the same release, which catches a
  truncated or corrupted file. That file arrives from the same host over the
  same connection as the asset, so it is not a second opinion about who
  published the release. The macOS bundle's ad-hoc code signature seals its
  contents for macOS but authenticates no publisher; releases are not
  Developer ID-signed or notarised, nor Windows publisher-signed. The trust
  anchor is the TLS connection to GitHub and GitHub's own control of the
  repository — the same anchor as downloading the release by hand, and no more.

  Where a stronger claim is wanted, the shape of the code allows it:
  `update::verify` is the only door the downloaded bytes come through, and a
  signature check belongs there.
* **It is outbound, small, and optional.** One HTTPS GET a day at most,
  carrying the client's address and a user agent naming its release. It binds
  nothing, opens nothing, and reads no reply beyond the release listing.
  `Help → Check Automatically` turns it off, which is recorded as
  `updates.check = false` in `settings.toml`; with it off nothing is sent
  unless a user asks for a check.

An update is offered but never applied on its own: downloading and replacing
happen on a click, and the replaced build is only running after a restart.

## Package repositories

The server packages install a package repository, served from GitHub Pages
at `https://guitar24t.github.io/lynxrdp/`, so that `apt` and `dnf` can update
the server. What its signatures do and do not prove:

* **One key signs everything.** The APT `InRelease`, the RPM `repomd.xml`
  and every `.rpm` are signed with a key whose private half is a secret of
  the repository's `github-pages` deployment environment, readable only by
  the release workflow's publishing job on a `v*` tag or `main`, and whose
  public half ships inside the packages
  (`/usr/share/keyrings/lynxrdp-archive-keyring.gpg` and
  `/etc/pki/rpm-gpg/RPM-GPG-KEY-lynxrdp`). `gpgcheck` and `repo_gpgcheck`
  are on, and the apt source is pinned to that keyring with `Signed-By`.
* **The trust anchor is the first install.** The package downloaded from the
  releases page over TLS is what brings the key in; nothing signs that first
  package itself. That is the same anchor the client updater has (TLS to
  GitHub and GitHub's control of the repository), extended so that every
  later update is checked against a key the host already holds rather than
  against the transport alone.
* **The key is as safe as the repository's secrets.** Anyone who can write
  this repository's Actions secrets, or run its workflows with them, can
  sign a package. A compromised key is rotated by shipping a release, still
  signed with the old key, whose packages install the new public key, then
  switching the secret; hosts that skipped that release reinstall from the
  releases page.
* **Nothing is downgraded by accident.** Package versions derive from the
  release tag as `0.1.0~rc.N`, which both package managers rank below the
  final `0.1.0`, and the repository serves only releases from the first one
  built that way (`REPO_FIRST_TAG` in the release workflow), because the
  earlier ones all carried `0.1.0-1` and would rank above every candidate.

## Hardening tips

* Keep `PermitOpen` in `sshd_config` at its default or restrict it to
  `127.0.0.1:3390` for LynxRDP-only accounts.
* Use `access.allow_groups = ["lynxrdp"]` to limit who can start desktops.
* Set `session.idle_timeout_secs` so abandoned sessions do not linger.
* If `reporting` is on, restrict the monitoring port to the management
  network with a firewall rule; anyone who can reach it can pollute the view.
* The daemon has no network exposure, so the remaining attack surface is
  SSH itself: use keys, disable password authentication, keep OpenSSH
  updated.

## Reporting

Please report security issues privately to the repository owner rather
than in public issues.
