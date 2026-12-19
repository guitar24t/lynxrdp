//! VNC through SSH: the session in a channel of a real OpenSSH server's,
//! to a VNC server only the SSH server's side can reach.
//!
//! Skipped unless `sshd` and `ssh-keygen` are installed and a private sshd
//! will start as this user -- unless `LYNXRDP_REQUIRE_E2E` is set, which
//! makes any of that missing a failure, as `crates/ssh/tests/openssh.rs`.
#![cfg(unix)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use lynxrdp_test_sshd::{skip, trusting, Sshd};
use lynxrdp_vnc::{
    PasswordAnswer, PasswordQuestionAnswer, Questions, Via, VncClient, VncEvent, VncTarget,
};
use lynxrdp_vnc_testserver::{Observed, Options, Server};
use zeroize::Zeroizing;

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
        Err(why) => return skip(&why),
    };
    let server = Server::start(Options::default()).unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut target = VncTarget::new("127.0.0.1");
    target.port = server.addr().port();
    target.timeout = Duration::from_secs(20);
    target.via = Via::Ssh {
        target: Box::new(sshd.target(home.path())),
        prompter: trusting(),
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
