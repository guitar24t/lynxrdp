//! What to connect to, and as whom.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Result};
use zeroize::Zeroizing;

/// The Remote Desktop port Windows listens on unless told otherwise.
pub const DEFAULT_PORT: u16 = 3389;

/// A Windows computer's Remote Desktop, and how to sign in to it.
#[derive(Clone)]
pub struct RdpTarget {
    /// Host name or address.
    pub host: String,
    pub port: u16,
    /// The account, as Windows takes it: `user`, `DOMAIN\user` or
    /// `user@domain`. Empty means ask.
    pub user: String,
    /// The password, when the caller already has it: one the user chose to
    /// keep in the system keychain, or the one a reconnection reuses. `None`
    /// asks through [`crate::Questions::password`].
    pub password: Option<Zeroizing<String>>,
    /// The desktop size to ask for, in pixels.
    pub width: u16,
    pub height: u16,
    /// Windows' display scaling, in percent: 100, 125, 150, 175 or 200.
    pub scale: u32,
    /// Play the computer's sound here.
    pub sound: bool,
    /// Share clipboard text with the computer.
    pub clipboard: bool,
    /// For the TCP connection and each step of signing in.
    pub timeout: Duration,
    /// The file certificates trusted on first use are pinned in.
    pub pins: PathBuf,
    /// What Windows lists as the client's name.
    pub client_name: String,
    /// For tests: decode the sound but play none of it, counting the samples
    /// that would have played.
    #[doc(hidden)]
    pub sound_probe: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
}

impl fmt::Debug for RdpTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RdpTarget")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", &self.password.as_ref().map(|_| "(set)"))
            .field("size", &(self.width, self.height))
            .field("scale", &self.scale)
            .finish_non_exhaustive()
    }
}

impl RdpTarget {
    /// A target with the usual settings: 1280x800 at 100%, sound and
    /// clipboard on.
    pub fn new(host: impl Into<String>, pins: PathBuf) -> Self {
        Self {
            host: host.into(),
            port: DEFAULT_PORT,
            user: String::new(),
            password: None,
            width: 1280,
            height: 800,
            scale: 100,
            sound: true,
            clipboard: true,
            timeout: Duration::from_secs(20),
            pins,
            client_name: String::from("LynxRDP"),
            sound_probe: None,
        }
    }

    /// `host:port`, as pins are keyed and messages name the computer.
    pub fn endpoint(&self) -> String {
        endpoint(&self.host, self.port)
    }

