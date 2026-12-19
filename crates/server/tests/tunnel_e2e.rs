//! End-to-end test of the built-in SSH client plus the protocol client
//! against a real `lynxrdp-session`, forwarded through a throwaway `sshd`.
//!
//! Skipped unless `sshd`, `ssh-keygen` and `Xvfb` are available and a
//! loopback SSH login for the current user with a generated key works --
//! unless `LYNXRDP_REQUIRE_E2E` is set, which makes any of those missing a
//! failure. No `ssh` client is needed: the client has its own.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::time::{Duration, Instant};

use lynxrdp_client::connection::{Client, ClientEvent, ConnectOptions};
use lynxrdp_client::tunnel::{RemoteTarget, Tunnel, TunnelConfig};

mod common;
use common::{have, skip_unless, ChildGuard};

/// A port that was free a moment ago.
///
/// Only for sshd, which has to be told its port in a config file and cannot
/// be asked for one; the number can be taken by another test between the
/// release here and sshd's bind, in which case sshd fails to start and the
/// suite skips. The session is not started this way -- it binds port 0 and
/// reports what it got.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn set_mode(path: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn current_user() -> String {
    std::env::var("USER")
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| {
            String::from_utf8_lossy(&Command::new("id").arg("-un").output().unwrap().stdout)
                .trim()
                .to_string()
        })
}

/// A private sshd on loopback allowing key auth for the current user only.
struct Sshd {
    /// Held for its drop, which stops the sshd; first, so the directory it
    /// runs from is still there when it gets the signal.
    _child: ChildGuard,
    port: u16,
    key: PathBuf,
    _dir: tempfile::TempDir,
}

