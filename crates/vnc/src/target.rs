//! What to connect to, and how to reach it.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context as _, Result};
use zeroize::Zeroizing;

/// VNC's port: display 0.
pub const DEFAULT_PORT: u16 = 5900;

/// How the server is reached.
#[derive(Clone)]
pub enum Via {
    /// A TCP connection of its own. Not encrypted: see SECURITY.md, "VNC".
    Direct,
    /// A channel of an SSH connection to `target`, encrypted and with the
    /// host key checked. The VNC host and port are then as the SSH server
    /// sees them: `127.0.0.1` for the computer itself, such as a Mac with
    /// Remote Login on.
    Ssh {
        target: Box<lynxrdp_ssh::Target>,
        prompter: Arc<dyn lynxrdp_ssh::Prompter>,
    },
}

impl std::fmt::Debug for Via {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Direct => f.write_str("Direct"),
            Self::Ssh { target, .. } => f.debug_struct("Ssh").field("target", target).finish(),
        }
    }
}

/// A VNC server to connect to.
#[derive(Clone)]
pub struct VncTarget {
    pub host: String,
    pub port: u16,
    /// The Mac account to sign in as. Empty: asked for, if the server is a
    /// Mac that wants one.
    pub account: String,
    /// The password, if already known (remembered, or reconnecting): used
    /// without asking. A wrong one is asked for again.
    pub password: Option<Zeroizing<String>>,
    pub via: Via,
    /// Bounds connecting and each step of signing in, not the time the user
    /// takes to answer.
    pub timeout: Duration,
    /// Share clipboard text both ways.
    pub clipboard: bool,
    /// The size to ask a server that can resize for once connected, in its
    /// pixels; zero keeps the server's.
    pub width: u32,
    pub height: u32,
}

/// Written out so that a password is never printed.
impl std::fmt::Debug for VncTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VncTarget")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("account", &self.account)
            .field("password", &self.password.as_ref().map(|_| "…"))
            .field("via", &self.via)
            .finish_non_exhaustive()
    }
}

impl VncTarget {
    pub fn new(host: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            port: DEFAULT_PORT,
            account: String::new(),
            password: None,
            via: Via::Direct,
            timeout: Duration::from_secs(15),
            clipboard: true,
            width: 0,
            height: 0,
        }
    }

    /// `host:port`, and through which SSH server, for messages and
    /// questions.
    pub fn endpoint(&self) -> String {
        let vnc = endpoint(&self.host, self.port);
        match &self.via {
            Via::Direct => vnc,
            Via::Ssh { target, .. } => format!("{vnc} through {}", target.host),
        }
    }
}

/// `host:port`, with an IPv6 address in brackets.
pub fn endpoint(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Read a VNC destination as VNC viewers take one: `[account@]host`, then
/// `::port`, or `:N` -- a display, port 5900 + N, for N under 100, and
/// otherwise a port -- or a `vnc://[account@]host[:port]` URL, whose `:N` is
/// always a port. An IPv6 address goes in brackets. Returns the account, if
/// any, the host and the port.
pub fn parse_destination(text: &str) -> Result<(Option<String>, String, u16)> {
    let text = text.trim();
    let (url, rest) = match text.strip_prefix("vnc://") {
        Some(rest) => (true, rest.trim_end_matches('/')),
        None => (false, text),
    };
    let (account, place) = match rest.rsplit_once('@') {
        Some((account, place)) => (Some(account.to_string()).filter(|a| !a.is_empty()), place),
        None => (None, rest),
    };
    let (host, tail) = if let Some(inner) = place.strip_prefix('[') {
        inner
            .split_once(']')
            .context("an IPv6 address in brackets needs its closing ]")?
    } else if let Some((host, _)) = place.split_once("::").filter(|(host, port)| {
        !host.contains(':') && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
    }) {
        (host, &place[host.len()..])
    } else if place.matches(':').count() == 1 {
        let (host, _) = place.split_once(':').expect("one colon");
        (host, &place[host.len()..])
    } else {
        // No port, or a bare IPv6 address.
        (place, "")
    };
    if host.is_empty() {
        bail!("no computer in {text:?}");
    }
    let number = |n: &str| {
        n.parse::<u16>()
            .with_context(|| format!("{n:?} in {text:?} is not a port or display number"))
    };
    let port = if tail.is_empty() {
        DEFAULT_PORT
    } else if let Some(port) = tail.strip_prefix("::") {
        number(port)?
    } else if let Some(n) = tail.strip_prefix(':') {
        let n = number(n)?;
        if url || n >= 100 {
            n
        } else {
            DEFAULT_PORT + n
        }
    } else {
        bail!("{tail:?} in {text:?} is not a port");
    };
    Ok((account, host.to_string(), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> (Option<String>, String, u16) {
        parse_destination(text).unwrap()
    }

    #[test]
    fn destinations_read_as_vnc_viewers_take_them() {
        assert_eq!(parsed("mac.local"), (None, "mac.local".into(), 5900));
        assert_eq!(parsed("pc:1"), (None, "pc".into(), 5901), "a display");
        assert_eq!(parsed("pc:5905"), (None, "pc".into(), 5905), "a port");
        assert_eq!(parsed("pc::5901"), (None, "pc".into(), 5901));
        assert_eq!(
            parsed("pc::1"),
            (None, "pc".into(), 1),
            ":: is always a port"
        );
        assert_eq!(
            parsed("rob@mac.local"),
            (Some("rob".into()), "mac.local".into(), 5900)
        );
        assert_eq!(
            parsed("vnc://rob@mac.local:5901/"),
            (Some("rob".into()), "mac.local".into(), 5901)
        );
        assert_eq!(
            parsed("vnc://mac.local:2"),
            (None, "mac.local".into(), 2),
            "a URL's is a port"
        );
        assert_eq!(parsed("[fe80::1]:1"), (None, "fe80::1".into(), 5901));
        assert_eq!(parsed("[fe80::1]::5999"), (None, "fe80::1".into(), 5999));
        assert_eq!(
            parsed("fe80::1:2"),
            (None, "fe80::1:2".into(), 5900),
            "bare IPv6"
        );
        assert!(parse_destination(":1").is_err());
        assert!(parse_destination("pc:x").is_err());
    }

    #[test]
    fn the_endpoint_names_the_ssh_server_it_goes_through() {
        let mut target = VncTarget::new("127.0.0.1");
        assert_eq!(target.endpoint(), "127.0.0.1:5900");
        target.via = Via::Ssh {
            target: Box::new(lynxrdp_ssh::Target::new("mac.local")),
            prompter: Arc::new(lynxrdp_ssh::NoPrompts),
        };
        assert_eq!(target.endpoint(), "127.0.0.1:5900 through mac.local");
        target.password = Some(Zeroizing::new("hunter2".into()));
        assert!(!format!("{target:?}").contains("hunter2"), "never printed");
    }
}
