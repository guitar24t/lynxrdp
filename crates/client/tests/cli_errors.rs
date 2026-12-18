//! What the command line says when it cannot connect, from the real binary.
//!
//! The error is all a user has to go on -- and for a session the connection
//! manager started, it is what the manager shows -- so it has to name what
//! went wrong rather than say "failed". Unix only, as the stderr capture of a
//! Windows GUI-subsystem binary is its own question.
#![cfg(unix)]

use std::net::TcpListener;
use std::process::{Command, Stdio};

/// Run the client with an empty home, so nobody's ~/.ssh/config or keys can
/// change what happens, and with no window to ask in.
fn lynxrdp(args: &[&str]) -> (bool, String) {
    let home = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_lynxrdp"))
        .args(args)
        .env("HOME", home.path())
        .env_remove("SSH_AUTH_SOCK")
        .env_remove("LYNXRDP_GUI_ASKPASS")
        .env_remove("LYNXRDP_ASKPASS")
        .env("RUST_LOG", "off")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn an_unreachable_server_is_named_in_the_error() {
    // A port that was free a moment ago, and so refuses.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (ok, stderr) = lynxrdp(&[
        "--tunnel-timeout",
        "5",
        "-p",
        &port.to_string(),
        "me@127.0.0.1",
    ]);
    assert!(!ok);
    assert!(
        stderr
            .lines()
            .any(|l| l.starts_with("lynxrdp:") && l.contains(&format!("127.0.0.1:{port}"))),
        "{stderr}"
    );
}

#[test]
fn an_option_the_client_cannot_honour_is_refused_before_connecting() {
    let (ok, stderr) = lynxrdp(&["-o", "ForwardAgent=yes", "me@192.0.2.1"]);
    assert!(!ok);
    assert!(stderr.contains("\"ForwardAgent\""), "{stderr}");
    assert!(stderr.contains("not supported"), "{stderr}");
}

#[test]
fn the_retired_ssh_flags_say_why() {
    let (ok, stderr) = lynxrdp(&["--ssh", "/usr/bin/ssh", "me@192.0.2.1"]);
    assert!(!ok);
    assert!(stderr.contains("built-in SSH client"), "{stderr}");
    let (ok, stderr) = lynxrdp(&["--local-port", "5000", "me@192.0.2.1"]);
    assert!(!ok);
    assert!(
        stderr.contains("--local-port is no longer used"),
        "{stderr}"
    );
}
