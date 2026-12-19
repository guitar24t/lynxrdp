//! Asking the user things, without this crate knowing how.
//!
//! The desktop asks in an egui overlay, the command line on the terminal, the
//! iOS app in a sheet. Each implements [`Prompter`]. Every method blocks until
//! the user answers, and is always called off the async runtime (on a blocking
//! thread), so an implementation is free to wait on its UI.
//!
//! None of them stores anything. A passphrase is handed back once, held in
//! [`Zeroizing`] memory, and wiped when it has been used.

use zeroize::Zeroizing;

/// The question asked about a host that is not in `known_hosts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostKeyQuestion {
    /// The host as it will be recorded: the `HostKeyAlias`, or the host name.
    pub host: String,
    pub port: u16,
    /// The key type, `ssh-ed25519` and the like.
    pub algorithm: String,
    /// `SHA256:...`, as `ssh-keygen -l` prints it.
    pub fingerprint: String,
}

impl HostKeyQuestion {
    /// The question in OpenSSH's words, for a prompter that wants them.
    pub fn text(&self) -> String {
        let host = if self.port == 22 {
            self.host.clone()
        } else {
            format!("[{}]:{}", self.host, self.port)
        };
        format!(
            "The authenticity of host '{host}' can't be established.\n\
             {} key fingerprint is {}.\n\
             Are you sure you want to continue connecting?",
            self.algorithm, self.fingerprint
        )
    }
}

/// The user, as far as SSH is concerned.
pub trait Prompter: Send + Sync {
    /// Something to type: a key's passphrase, a password, a one-time code.
    /// `echo` says whether what is typed may be shown (a one-time code may; a
    /// password may not). `None` means the user cancelled.
    fn secret(&self, prompt: &str, echo: bool) -> Option<Zeroizing<String>>;

    /// Whether to trust a host seen for the first time. `true` records it.
    fn confirm_host_key(&self, question: &HostKeyQuestion) -> bool;

    /// A yes-or-no question in words of the caller's own, such as whether to
    /// trust a Windows computer's Remote Desktop certificate. The default
    /// says no, which cancels whatever asked: a prompter that cannot ask is
    /// one that must not agree.
    fn confirm(&self, text: &str) -> bool {
        let _ = text;
        false
    }

    /// Pick one of `choices`, which `question` explains: the index chosen,
    /// or `None` to cancel. The default cannot ask, and so cancels -- as
    /// [`Prompter::confirm`] says no.
    fn choose(&self, question: &str, choices: &[String]) -> Option<usize> {
        let _ = (question, choices);
        None
    }

    /// Text the server wants shown: a pre-login banner, or the instructions
    /// that come with keyboard-interactive prompts. Ignoring it is allowed.
    fn show(&self, text: &str) {
        let _ = text;
    }
}

/// A prompter that answers nothing and trusts nobody: for connections that
/// must succeed on keys and known hosts alone (tests, and any caller with no
/// user to ask).
#[derive(Clone, Copy, Debug, Default)]
pub struct NoPrompts;

impl Prompter for NoPrompts {
    fn secret(&self, _prompt: &str, _echo: bool) -> Option<Zeroizing<String>> {
        None
    }

    fn confirm_host_key(&self, _question: &HostKeyQuestion) -> bool {
        false
    }
}
