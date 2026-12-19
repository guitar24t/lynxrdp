//! A terminal over SSH through `Remote` and `Dialer`, as the session window
//! uses it, against a private OpenSSH server: keys typed reach the shell
//! and its output the screen, a resize reaches its terminal, and an rterm
//! session chosen once is attached to again on reconnecting, without
//! asking -- in an rterm directory of the test's own.
#![cfg(unix)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lynxrdp_core::connection::ClientEvent;
use lynxrdp_core::remote::{Dialer, Remote};
use lynxrdp_core::terminal::{Program, TerminalDialer};
use lynxrdp_proto::{keysym, Message};
use lynxrdp_ssh::{HostKeyQuestion, Prompter, Zeroizing};
use lynxrdp_test_sshd::{find, skip, Sshd};

/// Trusts the host and, asked to choose, takes the first choice.
struct Picks {
    chosen: AtomicUsize,
}

impl Prompter for Picks {
    fn secret(&self, _: &str, _: bool) -> Option<Zeroizing<String>> {
        None
    }
    fn confirm_host_key(&self, _: &HostKeyQuestion) -> bool {
        true
    }
    fn choose(&self, _question: &str, choices: &[String]) -> Option<usize> {
        self.chosen.fetch_add(1, Ordering::SeqCst);
        assert!(choices[0].starts_with("New session (main)"), "{choices:?}");
        Some(0)
    }
}

fn type_line(remote: &Remote, line: &str) {
    for c in line.chars() {
        let ks = keysym::keysym_from_char(c);
        remote.key(None, ks, true).unwrap();
        remote.key(None, ks, false).unwrap();
    }
    remote.key(None, keysym::RETURN, true).unwrap();
    remote.key(None, keysym::RETURN, false).unwrap();
}

/// Take events until the screen shows `want`.
fn shows(remote: &mut Remote, want: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        let _ = remote.poll_event(Duration::from_millis(100));
        if remote.terminal().unwrap().screen_text().contains(want) {
            return true;
        }
    }
    false
}

/// The reason the terminal closed, once it does.
fn ended(remote: &mut Remote) -> Option<String> {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Ok(Some(ClientEvent::Disconnected(why))) =
            remote.poll_event(Duration::from_millis(100))
        {
            return Some(why);
        }
    }
    None
}

fn dialer(sshd: &Sshd, home: &std::path::Path, program: Program, prompter: Arc<Picks>) -> Dialer {
    Dialer::Terminal(Box::new(TerminalDialer {
        target: Box::new(sshd.target(home)),
        prompter,
        program,
        font_points: 13.0,
        timeout: Duration::from_secs(20),
    }))
}

#[test]
fn a_shell_types_draws_and_follows_the_window() {
    let sshd = match Sshd::start() {
        Ok(sshd) => sshd,
        Err(why) => return skip(&why),
    };
    let home = tempfile::tempdir().unwrap();
    let picks = Arc::new(Picks {
        chosen: AtomicUsize::new(0),
    });
    let mut dialer = dialer(&sshd, home.path(), Program::Shell, picks);
    let mut remote = dialer.dial(None).expect("a terminal");
    assert!(remote.is_terminal());
    let (w, h) = remote.size();
    assert!(w > 0 && h > 0);
    type_line(&remote, "echo hello-$((40+2))");
    assert!(
        shows(&mut remote, "hello-42"),
        "{}",
        remote.terminal().unwrap().screen_text()
    );

    // The window is now this size: the shell's terminal follows.
    remote
        .send(&Message::ResizeRequest {
            width: 640,
            height: 400,
        })
        .unwrap();
    let (cols, rows) = remote.terminal().unwrap().grid();
    type_line(&remote, "stty size");
    assert!(
        shows(&mut remote, &format!("{rows} {cols}")),
        "{rows}x{cols}: {}",
        remote.terminal().unwrap().screen_text()
    );
    assert_eq!(remote.size(), (640, 400));

    type_line(&remote, "exit 3");
    assert_eq!(
        ended(&mut remote).as_deref(),
        Some("Terminal closed: the shell ended with status 3.")
    );
}

#[test]
fn an_rterm_session_chosen_once_is_attached_again_on_reconnecting() {
    let Some(path) = find("rterm") else {
        return skip("rterm is not installed");
    };
    let sshd = match Sshd::start() {
        Ok(sshd) => sshd,
        Err(why) => return skip(&why),
    };
    let home = tempfile::tempdir().unwrap();
    let sockets = tempfile::tempdir().unwrap();
    let rterm = lynxrdp_rterm::Rterm::with_command(format!(
        "RTERM_SOCKET_DIR={} {}",
        lynxrdp_rterm::shell_join(&[sockets.path().display().to_string()]),
        lynxrdp_rterm::shell_join(&[path.display().to_string()]),
    ));
    let picks = Arc::new(Picks {
        chosen: AtomicUsize::new(0),
    });
    let program = Program::Rterm {
        rterm: rterm.clone(),
        session: None,
    };
    let mut dialer = dialer(&sshd, home.path(), program, picks.clone());
    let mut remote = dialer.dial(None).expect("attached");
    assert_eq!(remote.info().server_name, "127.0.0.1 — rterm main");
    std::thread::sleep(Duration::from_secs(1));
    type_line(&remote, "echo marker-$((6*7))");
    assert!(shows(&mut remote, "marker-42"));
    // Detached, as Ctrl-\\ does: the window is told the program ended,
    // which it does not reconnect, and says the session goes on.
    remote.key(None, keysym::CONTROL_L, true).unwrap();
    remote.key(None, u32::from(b'\\'), true).unwrap();
    remote.key(None, u32::from(b'\\'), false).unwrap();
    remote.key(None, keysym::CONTROL_L, false).unwrap();
    let why = ended(&mut remote).expect("detached");
    assert!(lynxrdp_core::terminal::program_ended(&why), "{why}");
    assert!(
        why.contains("detached from the rterm session main"),
        "{why}"
    );

    // Again: the same session, not asked about, its screen as it was.
    let mut again = dialer.dial(None).expect("attached again");
    assert_eq!(picks.chosen.load(Ordering::SeqCst), 1, "asked once");
    assert!(
        shows(&mut again, "marker-42"),
        "{}",
        again.terminal().unwrap().screen_text()
    );
    again.disconnect("bye");

    // The session is the test's: end it.
    let killed = std::process::Command::new(&path)
        .args(["kill", "main"])
        .env("RTERM_SOCKET_DIR", sockets.path())
        .status()
        .unwrap();
    assert!(killed.success());
}
