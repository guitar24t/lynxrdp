//! VNC through SSH: the session in a channel of a real OpenSSH server's,
//! to a VNC server only the SSH server's side can reach.
//!
//! Skipped unless `sshd` and `ssh-keygen` are installed and a private sshd
//! will start as this user -- unless `LYNXRDP_REQUIRE_E2E` is set, which
//! makes any of that missing a failure, as `crates/ssh/tests/openssh.rs`.
#![cfg(unix)]

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lynxrdp_ssh::known_hosts::KnownHosts;
use lynxrdp_ssh::{HostKeyQuestion, Prompter, Target};
use lynxrdp_vnc::{
    PasswordAnswer, PasswordQuestionAnswer, Questions, Via, VncClient, VncEvent, VncTarget,
};
use lynxrdp_vnc_testserver::{Observed, Options, Server};
use zeroize::Zeroizing;

fn required() -> bool {
    std::env::var_os("LYNXRDP_REQUIRE_E2E").is_some()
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

/// A private sshd on loopback, letting this user in with one key.
struct Sshd {
    child: Child,
    port: u16,
    dir: tempfile::TempDir,
}

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Sshd {
    fn start() -> Result<Self, String> {
        let sshd = find("sshd").ok_or("sshd is not installed")?;
        let keygen = find("ssh-keygen").ok_or("ssh-keygen is not installed")?;
        let _ = std::fs::create_dir_all("/run/sshd");
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        for name in ["host_ed25519", "id_ed25519"] {
            let made = Command::new(&keygen)
                .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                .arg(d.join(name))
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !made {
                return Err("ssh-keygen failed".into());
            }
        }
        let authorized = d.join("authorized_keys");
        std::fs::copy(d.join("id_ed25519.pub"), &authorized).unwrap();
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let config = d.join("sshd_config");
        std::fs::write(
            &config,
            format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {host}\nPidFile {pid}\n\
                 AuthorizedKeysFile {authorized}\nPasswordAuthentication no\n\
                 KbdInteractiveAuthentication no\nPubkeyAuthentication yes\nUsePAM no\n\
                 AllowUsers {user}\nStrictModes no\nAllowTcpForwarding yes\nLogLevel ERROR\n",
                host = d.join("host_ed25519").display(),
                pid = d.join("sshd.pid").display(),
                authorized = authorized.display(),
                user = current_user(),
            ),
        )
        .unwrap();
        let child = Command::new(&sshd)
            .args(["-D", "-e", "-f"])
            .arg(&config)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("sshd would not start: {e}"))?;
        let sshd = Self { child, port, dir };
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            if Instant::now() > deadline {
                return Err("a private sshd did not start listening".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(sshd)
    }

    fn target(&self, home: &Path) -> Target {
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
        let key = self.dir.path().join("id_ed25519");
        target
            .options
            .add(&format!("IdentityFile={}", key.display()))
            .unwrap();
        target.options.add("IdentitiesOnly=yes").unwrap();
        target
    }
}

/// Trusts the SSH host, which is new.
struct Trusting;

impl Prompter for Trusting {
    fn secret(&self, _prompt: &str, _echo: bool) -> Option<Zeroizing<String>> {
        None
    }
    fn confirm_host_key(&self, _: &HostKeyQuestion) -> bool {
        true
    }
}

/// Knows the VNC password.
struct Password;

impl Questions for Password {
    fn password(&self, _: &str, account: Option<&str>, _: bool) -> Option<PasswordQuestionAnswer> {
        Some(PasswordQuestionAnswer {
            account: account.map(str::to_string),
            answer: PasswordAnswer {
                password: Zeroizing::new("pass".into()),
                remember: false,
            },
        })
    }
}

#[test]
fn a_session_runs_through_ssh() {
    let sshd = match Sshd::start() {
        Ok(sshd) => sshd,
        Err(why) if required() => panic!("LYNXRDP_REQUIRE_E2E is set, but {why}"),
        Err(why) => return eprintln!("SKIP: {why}"),
    };
    let server = Server::start(Options::default()).unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut target = VncTarget::new("127.0.0.1");
    target.port = server.addr().port();
    target.timeout = Duration::from_secs(20);
    target.via = Via::Ssh {
        target: Box::new(sshd.target(home.path())),
        prompter: Arc::new(Trusting),
    };
    assert!(target.endpoint().ends_with("through 127.0.0.1"));
    let mut client = VncClient::connect(target, Arc::new(Password), None).expect("connect");
    assert_eq!(client.size(), (1024, 768));
    assert!(server
        .wait_for(Duration::from_secs(10), |o| matches!(
            o,
            Observed::SignedIn { .. }
        ))
        .is_some());
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut frames = 0;
    while frames < 5 && Instant::now() < deadline {
        if let Some(VncEvent::Frame { .. }) = client.poll_event(Duration::from_millis(100)) {
            frames += 1;
        }
    }
    assert!(frames >= 5, "pictures arrive through the channel");
    let known = std::fs::read_to_string(home.path().join("known_hosts")).unwrap();
    assert_eq!(
        known.lines().count(),
        1,
        "the SSH host key was checked and kept"
    );
}
