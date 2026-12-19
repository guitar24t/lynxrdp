//! A terminal on a host over SSH, for the app's own terminal view to show:
//! the connection, a host's rterm sessions, and a program on a terminal
//! whose bytes go both ways. The emulator is the app's (SwiftTerm); this is
//! the part that is the same on every platform.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use lynxrdp_core::terminal::{Ending, PROGRAM_ENDED};
use lynxrdp_rterm::{ListError, Rterm};
use lynxrdp_ssh::{Cancel, Prompter, PtyChannel, PtyEvent, Session};

use crate::{
    init_logging, lock, target, AppQuestions, ConnectionSettings, Identity, MobileError, Questions,
    Result, CONNECT_TIMEOUT,
};

/// What `TERM` the program is told it is on: what SwiftTerm emulates.
pub const TERM: &str = "xterm-256color";

/// How much of the end of a program's output is kept, to read rterm's last
/// word from: "[rterm: session 'main' exited]" or "... detached from ...".
const TAIL: usize = 512;

/// A terminal's output and its end, delivered on a thread of the core's.
#[uniffi::export(with_foreign)]
pub trait TerminalEvents: Send + Sync {
    /// What the program wrote, for the terminal.
    fn output(&self, bytes: Vec<u8>);
    /// The terminal closed. `program_ended` says the program ended -- the
    /// shell exited, or rterm was detached from -- and so there is nothing
    /// to reconnect to unasked; otherwise the connection went, and an rterm
    /// session on it goes on.
    fn ended(&self, reason: String, program_ended: bool);
}

/// One of a host's rterm sessions.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct RtermSession {
    pub name: String,
    /// "attached" or "detached".
    pub status: String,
    /// How long it has run, as rterm says it: "3h", "2d4h".
    pub age: String,
    /// Columns by rows.
    pub size: String,
    /// What its program last called itself.
    pub title: String,
}

/// What a host's rterm has.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum RtermListing {
    /// Its sessions, and a name a new one could take.
    Sessions {
        sessions: Vec<RtermSession>,
        suggested: String,
    },
    /// rterm is not installed there: `message` says so, and how to install
    /// it.
    NotInstalled { message: String },
}

/// An SSH connection to a host, for a terminal on it.
#[derive(uniffi::Object)]
pub struct SshTerminal {
    session: Session,
    host: String,
    rterm: Mutex<Rterm>,
    pty: Mutex<Option<Arc<PtyChannel>>>,
    /// Set when the app closes the terminal: its end is not news then.
    closed: Arc<AtomicBool>,
}

#[uniffi::export]
impl SshTerminal {
    /// Connect and authenticate, asking `questions` whatever SSH needs to.
    /// Blocks; call it off the main thread. Opens nothing on the host yet.
    #[uniffi::constructor]
    pub fn connect(
        settings: ConnectionSettings,
        identity: Option<Identity>,
        questions: Arc<dyn Questions>,
    ) -> Result<Arc<Self>> {
        init_logging();
        let target = target(&settings, identity.as_ref())?;
        let prompter: Arc<dyn Prompter> = Arc::new(AppQuestions(questions));
        let session = Session::connect(&target, prompter, &Cancel::new(), CONNECT_TIMEOUT)?;
        Ok(Arc::new(Self {
            session,
            host: settings.host.trim().to_string(),
            rterm: Mutex::new(Rterm::default()),
            pty: Mutex::new(None),
            closed: Arc::new(AtomicBool::new(false)),
        }))
    }

    /// The host's rterm sessions. Blocks; off the main thread.
    pub fn rterm_sessions(&self) -> Result<RtermListing> {
        let listed = lock(&self.rterm).list(&self.session, CONNECT_TIMEOUT);
        match listed {
            Ok(sessions) => Ok(RtermListing::Sessions {
                suggested: lynxrdp_rterm::suggest_name(&sessions),
                sessions: sessions
                    .into_iter()
                    .map(|s| RtermSession {
                        name: s.name,
                        status: s.status,
                        age: s.age,
                        size: s.size,
                        title: s.title,
                    })
                    .collect(),
            }),
            Err(e @ ListError::NotInstalled { .. }) => Ok(RtermListing::NotInstalled {
                message: e.to_string(),
            }),
            Err(e) => Err(MobileError::Failed {
                message: e.to_string(),
            }),
        }
    }

    /// Open the account's shell on a terminal `cols` by `rows`.
    pub fn open_shell(&self, cols: u16, rows: u16, events: Arc<dyn TerminalEvents>) -> Result<()> {
        self.open(None, Ending::Shell, cols, rows, events)
    }

