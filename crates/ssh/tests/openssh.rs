//! The SSH client against a real OpenSSH server.
//!
//! The in-process server in `session.rs` covers the policy cases; this covers
//! what only the real thing can: that the algorithms negotiate, that each key
//! type's signature is one sshd accepts (RSA in particular, whose hash this
//! client chooses), and that sshd forwards to a TCP port and to a Unix socket
//! as the LynxRDP server needs.
//!
//! Skipped unless `sshd` and `ssh-keygen` are installed and a private sshd
//! will start as this user -- unless `LYNXRDP_REQUIRE_E2E` is set, which
//! makes any of that missing a failure. Unix only: Windows has no sshd to
//! stand up this way, and the socket forward is a Unix socket.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use lynxrdp_ssh::known_hosts::KnownHosts;
use lynxrdp_ssh::{Cancel, HostKeyQuestion, Prompter, Remote, Session, Target, Zeroizing};

const TIMEOUT: Duration = Duration::from_secs(20);

fn required() -> bool {
    std::env::var_os("LYNXRDP_REQUIRE_E2E").is_some()
}

macro_rules! skip {
    ($($why:tt)*) => {{
        let why = format!($($why)*);
        if required() {
            panic!("LYNXRDP_REQUIRE_E2E is set, but {why}");
        }
        eprintln!("SKIP: {why}");
        return;
    }};
}

fn find(program: &str) -> Option<PathBuf> {
    let candidates = [
        "/usr/sbin",
        "/usr/bin",
        "/bin",
        "/usr/local/sbin",
        "/opt/homebrew/sbin",
    ];
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .chain(candidates.iter().map(PathBuf::from))
        .map(|d| d.join(program))
        .find(|p| p.is_file())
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

fn keygen(path: &Path, kind: &str, passphrase: &str) -> bool {
    let mut cmd = Command::new(find("ssh-keygen").unwrap());
    cmd.args(["-q", "-t", kind, "-N", passphrase, "-f"])
        .arg(path);
    if kind == "rsa" {
        cmd.args(["-b", "2048"]);
    }
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

/// One private sshd at a time. Each picks its port by binding port 0 and
/// letting it go, and with several starting at once one can be handed
/// another's, or refuse a connection while another is starting: a test then
/// fails for nothing it tests.
static TURN: Mutex<()> = Mutex::new(());

/// A private sshd on loopback, allowing this user in with the generated keys.
struct Sshd {
    child: Child,
    port: u16,
    dir: tempfile::TempDir,
    /// Held until the sshd is gone: see [`TURN`].
    _turn: MutexGuard<'static, ()>,
}

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Sshd {
    fn start(user_keys: &[(&str, &str)]) -> Result<Self, String> {
        let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let sshd = find("sshd").ok_or("sshd is not installed")?;
        if find("ssh-keygen").is_none() {
            return Err("ssh-keygen is not installed".into());
        }
        // sshd needs its compiled-in privilege separation directory on Linux.
        let _ = std::fs::create_dir_all("/run/sshd");
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        if !keygen(&d.join("host_ed25519"), "ed25519", "") {
            return Err("ssh-keygen failed".into());
        }
        let mut authorized = String::new();
        for (name, passphrase) in user_keys {
            let kind = name.trim_start_matches("id_").split('_').next().unwrap();
            if !keygen(&d.join(name), kind, passphrase) {
                return Err(format!("ssh-keygen could not make a {kind} key"));
            }
            authorized += &std::fs::read_to_string(d.join(format!("{name}.pub"))).unwrap();
        }
        // The .pub files go, so the client has to find each key's public
        // half the way it would for a key with none beside it.
        for (name, _) in user_keys {
            std::fs::remove_file(d.join(format!("{name}.pub"))).unwrap();
        }
        let ak = d.join("authorized_keys");
        std::fs::write(&ak, authorized).unwrap();
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let cfg = d.join("sshd_config");
        std::fs::write(
            &cfg,
            format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {hk}\nPidFile {pid}\n\
                 AuthorizedKeysFile {ak}\nPasswordAuthentication no\n\
                 KbdInteractiveAuthentication no\nPubkeyAuthentication yes\nUsePAM no\n\
                 AllowUsers {user}\nStrictModes no\nAllowTcpForwarding yes\n\
                 AllowStreamLocalForwarding yes\nLogLevel ERROR\n",
                hk = d.join("host_ed25519").display(),
                pid = d.join("sshd.pid").display(),
                ak = ak.display(),
                user = current_user(),
            ),
        )
        .unwrap();
        let child = Command::new(&sshd)
            .args(["-D", "-e", "-f"])
            .arg(&cfg)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("sshd would not start: {e}"))?;
        let sshd = Self {
            child,
            port,
            dir,
            _turn: turn,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            if Instant::now() > deadline {
                return Err("a private sshd did not start listening".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(sshd)
    }

    fn key(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// A target for this sshd using exactly the one key file.
    fn target(&self, home: &Path, key: &str) -> Target {
        let mut target = Target::new("127.0.0.1");
        target.port = Some(self.port);
        target.user = Some(current_user());
        target.read_config = false;
        target.use_agent = false;
        target.home = Some(home.to_path_buf());
        target.known_hosts = Some(KnownHosts {
            user_files: vec![home.join("known_hosts")],
            global_files: vec![],
        });
        target
            .options
            .add(&format!("IdentityFile={}", self.key(key).display()))
            .unwrap();
        target.options.add("IdentitiesOnly=yes").unwrap();
        target
    }
}

/// Trusts the host and knows one passphrase.
struct User(Option<&'static str>);

impl Prompter for User {
    fn secret(&self, _prompt: &str, _echo: bool) -> Option<Zeroizing<String>> {
        self.0.map(|p| Zeroizing::new(p.to_string()))
    }

    fn confirm_host_key(&self, _: &HostKeyQuestion) -> bool {
        true
    }
}

/// Echoes one line on each connection to a TCP port.
fn tcp_echo() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut line = String::new();
                let mut r = BufReader::new(conn.try_clone().unwrap());
                if r.read_line(&mut line).is_ok() {
                    let _ = (&conn).write_all(line.as_bytes());
                }
            });
        }
    });
    port
}

