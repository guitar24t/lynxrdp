//! Who the built-in SSH client asks, in this process.
//!
//! Three answers, picked once per connection by [`prompter`]:
//!
//! * A broker in this process ([`crate::askpass::broker`], macOS): the
//!   question is shown in the connection manager's window.
//! * A process the connection manager started (Windows, Linux): the question
//!   is put by this binary run as a helper, which opens one small window of
//!   its own -- see [`crate::askpass`] for why it cannot be this process.
//! * Anything else, a session or a `send`/`get`/`sessions` typed at a
//!   terminal: the question is asked on that terminal, a passphrase without
//!   echo.
//!
//! None of them stores an answer, and each answer is held in zeroizing memory
//! from the moment it reaches this process.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use lynxrdp_ssh::{HostKeyQuestion, Prompter, Zeroizing};

use crate::askpass::{self, Kind};

/// The prompter for an SSH connection made now, in this process.
pub fn prompter() -> Arc<dyn Prompter> {
    if let Some(broker) = askpass::broker::active() {
        return Arc::new(broker);
    }
    if askpass::wanted() {
        return Arc::new(WindowPrompter);
    }
    Arc::new(TerminalPrompter)
}

/// Asks by running this binary as the prompt helper.
#[derive(Clone, Copy, Debug, Default)]
pub struct WindowPrompter;

impl WindowPrompter {
    /// The helper invocation. Its environment gains the two markers and
    /// nothing else: no path, no file, nothing that would outlive the answer.
    fn command(exe: &Path, kind: Kind, prompt: &str) -> Command {
        let mut cmd = Command::new(exe);
        cmd.arg(prompt)
            .env(askpass::HELPER_MARKER, "1")
            .env(
                askpass::KIND_ENV,
                match kind {
                    Kind::Confirm => "confirm",
                    Kind::Secret => "secret",
                    Kind::Choose => "choose",
                },
            )
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        cmd
    }

    fn ask(kind: Kind, prompt: &str) -> Option<Zeroizing<String>> {
        let Some(exe) = crate::exe_path() else {
            log::warn!("cannot find this executable, so there is no window to ask in");
            return None;
        };
        let output = match Self::command(exe, kind, prompt).output() {
            Ok(o) => o,
            Err(e) => {
                log::warn!("could not open a window to ask for credentials: {e}");
                return None;
            }
        };
        let mut stdout = Zeroizing::new(output.stdout);
        if !output.status.success() {
            return None;
        }
        let mut text = String::from_utf8(std::mem::take(&mut *stdout)).ok()?;
        while text.ends_with(['\n', '\r']) {
            text.pop();
        }
        Some(Zeroizing::new(text))
    }
}

impl Prompter for WindowPrompter {
    fn secret(&self, prompt: &str, _echo: bool) -> Option<Zeroizing<String>> {
        Self::ask(Kind::Secret, prompt)
    }

    fn confirm_host_key(&self, question: &HostKeyQuestion) -> bool {
        self.confirm(&question.text())
    }

    fn confirm(&self, text: &str) -> bool {
        Self::ask(Kind::Confirm, text).is_some_and(|a| a.as_str() == "yes")
    }

    fn choose(&self, question: &str, choices: &[String]) -> Option<usize> {
        let answer = Self::ask(Kind::Choose, &askpass::choice_prompt(question, choices))?;
        answer
            .trim()
            .parse()
            .ok()
            .filter(|&i: &usize| i < choices.len())
    }

    fn show(&self, text: &str) {
        // A banner is information, not a question: it goes to the session's
        // log rather than into a window the user would have to dismiss on
        // every connection.
        log::info!("server banner: {text}");
    }
}

/// Asks on the controlling terminal.
#[derive(Clone, Copy, Debug, Default)]
pub struct TerminalPrompter;

impl Prompter for TerminalPrompter {
    fn secret(&self, prompt: &str, echo: bool) -> Option<Zeroizing<String>> {
        let prompt = with_space(prompt);
        if echo {
            terminal::read_line(&prompt).map(Zeroizing::new)
        } else {
            rpassword::prompt_password(prompt).ok().map(Zeroizing::new)
        }
    }