    /// Attach to the rterm session `name`, starting it if there is none.
    pub fn attach(
        &self,
        name: String,
        cols: u16,
        rows: u16,
        events: Arc<dyn TerminalEvents>,
    ) -> Result<()> {
        lynxrdp_rterm::validate_name(&name).map_err(|message| MobileError::Failed { message })?;
        let command = lock(&self.rterm).attach_command(&name, None);
        let ending = Ending::Rterm {
            name,
            host: self.host.clone(),
        };
        self.open(Some(&command), ending, cols, rows, events)
    }

    /// Bytes typed or pasted, for the program.
    pub fn write(&self, bytes: Vec<u8>) {
        if let Some(pty) = lock(&self.pty).as_ref() {
            let _ = pty.write(&bytes);
        }
    }

    /// The terminal is now `cols` by `rows`.
    pub fn resize(&self, cols: u16, rows: u16) {
        if let Some(pty) = lock(&self.pty).as_ref() {
            pty.resize(cols.max(1), rows.max(1));
        }
    }

    /// Hang up. An rterm session goes on running on the host.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        if let Some(pty) = lock(&self.pty).take() {
            pty.close();
        }
        self.session.close();
    }
}

impl SshTerminal {
    fn open(
        &self,
        command: Option<&str>,
        ending: Ending,
        cols: u16,
        rows: u16,
        events: Arc<dyn TerminalEvents>,
    ) -> Result<()> {
        let pty = Arc::new(
            self.session
                .open_pty(command, TERM, cols.max(1), rows.max(1))
                .map_err(MobileError::from)?,
        );
        *lock(&self.pty) = Some(Arc::clone(&pty));
        let closed = Arc::clone(&self.closed);
        std::thread::Builder::new()
            .name(String::from("lynxrdp-terminal"))
            .spawn(move || read(&pty, &ending, &closed, &*events))
            .map_err(|e| MobileError::Failed {
                message: format!("starting the terminal's thread: {e}"),
            })?;
        Ok(())
    }
}

impl Drop for SshTerminal {
    fn drop(&mut self) {
        self.close();
    }
}

/// The program's output to the app, until it ends; then why.
fn read(pty: &PtyChannel, ending: &Ending, closed: &AtomicBool, events: &dyn TerminalEvents) {
    let mut tail = Vec::new();
    let (mut status, mut refused, mut lost) = (None, false, false);
    while let Ok(event) = pty.events().recv() {
        match event {
            PtyEvent::Output(bytes) => {
                tail.extend_from_slice(&bytes);
                if tail.len() > TAIL {
                    tail.drain(..tail.len() - TAIL);
                }
                events.output(bytes);
            }
            PtyEvent::Exited(code) => status = Some(code),
            PtyEvent::Refused => refused = true,
            PtyEvent::Closed => break,
            PtyEvent::Lost => {
                lost = true;
                break;
            }
        }
    }
    if closed.load(Ordering::SeqCst) {
        return;
    }
    let (reason, program_ended) = if refused {
        (
            format!("{PROGRAM_ENDED}the host would not open a terminal."),
            true,
        )
    } else if lost {
        (String::from("The connection was lost."), false)
    } else {
        (ending.reason(status, &String::from_utf8_lossy(&tail)), true)
    };
    events.ended(reason, program_ended);
}