impl Sshd {
    fn start() -> Option<Self> {
        if !have("sshd") || !have("ssh-keygen") {
            return None;
        }
        // sshd needs its compiled-in privilege separation directory.
        let _ = std::fs::create_dir_all("/run/sshd");
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let hostkey = d.join("host_ed25519");
        let userkey = d.join("id_ed25519");
        for path in [&hostkey, &userkey] {
            let ok = Command::new("ssh-keygen")
                .args(["-t", "ed25519", "-N", "", "-q", "-f"])
                .arg(path)
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !ok {
                return None;
            }
        }
        let authorized = d.join("authorized_keys");
        std::fs::copy(userkey.with_extension("pub"), &authorized).unwrap();
        set_mode(&authorized, 0o600);
        set_mode(&userkey, 0o600);
        let user = current_user();
        let port = free_port();
        let cfg = d.join("sshd_config");
        let mut f = std::fs::File::create(&cfg).unwrap();
        writeln!(
            f,
            "Port {port}\nListenAddress 127.0.0.1\nHostKey {hk}\nPidFile {pid}\n\
             AuthorizedKeysFile {ak}\nPasswordAuthentication no\nPubkeyAuthentication yes\n\
             UsePAM no\nAllowUsers {user}\nStrictModes no\nAllowTcpForwarding yes\n\
             PermitOpen any\nLogLevel ERROR\nSetEnv PATH={bin}:/usr/bin:/bin",
            bin = std::path::Path::new(env!("CARGO_BIN_EXE_lynxrdp-session"))
                .parent()
                .unwrap()
                .display(),
            hk = hostkey.display(),
            pid = d.join("sshd.pid").display(),
            ak = authorized.display(),
        )
        .unwrap();
        drop(f);
        let sshd_bin = if std::path::Path::new("/usr/sbin/sshd").exists() {
            "/usr/sbin/sshd"
        } else {
            "sshd"
        };
        // Guarded at once: the readiness loop below gives up on a slow sshd
        // by returning `None`, which would otherwise leave it running in a
        // directory this function has just deleted, and print SKIP.
        let child = ChildGuard::new(
            Command::new(sshd_bin)
                .arg("-D")
                .arg("-f")
                .arg(&cfg)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()?,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            if Instant::now() > deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Some(Self {
            _child: child,
            port,
            key: userkey,
            _dir: dir,
        })
    }
}

fn start_session() -> (ChildGuard, u16) {
    // Port 0, and the bound address read back from the session: a port
    // picked here by binding and releasing it can be handed to another test
    // in the meantime.
    let mut child = ChildGuard::new(
        Command::new(env!("CARGO_BIN_EXE_lynxrdp-session"))
            .args(["--listen", "127.0.0.1:0"])
            .args(["--width", "400", "--height", "300", "--startwm", "none"])
            .arg("--print-display")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start session"),
    );
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert!(line.starts_with(':'), "expected display, got {line:?}");
    line.clear();
    stdout.read_line(&mut line).unwrap();
    let port = SocketAddr::from_str(line.trim())
        .unwrap_or_else(|e| panic!("expected the listen address, got {line:?}: {e}"))
        .port();
    (child, port)
}

#[test]
fn connects_through_a_real_ssh_tunnel() {
    if skip_unless(have("Xvfb"), "Xvfb not installed") {
        return;
    }
    let Some(sshd) = Sshd::start() else {
        if skip_unless(false, "could not start a private sshd") {
            return;
        }
        unreachable!("skip_unless(false) either panics or returns true");
    };
    let (mut session, session_port) = start_session();

    // The sshd's host key is new every run: trusted on first sight and
    // recorded in a file of the test's own, never the user's known_hosts.
    // The default prompter answers nothing, so nothing here can ask.
    let known = tempfile::tempdir().unwrap();
    let cfg = TunnelConfig {
        destination: format!("{}@127.0.0.1", current_user()),
        ssh_port: Some(sshd.port),
        identity: Some(sshd.key.clone()),
        options: vec![
            "StrictHostKeyChecking=accept-new".into(),
            format!(
                "UserKnownHostsFile={}",
                known.path().join("known_hosts").display()
            ),
            "IdentitiesOnly=yes".into(),
        ],
        remote: RemoteTarget::Port(session_port),
        ..Default::default()
    };
    let tunnel = match Tunnel::open(&cfg, Duration::from_secs(20)) {
        Ok(t) => t,
        Err(e) => {
            if skip_unless(false, &format!("ssh login not available here: {e}")) {
                return;
            }
            unreachable!("skip_unless(false) either panics or returns true");
        }
    };

    // A channel of the SSH connection, which is the only way the client
    // reaches a server now: this is the one test that drives that path
    // through a real sshd to a real session.
    let stream = tunnel.connect().expect("forward a channel to the session");
    let mut client = Client::from_stream(stream, &ConnectOptions::default(), None)
        .expect("connect through tunnel");
    assert_eq!(client.size(), (400, 300));

    // Management uses another SSH channel and must not take over this desktop.
    let records = lynxrdp_client::remote_sessions::run(&cfg, None).expect("list sessions over SSH");
    let record = records
        .iter()
        .find(|r| r.pid == session.id())
        .expect("running desktop listed");
    assert!(
        lynxrdp_client::remote_sessions::run(&cfg, Some((record.pid, record.started + 1))).is_err()
    );

    // A heartbeat proves the full path (client -> SSH channel -> sshd ->
    // session and back) carries protocol traffic in both directions.
    client.ping().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut rtt = false;
    while Instant::now() < deadline {
        if let Some(ClientEvent::Rtt(_)) = client.poll_event(Duration::from_millis(200)).unwrap() {
            rtt = true;
            break;
        }
    }
    assert!(rtt, "no round-trip through the tunnel");

    lynxrdp_client::remote_sessions::run(&cfg, Some((record.pid, record.started)))
        .expect("terminate desktop over SSH");
    let deadline = Instant::now() + Duration::from_secs(10);
    while session.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    client.disconnect("done");
    drop(tunnel);
    // The session (already exited) and the sshd go with their guards.
}

/// What the mobile core tells its app, recorded.
#[derive(Default)]
struct Recorded {
    sizes: std::sync::Mutex<Vec<(u32, u32)>>,
    frames: std::sync::atomic::AtomicUsize,
    ended: std::sync::Mutex<Option<String>>,
}

impl lynxrdp_mobile::SessionEvents for Recorded {
    fn frame(&self, _x: u32, _y: u32, _w: u32, _h: u32) {
        self.frames
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    fn resized(&self, width: u32, height: u32) {
        self.sizes.lock().unwrap().push((width, height));
    }
    fn cursor(&self, _cursor: lynxrdp_mobile::Cursor) {}
    fn clipboard(&self, _text: String) {}
    fn round_trip(&self, _millis: u32) {}
    fn stalled(&self, _seconds: u32) {}
    fn notice(&self, _text: String) {}
    fn ended(&self, reason: String) {
        *self.ended.lock().unwrap() = Some(reason);
    }
}

/// Answers nothing: the key and accept-new are all this connection needs.
struct NoQuestions;

impl lynxrdp_mobile::Questions for NoQuestions {
    fn secret(&self, _prompt: String, _echo: bool) -> Option<String> {
        None
    }
    fn confirm_host_key(&self, _question: lynxrdp_mobile::HostKey) -> bool {
        false
    }
    fn show(&self, _text: String) {}
    fn confirm_certificate(&self, _certificate: lynxrdp_mobile::Certificate) -> bool {
        false
    }
    fn password(
        &self,
        _endpoint: String,
        _user: String,
        _retry: bool,
    ) -> Option<lynxrdp_mobile::PasswordReply> {
        None
    }
    fn vnc_password(
        &self,
        _endpoint: String,
        _account: Option<String>,
        _retry: bool,
    ) -> Option<lynxrdp_mobile::PasswordReply> {
        None
    }
}

/// The mobile apps' core, exactly as the iOS app drives it -- a key held in
/// memory, a known_hosts of its own, no ~/.ssh and no agent -- through a real
/// sshd to a real session.
#[test]
fn the_mobile_core_reaches_a_real_session() {
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    if skip_unless(have("Xvfb"), "Xvfb not installed") {
        return;
    }
    let Some(sshd) = Sshd::start() else {
        if skip_unless(false, "could not start a private sshd") {
            return;
        }
        unreachable!("skip_unless(false) either panics or returns true");
    };
    let (_session, session_port) = start_session();
    let app = tempfile::tempdir().unwrap();
    let settings = lynxrdp_mobile::ConnectionSettings {
        protocol: lynxrdp_mobile::Protocol::Lynx,
        host: "127.0.0.1".into(),
        user: current_user(),
        ssh_port: Some(sshd.port),
        remote_port: Some(session_port),
        ssh_options: vec!["StrictHostKeyChecking=accept-new".into()],
        width: None,
        height: None,
        known_hosts_path: app.path().join("known_hosts").display().to_string(),
        rdp_port: None,
        password: None,
        scale: 100,
        sound: false,
        pins_path: app.path().join("rdp_hosts").display().to_string(),
        vnc_port: None,
        through_ssh: false,
    };
    let identity = lynxrdp_mobile::Identity {
        private_key: std::fs::read_to_string(&sshd.key).unwrap(),
        passphrase: None,
    };
    let events = Arc::new(Recorded::default());
    let desktop = lynxrdp_mobile::RemoteDesktop::connect(
        settings,
        Some(identity),
        Arc::new(NoQuestions),
        events.clone(),
    )
    .expect("the mobile core connects");

    assert_eq!(events.sizes.lock().unwrap().first(), Some(&(400, 300)));
    assert!(
        events.frames.load(Ordering::SeqCst) >= 1,
        "the first frame is announced"
    );
    let size = desktop.size();
    assert_eq!((size.width, size.height), (400, 300));
    assert_eq!(desktop.pixels(0, 0, 400, 300).len(), 400 * 300 * 4);
    assert_eq!(
        desktop.pixels(390, 290, 50, 50).len(),
        10 * 10 * 4,
        "clipped to the screen"
    );
    assert!(desktop.pixels(400, 0, 1, 1).is_empty());
    let known = std::fs::read_to_string(app.path().join("known_hosts")).unwrap();
    assert_eq!(
        known.lines().count(),
        1,
        "the host was recorded in the app's file"
    );

    // Input reaches the session: ask for a new size and watch it arrive.
    desktop.request_resize(640, 480);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !events.sizes.lock().unwrap().contains(&(640, 480)) {
        assert!(Instant::now() < deadline, "the resize never came back");
        std::thread::sleep(Duration::from_millis(50));
    }
    desktop.pointer_move(10, 10);
    desktop.key(0x61, true);
    desktop.key(0x61, false);

    // On a thread, and given a deadline: a disconnect that never returns
    // used to hang this whole suite rather than fail it.
    let closing = std::thread::spawn(move || desktop.disconnect());
    let deadline = Instant::now() + Duration::from_secs(10);
    while !closing.is_finished() {
        assert!(Instant::now() < deadline, "disconnect did not return");
        std::thread::sleep(Duration::from_millis(20));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while events.ended.lock().unwrap().is_none() {
        assert!(Instant::now() < deadline, "no `ended` after disconnect");
        std::thread::sleep(Duration::from_millis(20));
    }
}