fn roundtrip(stream: &mut lynxrdp_ssh::ChannelStream, text: &str) -> String {
    stream.write_all(format!("{text}\n").as_bytes()).unwrap();
    let mut got = vec![0u8; text.len() + 1];
    stream.read_exact(&mut got).unwrap();
    String::from_utf8(got).unwrap()
}

#[test]
fn every_key_type_logs_in_and_forwards() {
    let keys = [
        ("id_ed25519", ""),
        ("id_ecdsa", ""),
        ("id_rsa", ""),
        ("id_ed25519_locked", "open sesame"),
    ];
    let sshd = match Sshd::start(&keys) {
        Ok(s) => s,
        Err(why) => skip!("{why}"),
    };
    let echo = tcp_echo();
    let home = tempfile::tempdir().unwrap();
    for (name, passphrase) in keys {
        let target = sshd.target(home.path(), name);
        let user = Arc::new(User((!passphrase.is_empty()).then_some(passphrase)));
        let session = Session::connect(&target, user, &Cancel::new(), TIMEOUT)
            .unwrap_or_else(|e| panic!("{name}: {e:#}"));
        let mut stream = session
            .forward(&Remote::Tcp {
                host: "127.0.0.1".into(),
                port: echo,
            })
            .unwrap_or_else(|e| panic!("{name}: {e:#}"));
        assert_eq!(roundtrip(&mut stream, name), format!("{name}\n"));
    }
    let known = std::fs::read_to_string(home.path().join("known_hosts")).unwrap();
    assert_eq!(
        known.lines().count(),
        1,
        "the host was recorded once: {known}"
    );
}