/// Why `name` cannot be an rterm session's name, if it cannot.
#[uniffi::export]
pub fn rterm_name_problem(name: String) -> Option<String> {
    lynxrdp_rterm::validate_name(name.trim()).err()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{Certificate, HostKey, PasswordReply, Protocol};
    use lynxrdp_test_sshd::{find, skip, Sshd};
    use std::time::{Duration, Instant};

    /// The app: trusts the new host, and keeps what the terminal says.
    #[derive(Default)]
    struct App {
        output: Mutex<Vec<u8>>,
        ended: Mutex<Option<(String, bool)>>,
    }

    impl Questions for App {
        fn secret(&self, _prompt: String, _echo: bool) -> Option<String> {
            None
        }
        fn confirm_host_key(&self, _question: HostKey) -> bool {
            true
        }
        fn show(&self, _text: String) {}
        fn confirm_certificate(&self, _certificate: Certificate) -> bool {
            false
        }
        fn password(
            &self,
            _endpoint: String,
            _user: String,
            _retry: bool,
        ) -> Option<PasswordReply> {
            None
        }
        fn vnc_password(
            &self,
            _endpoint: String,
            _account: Option<String>,
            _retry: bool,
        ) -> Option<PasswordReply> {
            None
        }
    }

    impl TerminalEvents for App {
        fn output(&self, bytes: Vec<u8>) {
            lock(&self.output).extend_from_slice(&bytes);
        }
        fn ended(&self, reason: String, program_ended: bool) {
            *lock(&self.ended) = Some((reason, program_ended));
        }
    }

    impl App {
        fn shows(&self, want: &str) -> bool {
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                if String::from_utf8_lossy(&lock(&self.output)).contains(want) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            false
        }

        fn ended(&self) -> Option<(String, bool)> {
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                if let Some(end) = lock(&self.ended).clone() {
                    return Some(end);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            None
        }
    }

    fn connect(sshd: &Sshd, known_hosts: &std::path::Path, app: &Arc<App>) -> Arc<SshTerminal> {
        let settings = ConnectionSettings {
            protocol: Protocol::Lynx,
            host: "127.0.0.1".into(),
            user: lynxrdp_test_sshd::current_user(),
            ssh_port: Some(sshd.port()),
            remote_port: None,
            ssh_options: Vec::new(),
            width: None,
            height: None,
            known_hosts_path: known_hosts.display().to_string(),
            rdp_port: None,
            password: None,
            scale: 100,
            sound: false,
            pins_path: String::new(),
            vnc_port: None,
            through_ssh: false,
        };
        let identity = Identity {
            private_key: sshd.private_key(),
            passphrase: None,
        };
        SshTerminal::connect(settings, Some(identity), app.clone()).expect("connected")
    }

    #[test]
    fn a_shell_runs_follows_its_size_and_says_it_ended() {
        let sshd = match Sshd::start() {
            Ok(sshd) => sshd,
            Err(why) => return skip(&why),
        };
        let dir = tempfile::tempdir().unwrap();
        let app = Arc::new(App::default());
        let terminal = connect(&sshd, &dir.path().join("known_hosts"), &app);
        terminal.open_shell(80, 24, app.clone()).unwrap();
        terminal.write(b"stty size\r".to_vec());
        assert!(
            app.shows("24 80"),
            "{}",
            String::from_utf8_lossy(&lock(&app.output))
        );
        terminal.resize(100, 30);
        terminal.write(b"stty size; exit 3\r".to_vec());
        assert!(app.shows("30 100"));
        assert_eq!(
            app.ended(),
            Some((
                String::from("Terminal closed: the shell ended with status 3."),
                true
            ))
        );
    }

    #[test]
    fn an_rterm_session_is_listed_attached_and_its_detach_is_final() {
        let Some(rterm) = find("rterm") else {
            return skip("rterm is not installed");
        };
        let sockets = tempfile::tempdir().unwrap();
        let dir = sockets.path().display().to_string();
        let sshd = match Sshd::start_with(&format!("SetEnv RTERM_SOCKET_DIR={dir}\n")) {
            Ok(sshd) => sshd,
            Err(why) => return skip(&why),
        };
        let home = tempfile::tempdir().unwrap();
        let app = Arc::new(App::default());
        let terminal = connect(&sshd, &home.path().join("known_hosts"), &app);
        // rterm by its path, in the test's own directory: never the real one.
        let check = terminal
            .session
            .exec("echo \"$RTERM_SOCKET_DIR\"", CONNECT_TIMEOUT)
            .unwrap();
        if String::from_utf8_lossy(&check.stdout).trim() != dir {
            return skip("this sshd does not take SetEnv");
        }
        *lock(&terminal.rterm) = Rterm::at_path(&rterm.display().to_string());
        assert_eq!(
            terminal.rterm_sessions().unwrap(),
            RtermListing::Sessions {
                sessions: Vec::new(),
                suggested: String::from("main")
            }
        );
        terminal.attach("main".into(), 80, 24, app.clone()).unwrap();
        std::thread::sleep(Duration::from_secs(1));
        terminal.write(b"echo marker-$((6*7))\r".to_vec());
        assert!(app.shows("marker-42"));
        let RtermListing::Sessions { sessions, .. } = terminal.rterm_sessions().unwrap() else {
            panic!("listed");
        };
        assert_eq!(sessions.len(), 1);
        assert_eq!(
            (sessions[0].name.as_str(), sessions[0].status.as_str()),
            ("main", "attached")
        );
        // Ctrl-\\ detaches: the program ended, as far as the app goes.
        terminal.write(vec![0x1c]);
        let (reason, program_ended) = app.ended().expect("detached");
        assert!(program_ended, "{reason}");
        assert!(
            reason.contains("detached from the rterm session main"),
            "{reason}"
        );
        let killed = std::process::Command::new(&rterm)
            .args(["kill", "main"])
            .env("RTERM_SOCKET_DIR", sockets.path())
            .status()
            .unwrap();
        assert!(killed.success());
    }

    #[test]
    fn a_session_name_is_checked_before_it_reaches_the_host() {
        assert_eq!(rterm_name_problem("main".into()), None);
        assert!(rterm_name_problem("a b".into()).is_some());
        assert!(rterm_name_problem("-rf".into()).is_some());
    }
}
