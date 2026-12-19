//! A private OpenSSH server on loopback, letting this user in with a key of
//! its own: the fixture for tests that need a real SSH server (VNC through
//! SSH, terminals, rterm).
//!
//! [`Sshd::start`] fails, with the reason, when `sshd` or `ssh-keygen` is
//! missing or will not start as this user; [`skip`] turns that into a
//! skipped test, or a failure when `LYNXRDP_REQUIRE_E2E` is set, as CI sets
//! it. One sshd runs at a time across a test binary's threads: each picks
//! its port by binding port 0 and letting go, and with several starting at
//! once one can be handed another's.
#![cfg(unix)]

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use lynxrdp_ssh::known_hosts::KnownHosts;
use lynxrdp_ssh::{HostKeyQuestion, Prompter, Target, Zeroizing};

static TURN: Mutex<()> = Mutex::new(());

/// Whether a missing dependency must fail rather than skip.
pub fn required() -> bool {
    std::env::var_os("LYNXRDP_REQUIRE_E2E").is_some()
}

/// Panic if the environment requires end-to-end tests, else print `why`
/// as a skip. Returns, for the caller to return.
pub fn skip(why: &str) {
    if required() {
        panic!("LYNXRDP_REQUIRE_E2E is set, but {why}");
    }
    eprintln!("SKIP: {why}");
}

/// `program` on the PATH or where systems keep their daemons and tools.
pub fn find(program: &str) -> Option<PathBuf> {
    let candidates = [
        "/usr/sbin",
        "/usr/bin",
        "/bin",
        "/usr/local/sbin",
        "/usr/local/bin",
        "/opt/homebrew/sbin",
        "/opt/homebrew/bin",
    ];
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .chain(candidates.iter().map(PathBuf::from))
        .map(|d| d.join(program))
        .find(|p| p.is_file())
}

/// This user's name, as sshd will be told to let in.
pub fn current_user() -> String {
    std::env::var("USER")
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| {
            String::from_utf8_lossy(&Command::new("id").arg("-un").output().unwrap().stdout)
                .trim()
                .to_string()
        })
}

/// A private sshd on loopback, gone when dropped.
pub struct Sshd {
    child: Child,
    port: u16,
    dir: tempfile::TempDir,
    _turn: MutexGuard<'static, ()>,
}

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Sshd {
    pub fn start() -> Result<Self, String> {
        Self::start_with("")
    }

    /// One with `extra` added to its configuration: `SetEnv` lines, say.
    pub fn start_with(extra: &str) -> Result<Self, String> {
        let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let sshd = find("sshd").ok_or("sshd is not installed")?;
        let keygen = find("ssh-keygen").ok_or("ssh-keygen is not installed")?;
        let _ = std::fs::create_dir_all("/run/sshd");
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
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
        std::fs::copy(d.join("id_ed25519.pub"), &authorized).map_err(|e| e.to_string())?;
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .map_err(|e| e.to_string())?
            .port();
        let config = d.join("sshd_config");
        std::fs::write(
            &config,
            format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {host}\nPidFile {pid}\n\
                 AuthorizedKeysFile {authorized}\nPasswordAuthentication no\n\
                 KbdInteractiveAuthentication no\nPubkeyAuthentication yes\nUsePAM no\n\
                 AllowUsers {user}\nStrictModes no\nAllowTcpForwarding yes\nLogLevel ERROR\n\
                 {extra}",
                host = d.join("host_ed25519").display(),
                pid = d.join("sshd.pid").display(),
                authorized = authorized.display(),
                user = current_user(),
            ),
        )
        .map_err(|e| e.to_string())?;
        let child = Command::new(&sshd)
            .args(["-D", "-e", "-f"])
            .arg(&config)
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

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The one key it lets in, in OpenSSH's format.
    pub fn private_key(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("id_ed25519")).expect("the key")
    }

    /// A target for this sshd with its one key, known_hosts in `home`.
    pub fn target(&self, home: &Path) -> Target {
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
            .expect("an option");
        target.options.add("IdentitiesOnly=yes").expect("an option");
        target
    }
}

/// Trusts the host, which is new, and has nothing to type.
pub struct Trusting;

impl Prompter for Trusting {
    fn secret(&self, _prompt: &str, _echo: bool) -> Option<Zeroizing<String>> {
        None
    }
    fn confirm_host_key(&self, _: &HostKeyQuestion) -> bool {
        true
    }
}

/// [`Trusting`], shared.
pub fn trusting() -> Arc<dyn Prompter> {
    Arc::new(Trusting)
}