#[test]
fn a_forward_is_an_async_stream_from_another_runtime() {
    // VNC's client is async and runs on a runtime of its own: the channel is
    // pumped by the connection's runtime, and read and written from there.
    let sshd = match Sshd::start(&[("id_ed25519", "")]) {
        Ok(s) => s,
        Err(why) => skip!("{why}"),
    };
    let echo = tcp_echo();
    let home = tempfile::tempdir().unwrap();
    let target = sshd.target(home.path(), "id_ed25519");
    let session = Session::connect(&target, Arc::new(User(None)), &Cancel::new(), TIMEOUT).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let echoed = runtime.block_on(async {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let remote = Remote::Tcp {
            host: "127.0.0.1".into(),
            port: echo,
        };
        let mut stream = session.forward_stream(&remote).await.unwrap();
        stream.write_all(b"async\n").await.unwrap();
        let mut got = [0u8; 6];
        stream.read_exact(&mut got).await.unwrap();
        got
    });
    assert_eq!(&echoed, b"async\n");
}

#[test]
fn a_unix_socket_forward_and_a_remote_command() {
    let sshd = match Sshd::start(&[("id_ed25519", "")]) {
        Ok(s) => s,
        Err(why) => skip!("{why}"),
    };
    let home = tempfile::tempdir().unwrap();
    let target = sshd.target(home.path(), "id_ed25519");
    let session = Session::connect(&target, Arc::new(User(None)), &Cancel::new(), TIMEOUT).unwrap();

    let out = session
        .exec(
            "echo hello from $(basename $SHELL); echo oops >&2; exit 7",
            TIMEOUT,
        )
        .unwrap();
    assert_eq!(out.status, Some(7), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).starts_with("hello from "),
        "{out:?}"
    );
    assert_eq!(out.stderr, b"oops\n");

    // A short path: a socket's is limited to about a hundred bytes.
    let sock_dir = tempfile::Builder::new()
        .prefix("lx")
        .tempdir_in("/tmp")
        .unwrap();
    let sock = sock_dir.path().join("s");
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        if let Ok((conn, _)) = listener.accept() {
            let mut line = String::new();
            let mut r = BufReader::new(conn.try_clone().unwrap());
            if r.read_line(&mut line).is_ok() {
                let _ = (&conn).write_all(line.as_bytes());
            }
        }
    });
    let mut stream = session
        .forward(&Remote::Socket(sock.display().to_string()))
        .unwrap();
    assert_eq!(roundtrip(&mut stream, "over a socket"), "over a socket\n");
}

/// A relay between stdin/stdout and a TCP connection, which is all a
/// ProxyCommand is. Python, because CI requires it anyway and `nc` comes in
/// incompatible flavours.
const RELAY: &str = r#"
import os, socket, sys, threading
s = socket.create_connection((sys.argv[1], int(sys.argv[2])))
def up():
    while True:
        d = os.read(0, 65536)
        if not d:
            break
        s.sendall(d)
    s.shutdown(socket.SHUT_WR)
threading.Thread(target=up, daemon=True).start()
while True:
    d = s.recv(65536)
    if not d:
        break
    os.write(1, d)
"#;

#[test]
fn a_proxy_command_carries_the_connection() {
    let Some(python) = find("python3") else {
        skip!("python3 is not installed");
    };
    let sshd = match Sshd::start(&[("id_ed25519", "")]) {
        Ok(s) => s,
        Err(why) => skip!("{why}"),
    };
    let home = tempfile::tempdir().unwrap();
    let relay = home.path().join("relay.py");
    std::fs::write(&relay, RELAY).unwrap();
    let mut target = sshd.target(home.path(), "id_ed25519");
    // Through the relay to the real address: the host name the target is
    // filed under stays what the user gave, so known_hosts is unaffected.
    target
        .options
        .add(&format!(
            "ProxyCommand={} {} %h %p",
            python.display(),
            relay.display()
        ))
        .unwrap();
    let session = Session::connect(&target, Arc::new(User(None)), &Cancel::new(), TIMEOUT)
        .unwrap_or_else(|e| panic!("{e:#}"));
    let out = session.exec("echo through the proxy", TIMEOUT).unwrap();
    assert_eq!(out.stdout, b"through the proxy\n");
}
