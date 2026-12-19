//! Terminals and rterm sessions over a real OpenSSH server: a shell in a
//! terminal of a given size, and rterm's sessions listed, attached to,
//! detached from and attached to again -- with rterm's sessions kept in a
//! directory of the test's own (`RTERM_SOCKET_DIR`), never the user's.
//!
//! Skipped without sshd, or for the rterm test without rterm -- unless
//! `LYNXRDP_REQUIRE_E2E` is set, as CI sets it.
#![cfg(unix)]

use std::time::{Duration, Instant};

use lynxrdp_rterm::{shell_join, ListError, Rterm};
use lynxrdp_ssh::{Cancel, PtyChannel, PtyEvent, Session};
use lynxrdp_test_sshd::{find, skip, trusting, Sshd};

const TIMEOUT: Duration = Duration::from_secs(20);

fn connect(sshd: &Sshd, home: &std::path::Path) -> Session {
    Session::connect(&sshd.target(home), trusting(), &Cancel::new(), TIMEOUT).expect("ssh")
}

/// The terminal's output until it shows `want`, or it ends. Whether it
/// showed it, and what it showed.
fn read_until(pty: &PtyChannel, want: &str) -> (bool, String) {
    let deadline = Instant::now() + TIMEOUT;
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        match pty.events().recv_timeout(Duration::from_millis(100)) {
            Ok(PtyEvent::Output(data)) => {
                seen.extend_from_slice(&data);
                if String::from_utf8_lossy(&seen).contains(want) {
                    return (true, String::from_utf8_lossy(&seen).into_owned());
                }
            }
            Ok(PtyEvent::Closed | PtyEvent::Lost) => break,
            Ok(_) | Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
    }
    (false, String::from_utf8_lossy(&seen).into_owned())
}

/// Every event until the channel closes.
fn until_closed(pty: &PtyChannel) -> Vec<PtyEvent> {
    let deadline = Instant::now() + TIMEOUT;
    let mut events = Vec::new();
    while Instant::now() < deadline {
        match pty.events().recv_timeout(Duration::from_millis(100)) {
            Ok(end @ (PtyEvent::Closed | PtyEvent::Lost)) => {
                events.push(end);
                break;
            }
            Ok(PtyEvent::Output(_)) => {}
            Ok(event) => events.push(event),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
    }
    events
}

#[test]
fn a_shell_in_a_terminal_follows_its_size_and_says_how_it_ended() {
    let sshd = match Sshd::start() {
        Ok(sshd) => sshd,
        Err(why) => return skip(&why),
    };
    let home = tempfile::tempdir().unwrap();
    let session = connect(&sshd, home.path());
    let pty = session
        .open_pty(None, "xterm-256color", 80, 24)
        .expect("a shell");
    pty.write(b"stty size\n").unwrap();
    let (seen, out) = read_until(&pty, "24 80");
    assert!(seen, "the terminal is 80x24: {out:?}");
    pty.resize(100, 30);
    // The resize goes ahead of what is typed after it.
    pty.write(b"stty size\n").unwrap();
    let (seen, out) = read_until(&pty, "30 100");
    assert!(seen, "and then 100x30: {out:?}");
    pty.write(b"exit 3\n").unwrap();
    assert_eq!(until_closed(&pty), [PtyEvent::Exited(3), PtyEvent::Closed]);
}

#[test]
fn a_host_without_rterm_says_so() {
    let sshd = match Sshd::start() {
        Ok(sshd) => sshd,
        Err(why) => return skip(&why),
    };
    let home = tempfile::tempdir().unwrap();
    let session = connect(&sshd, home.path());
    let error = Rterm::with_command("rterm-is-not-installed-here")
        .list(&session, TIMEOUT)
        .unwrap_err();
    assert_eq!(error, ListError::NotInstalled { windows: false });
    assert!(error.to_string().contains("install.sh"), "{error}");
}

#[test]
fn rterm_sessions_are_listed_attached_detached_and_attached_again() {
    let Some(path) = find("rterm") else {
        return skip("rterm is not installed");
    };
    let sshd = match Sshd::start() {
        Ok(sshd) => sshd,
        Err(why) => return skip(&why),
    };
    let home = tempfile::tempdir().unwrap();
    let session = connect(&sshd, home.path());
    // rterm by its path -- an SSH command's PATH may not reach it, as on a
    // Mac with Homebrew -- and its sessions in a directory of this test's.
    let sockets = tempfile::tempdir().unwrap();
    let mut rterm = Rterm::with_command(format!(
        "RTERM_SOCKET_DIR={} {}",
        shell_join(&[sockets.path().display().to_string()]),
        shell_join(&[path.display().to_string()]),
    ));
    assert_eq!(rterm.list(&session, TIMEOUT).unwrap(), []);

    let attach = rterm.attach_command("lynxtest", None);
    let pty = session
        .open_pty(Some(&attach), "xterm-256color", 80, 24)
        .expect("attaching");
    // Typed once the session's shell is there to read it.
    std::thread::sleep(Duration::from_secs(1));
    pty.write(b"echo marker-$((6*7))\n").unwrap();
    let (seen, out) = read_until(&pty, "marker-42");
    assert!(seen, "the shell ran it: {out:?}");
    // Ctrl-\ detaches, and rterm attach ends.
    pty.write(b"\x1c").unwrap();
    assert_eq!(until_closed(&pty).last(), Some(&PtyEvent::Closed));

    let listed = rterm.list(&session, TIMEOUT).unwrap();
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(
        (listed[0].name.as_str(), listed[0].status.as_str()),
        ("lynxtest", "detached")
    );

    // Back again: rterm puts the screen back as it was.
    let again = session
        .open_pty(Some(&attach), "xterm-256color", 80, 24)
        .expect("attaching again");
    let (seen, out) = read_until(&again, "marker-42");
    assert!(seen, "the screen came back: {out:?}");
    drop(again);

    let killed = session
        .exec(&format!("{} kill lynxtest", rterm.command()), TIMEOUT)
        .unwrap();
    assert_eq!(
        killed.status,
        Some(0),
        "{:?}",
        String::from_utf8_lossy(&killed.stderr)
    );
    let deadline = Instant::now() + TIMEOUT;
    while !rterm.list(&session, TIMEOUT).unwrap().is_empty() {
        assert!(Instant::now() < deadline, "the session went");
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn rterm_off_the_path_ssh_gives_is_found_where_it_is_usually_installed() {
    // Where CI's cargo and a Mac's Homebrew put it, neither of them on the
    // PATH sshd gives a command.
    let Some(installed) = find("rterm") else {
        return skip("rterm is not installed");
    };
    let sockets = tempfile::tempdir().unwrap();
    let dir = sockets.path().display().to_string();
    let sshd = match Sshd::start_with(&format!("SetEnv RTERM_SOCKET_DIR={dir}\n")) {
        Ok(sshd) => sshd,
        Err(why) => return skip(&why),
    };
    let home = tempfile::tempdir().unwrap();
    let session = connect(&sshd, home.path());
    // Nothing is run as plain `rterm` until the host is known to put it in
    // the test's own directory: the default one holds real sessions.
    let env = session.exec("echo \"$RTERM_SOCKET_DIR\"", TIMEOUT).unwrap();
    if String::from_utf8_lossy(&env.stdout).trim() != dir {
        return skip("this sshd does not take SetEnv");
    }
    let mut rterm = Rterm::default();
    let listed = rterm.list(&session, TIMEOUT).expect("found");
    assert!(listed.is_empty(), "the test's own directory: {listed:?}");
    eprintln!(
        "found as {} (installed at {})",
        rterm.command(),
        installed.display()
    );
}