    fn confirm_host_key(&self, question: &HostKeyQuestion) -> bool {
        self.confirm(&question.text())
    }

    fn confirm(&self, text: &str) -> bool {
        // Only the word, as OpenSSH insists: "y" is too easy to type by
        // accident into a question this important.
        let mut prompt = format!("{text} (yes/no) ");
        for _ in 0..3 {
            match terminal::read_line(&prompt).as_deref().map(str::trim) {
                Some("yes") => return true,
                Some("no") | None => return false,
                Some(_) => prompt = "Please type 'yes' or 'no': ".to_string(),
            }
        }
        false
    }

    fn choose(&self, question: &str, choices: &[String]) -> Option<usize> {
        println!("{question}");
        for (i, choice) in choices.iter().enumerate() {
            println!("  {}  {choice}", i + 1);
        }
        let prompt = format!("Choose 1-{}: ", choices.len());
        for _ in 0..3 {
            let line = terminal::read_line(&prompt)?;
            match line.trim().parse::<usize>() {
                Ok(n) if (1..=choices.len()).contains(&n) => return Some(n - 1),
                _ => println!("Type a number from 1 to {}.", choices.len()),
            }
        }
        None
    }

    fn show(&self, text: &str) {
        eprintln!("{text}");
    }
}

/// A prompt ends in a space before the cursor, as the server may not have
/// put one there itself.
fn with_space(prompt: &str) -> String {
    if prompt.ends_with(char::is_whitespace) {
        prompt.to_string()
    } else {
        format!("{prompt} ")
    }
}

/// One line read from the terminal itself, so a redirected stdin cannot
/// answer a question meant for the person at the keyboard.
mod terminal {
    use std::io::{BufRead, BufReader, Write};

    #[cfg(windows)]
    const INPUT: &str = "CONIN$";
    #[cfg(windows)]
    const OUTPUT: &str = "CONOUT$";
    #[cfg(not(windows))]
    const INPUT: &str = "/dev/tty";
    #[cfg(not(windows))]
    const OUTPUT: &str = "/dev/tty";

    pub fn read_line(prompt: &str) -> Option<String> {
        let input = std::fs::OpenOptions::new().read(true).open(INPUT).ok()?;
        if let Ok(mut out) = std::fs::OpenOptions::new().write(true).open(OUTPUT) {
            let _ = out.write_all(prompt.as_bytes());
            let _ = out.flush();
        }
        let mut line = String::new();
        BufReader::new(input).read_line(&mut line).ok()?;
        if line.is_empty() {
            return None;
        }
        while line.ends_with(['\n', '\r']) {
            line.pop();
        }
        Some(line)
    }
}

/// Remote Desktop's questions, put through the same prompters as SSH's.
///
/// The certificate question is a yes-or-no question in its own words; the
/// password is a secret. Whether to remember the password is not asked here:
/// it is a setting of the saved connection ("Remember password"), so the
/// three prompt windows need no checkbox.
pub struct RdpQuestions {
    prompter: Arc<dyn Prompter>,
    remember: bool,
}

impl RdpQuestions {
    pub fn new(prompter: Arc<dyn Prompter>, remember: bool) -> Self {
        Self { prompter, remember }
    }
}

impl lynxrdp_rdp::Questions for RdpQuestions {
    fn password(
        &self,
        endpoint: &str,
        user: &str,
        retry: bool,
    ) -> Option<lynxrdp_rdp::PasswordQuestionAnswer> {
        let (user, asked) = if user.is_empty() {
            let typed = self.prompter.secret(
                &format!("User name for Windows Remote Desktop at {endpoint}:"),
                true,
            )?;
            (Some(typed.trim().to_string()), typed.trim().to_string())
        } else {
            (None, user.to_string())
        };
        let prompt = if retry {
            format!("Windows refused that password. Password for {asked} at {endpoint}:")
        } else {
            format!("Windows password for {asked} at {endpoint}:")
        };
        let password = self.prompter.secret(&prompt, false)?;
        Some(lynxrdp_rdp::PasswordQuestionAnswer {
            user,
            answer: lynxrdp_rdp::PasswordAnswer {
                password,
                remember: self.remember,
            },
        })
    }

