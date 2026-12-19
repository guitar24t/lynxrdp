//! LynxRDP's built-in SSH client.
//!
//! The client used to run the system `ssh` and connect to the local end of
//! its port forward. That cannot work on iOS, which does not let an app start
//! another program, or on Android, which ships no `ssh`; and one SSH
//! implementation on every platform is better than two that drift apart. So
//! this crate speaks SSH itself, on top of `russh`, and hands back an
//! in-process [`ChannelStream`]. There is no local listening socket at all,
//! which also closes the window in which another user of the same machine
//! could have reached the forward.
//!
//! What OpenSSH used to do for us, and this crate now owns:
//!
//! * **Host key verification** ([`known_hosts`]). A mistake there is a man in
//!   the middle of every session, so it is this crate's own code with its own
//!   tests, not a library default: a changed or revoked key is refused and
//!   never turned into a question, and a host is only ever added after the
//!   user has seen its fingerprint, or asked for `accept-new`.
//! * **Authentication**, in OpenSSH's order: the agent, then key files, then
//!   keyboard-interactive, then password. Every secret is asked for through a
//!   [`Prompter`], and nothing is ever written down.
//! * **Options** ([`options`], [`config`]): the subset of OpenSSH's that
//!   decides where a connection goes and whom it trusts, from a saved
//!   connection, the command line or `~/.ssh/config`. An option a user typed
//!   that is not implemented is refused by name rather than ignored.
//!
//! The rest of the client is built on threads, not async, so the API here is
//! synchronous and drives a small private tokio runtime.

mod auth;
pub mod config;
pub mod keys;
pub mod known_hosts;
pub mod options;
mod prompt;
mod pty;
mod runtime;
mod session;
mod stream;

pub use options::{Options, StrictHostKeyChecking};
pub use prompt::{HostKeyQuestion, NoPrompts, Prompter};
pub use pty::{PtyChannel, PtyEvent};
pub use session::{Cancel, ExecOutput, ForwardedStream, Remote, Session, Target};
pub use stream::ChannelStream;

/// Re-exported so a caller can hold keys in memory (the mobile app's) without
/// depending on russh itself.
pub use russh::keys::PrivateKey;
pub use zeroize::Zeroizing;

/// The user said no: declined a host key, or cancelled a password or code
/// prompt. Returned (inside `anyhow::Error`) so a caller can tell it from a
/// failure with `err.is::<Cancelled>()` and say nothing rather than report an
/// error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}