    /// The account split the way NLA wants it: the user name, and the
    /// domain if one was given.
    pub fn account(&self) -> (String, Option<String>) {
        split_account(&self.user)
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

/// Split `DOMAIN\user` or `user@domain` into the user and the domain.
///
/// A Microsoft account (`someone@outlook.com`) is a user name with an `@`
/// in it rather than a domain, and Windows takes it whole as the user name;
/// so `@` splits only when what follows has no dot -- `user@CORP` -- which
/// is the form a domain user would type for an NetBIOS domain. Anything with
/// a dot after the `@` goes as typed, and Windows resolves it, as `mstsc`
/// does.
pub fn split_account(account: &str) -> (String, Option<String>) {
    let account = account.trim();
    if let Some((domain, user)) = account.split_once('\\') {
        if !domain.is_empty() && !user.is_empty() {
            return (user.to_string(), Some(domain.to_string()));
        }
    }
    if let Some((user, domain)) = account.rsplit_once('@') {
        if !user.is_empty() && !domain.is_empty() && !domain.contains('.') {
            return (user.to_string(), Some(domain.to_string()));
        }
    }
    (account.to_string(), None)
}

/// The forms of an account to sign in with, in turn: as typed, and then,
/// for an e-mail address with no domain in front of it, as a Microsoft
/// account -- `MicrosoftAccount\\you@gmail.com`, which is how Windows knows
/// a Microsoft account. An address can also be a company login (a UPN),
/// which works as typed, so that is tried first; Windows refusing it is
/// what says it is the other kind.
pub fn account_forms(account: &str) -> Vec<String> {
    let account = account.trim();
    let mut forms = vec![account.to_string()];
    if is_email(account) {
        forms.push(format!("MicrosoftAccount\\{account}"));
    }
    forms
}

fn is_email(account: &str) -> bool {
    !account.contains('\\')
        && account.rsplit_once('@').is_some_and(|(name, domain)| {
            !name.is_empty() && domain.contains('.') && !domain.ends_with('.')
        })
}

/// Read `[user@]host[:port]`, as the command line takes a computer.
///
/// The user part takes everything before the *last* `@`, so a Microsoft
/// account (`me@outlook.com@pc`) can be given whole. An IPv6 address goes in
/// brackets: `[fe80::1]:3390`.
pub fn parse_destination(text: &str) -> Result<(String, String, u16)> {
    let text = text.trim();
    let (user, rest) = match text.rsplit_once('@') {
        Some((user, rest)) => (user.to_string(), rest),
        None => (String::new(), text),
    };
    let (host, port) = if let Some(bracketed) = rest.strip_prefix('[') {
        let Some((host, after)) = bracketed.split_once(']') else {
            bail!("an IPv6 address needs its closing bracket: {text}");
        };
        let port = match after.strip_prefix(':') {
            Some(port) => parse_port(port)?,
            None if after.is_empty() => DEFAULT_PORT,
            None => bail!("unexpected text after the address: {after}"),
        };
        (host.to_string(), port)
    } else if rest.matches(':').count() > 1 {
        // A bare IPv6 address, without a port.
        (rest.to_string(), DEFAULT_PORT)
    } else if let Some((host, port)) = rest.split_once(':') {
        (host.to_string(), parse_port(port)?)
    } else {
        (rest.to_string(), DEFAULT_PORT)
    };
    if host.is_empty() {
        bail!("no computer named in {text:?}");
    }
    Ok((user, host, port))
}

fn parse_port(text: &str) -> Result<u16> {
    match text.parse::<u16>() {
        Ok(port) if port != 0 => Ok(port),
        _ => bail!("the port must be a number from 1 to 65535, not {text:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_split_the_way_windows_reads_them() {
        assert_eq!(split_account("rob"), ("rob".into(), None));
        assert_eq!(
            split_account("CORP\\rob"),
            ("rob".into(), Some("CORP".into()))
        );
        assert_eq!(
            split_account("rob@CORP"),
            ("rob".into(), Some("CORP".into()))
        );
        // A Microsoft account, or a UPN: whole, for Windows to resolve.
        assert_eq!(
            split_account("me@outlook.com"),
            ("me@outlook.com".into(), None)
        );
        assert_eq!(split_account(" .\\rob "), ("rob".into(), Some(".".into())));
        assert_eq!(split_account("\\rob"), ("\\rob".into(), None));
    }

    #[test]
    fn an_email_address_is_also_tried_as_a_microsoft_account() {
        assert_eq!(
            account_forms("robert.a.hilton.jr@gmail.com"),
            [
                "robert.a.hilton.jr@gmail.com",
                "MicrosoftAccount\\robert.a.hilton.jr@gmail.com"
            ]
        );
        assert_eq!(account_forms("rob"), ["rob"]);
        assert_eq!(account_forms("CORP\\rob"), ["CORP\\rob"]);
        assert_eq!(
            account_forms("rob@CORP"),
            ["rob@CORP"],
            "a NetBIOS domain, not an address"
        );
        assert_eq!(
            account_forms("MicrosoftAccount\\me@outlook.com"),
            ["MicrosoftAccount\\me@outlook.com"],
            "already qualified"
        );
        // And the qualified form splits as Windows reads it.
        assert_eq!(
            split_account("MicrosoftAccount\\me@outlook.com"),
            ("me@outlook.com".into(), Some("MicrosoftAccount".into()))
        );
    }

    #[test]
    fn destinations_read_like_the_command_line_takes_them() {
        assert_eq!(
            parse_destination("pc").unwrap(),
            ("".into(), "pc".into(), 3389)
        );
        assert_eq!(
            parse_destination("rob@pc:3390").unwrap(),
            ("rob".into(), "pc".into(), 3390)
        );
        assert_eq!(
            parse_destination("me@outlook.com@pc").unwrap(),
            ("me@outlook.com".into(), "pc".into(), 3389)
        );
        assert_eq!(
            parse_destination("[fe80::1]:3390").unwrap(),
            ("".into(), "fe80::1".into(), 3390)
        );
        assert_eq!(
            parse_destination("fe80::1").unwrap(),
            ("".into(), "fe80::1".into(), 3389)
        );
        assert!(parse_destination("pc:0").is_err());
        assert!(parse_destination("pc:http").is_err());
        assert!(parse_destination("rob@").is_err());
        assert_eq!(endpoint("fe80::1", 3389), "[fe80::1]:3389");
    }

    #[test]
    fn the_password_never_reaches_a_log() {
        let mut target = RdpTarget::new("pc", PathBuf::from("/tmp/pins"));
        target.password = Some(Zeroizing::new("hunter2".into()));
        let shown = format!("{target:?}");
        assert!(!shown.contains("hunter2"), "{shown}");
        assert!(shown.contains("(set)"), "{shown}");
    }
}