    fn confirm_certificate(&self, details: &lynxrdp_rdp::CertificateDetails) -> bool {
        self.prompter.confirm(&certificate_question(details))
    }
}

/// A VNC server's questions: its password, and for a Mac the account,
/// asked through the same prompter as RdpQuestions. Whether to remember the
/// password is the saved connection's setting, as for Remote Desktop.
pub struct VncQuestions {
    prompter: Arc<dyn Prompter>,
    remember: bool,
}

impl VncQuestions {
    pub fn new(prompter: Arc<dyn Prompter>, remember: bool) -> Self {
        Self { prompter, remember }
    }
}

impl lynxrdp_vnc::Questions for VncQuestions {
    fn password(
        &self,
        endpoint: &str,
        account: Option<&str>,
        retry: bool,
    ) -> Option<lynxrdp_vnc::PasswordQuestionAnswer> {
        let account = match account.map(str::trim) {
            Some("") => {
                let typed = self.prompter.secret(
                    &format!("Your account name on the Mac at {endpoint}:"),
                    true,
                )?;
                Some(typed.trim().to_string())
            }
            other => other.map(str::to_string),
        };
        let prompt = match (&account, retry) {
            (Some(account), false) => format!("Password for {account} on the Mac at {endpoint}:"),
            (Some(account), true) => format!(
                "The Mac refused that account or password. Password for {account} at {endpoint}:"
            ),
            (None, false) => format!("VNC password for {endpoint}:"),
            (None, true) => format!("That VNC password was refused. VNC password for {endpoint}:"),
        };
        let password = self.prompter.secret(&prompt, false)?;
        Some(lynxrdp_vnc::PasswordQuestionAnswer {
            account,
            answer: lynxrdp_vnc::PasswordAnswer {
                password,
                remember: self.remember,
            },
        })
    }
}

/// The certificate question, in words a person can act on: what the
/// certificate is, and where on the computer to check it.
pub fn certificate_question(d: &lynxrdp_rdp::CertificateDetails) -> String {
    format!(
        "LynxRDP has not connected to the Windows computer at {} before, and nothing vouches \
         for its Remote Desktop certificate.\n\
         Issued to: {}\nIssued by: {}\nExpires: {}\n\
         SHA-256 fingerprint: {}\n\
         Thumbprint: {}\n\
         To check it, compare the thumbprint with the one Windows shows on that computer, in \
         Certificates (Local Computer) > Remote Desktop. Once trusted, a different certificate \
         is refused.\n\
         Trust this computer and connect? (yes/no)",
        d.endpoint, d.subject, d.issuer, d.not_after, d.fingerprint, d.thumbprint
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helper_is_told_its_question_and_nothing_else() {
        let cmd = WindowPrompter::command(Path::new("/opt/lynxrdp"), Kind::Confirm, "Trust it?");
        assert_eq!(cmd.get_program(), "/opt/lynxrdp");
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(args, ["Trust it?"]);
        // The rule this module is under, asserted where someone adding a
        // "remember me" would have to delete it: the helper learns the
        // question and its kind, and no path, file or other value.
        let env: Vec<_> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_str().unwrap(), v.and_then(|v| v.to_str())))
            .collect();
        assert_eq!(env.len(), 2, "{env:?}");
        assert!(env.contains(&(askpass::HELPER_MARKER, Some("1"))));
        assert!(env.contains(&(askpass::KIND_ENV, Some("confirm"))));
        let secret = WindowPrompter::command(Path::new("/opt/lynxrdp"), Kind::Secret, "Password:");
        assert!(secret
            .get_envs()
            .any(|(k, v)| k == askpass::KIND_ENV && v == Some("secret".as_ref())));
    }

    #[test]
    fn prompts_end_in_a_space() {
        assert_eq!(with_space("Password:"), "Password: ");
        assert_eq!(with_space("Code: "), "Code: ");
    }
}
