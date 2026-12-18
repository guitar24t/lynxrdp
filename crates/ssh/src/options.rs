//! The SSH options a connection honours.
//!
//! OpenSSH understands about a hundred keywords. These are the ones that
//! decide *where* a connection goes, *who* it authenticates as and *which host
//! key* it trusts -- what a saved connection can need in order to work at all.
//!
//! What happens to a keyword outside the set depends on where it came from.
//! Typed into a saved connection or given with `--ssh-option`, it is refused,
//! by name: the user asked for something, and doing nothing about it is how a
//! `ProxyJump` that never happened turns into a direct connection nobody meant
//! to make. Read from `~/.ssh/config`, which every SSH program on the machine
//! shares and which is full of settings for other tools, it is skipped.
//!
//! Precedence is OpenSSH's: the first value obtained for a keyword wins.
//! Explicit options are applied before the configuration file, so they win
//! over it, and within the file the first matching `Host` block wins.
//!
//! A connection's explicit options also reach its jump hosts, where OpenSSH's
//! would not, because a saved connection is one thing to its user: the ones
//! about trust and liveness (`StrictHostKeyChecking`, `UserKnownHostsFile`,
//! `ConnectTimeout`, `ServerAlive*`) apply there unless the jump host's own
//! configuration says otherwise, and its key files are tried there after the
//! jump host's own. Where a jump goes and as whom (`User`, `Port`,
//! `HostName`, `HostKeyAlias`) come only from its `ProxyJump` entry and the
//! configuration file.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};

/// Every keyword in the supported set, in the spelling the error message
/// suggests.
pub const SUPPORTED: &[&str] = &[
    "User",
    "Port",
    "HostName",
    "IdentityFile",
    "IdentitiesOnly",
    "ProxyJump",
    "ProxyCommand",
    "UserKnownHostsFile",
    "StrictHostKeyChecking",
    "HostKeyAlias",
    "ConnectTimeout",
    "ServerAliveInterval",
    "ServerAliveCountMax",
    "Compression",
];

/// What to do about a host that is not in `known_hosts`. A host whose key has
/// *changed* is refused under every one of these; there is deliberately no
/// setting that connects to it anyway.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrictHostKeyChecking {
    /// Refuse it.
    Yes,
    /// Show its fingerprint and ask. The default.
    Ask,
    /// Trust it and record it without asking.
    AcceptNew,
}

/// Where an option came from, which decides what an unsupported one means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// A saved connection or the command line: refuse what we cannot do.
    Explicit,
    /// `~/.ssh/config`: skip what we cannot do.
    ConfigFile,
}

/// The supported options, each `None` (or empty) until something sets it.
///
/// Paths and commands are kept as written. `~` and the `%` tokens are
/// expanded where they are used, once the final host, port and user are
/// known, because a `%h` in an `IdentityFile` means the host the connection
/// ends up going to, not the alias it was asked for by.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub user: Option<String>,
    pub host_name: Option<String>,
    pub port: Option<u16>,
    /// Every `IdentityFile` accumulates, as in OpenSSH.
    pub identity_files: Vec<String>,
    pub identities_only: Option<bool>,
    /// `Some("none")` is an explicit "no jump host", which stops a later
    /// value (from the configuration file, say) from adding one.
    pub proxy_jump: Option<String>,
    /// As for `proxy_jump`, `Some("none")` means none.
    pub proxy_command: Option<String>,
    /// `Some(vec![])` is `UserKnownHostsFile none`.
    pub user_known_hosts_files: Option<Vec<String>>,
    pub strict_host_key_checking: Option<StrictHostKeyChecking>,
    pub host_key_alias: Option<String>,
    pub connect_timeout: Option<Duration>,
    /// `Some(Duration::ZERO)` turns keepalives off.
    pub server_alive_interval: Option<Duration>,
    pub server_alive_count_max: Option<u32>,
}

impl Options {
    /// Apply one explicit option, written `Keyword=value` or `Keyword value`
    /// as with `ssh -o`.
    pub fn add(&mut self, option: &str) -> Result<()> {
        let (keyword, value) =
            split_keyword(option).ok_or_else(|| anyhow!("{option:?} is not an SSH option"))?;
        if value.is_empty() {
            bail!("SSH option {keyword:?} has no value");
        }
        self.apply(keyword, value, Source::Explicit)
    }

    /// Check an explicit option without keeping it: what a saved connection
    /// runs each of its options through before it is saved.
    pub fn check(option: &str) -> Result<()> {
        Options::default().add(option)
    }

    /// Apply `keyword` with its unparsed `value`, first value winning.
    pub(crate) fn apply(&mut self, keyword: &str, value: &str, source: Source) -> Result<()> {
        let explicit = source == Source::Explicit;
        match keyword.to_ascii_lowercase().as_str() {
            "user" => set_once(&mut self.user, one(keyword, value)?),
            "hostname" => set_once(&mut self.host_name, one(keyword, value)?),
            "port" => {
                let v = one(keyword, value)?;
                let port = v
                    .parse::<u16>()
                    .ok()
                    .filter(|p| *p != 0)
                    .ok_or_else(|| anyhow!("Port {v:?} is not a port number"))?;
                set_once(&mut self.port, port);
            }
            "identityfile" => self.identity_files.push(one(keyword, value)?),
            "identitiesonly" => set_once(&mut self.identities_only, yes_no(keyword, value)?),
            // Both take the rest of the line as written: a jump list has no
            // spaces, and a command is handed to the shell whole.
            "proxyjump" => set_once(&mut self.proxy_jump, value.to_string()),
            "proxycommand" => set_once(&mut self.proxy_command, value.to_string()),
            "userknownhostsfile" => {
                let files = split_args(value)?;
                let files = if files.len() == 1 && files[0].eq_ignore_ascii_case("none") {
                    Vec::new()
                } else {
                    files
                };
                set_once(&mut self.user_known_hosts_files, files);
            }
            "stricthostkeychecking" => {
                let v = one(keyword, value)?.to_ascii_lowercase();
                let mode = match v.as_str() {
                    "yes" | "true" => StrictHostKeyChecking::Yes,
                    "ask" => StrictHostKeyChecking::Ask,
                    "accept-new" => StrictHostKeyChecking::AcceptNew,
                    "no" | "off" | "false" if explicit => bail!(
                        "StrictHostKeyChecking={v} would connect without checking who answered; \
                         LynxRDP always checks. Use accept-new to trust a host the first time \
                         without being asked."
                    ),
                    "no" | "off" | "false" => {
                        // Somebody else's setting in a shared file. Checking
                        // anyway is the safe reading of it, and saying so once
                        // is better than refusing a connection over it.
                        log::warn!(
                            "~/.ssh/config sets StrictHostKeyChecking {v} for this host; \
                             LynxRDP checks host keys regardless and will ask"
                        );
                        return Ok(());
                    }
                    _ => bail!("StrictHostKeyChecking {v:?} is not yes, ask or accept-new"),
                };
                set_once(&mut self.strict_host_key_checking, mode);
            }
            "hostkeyalias" => set_once(&mut self.host_key_alias, one(keyword, value)?),
            "connecttimeout" => set_once(&mut self.connect_timeout, seconds(keyword, value)?),
            "serveraliveinterval" => {
                set_once(&mut self.server_alive_interval, seconds(keyword, value)?)
            }
            "serveralivecountmax" => {
                let v = one(keyword, value)?;
                let n = v
                    .parse::<u32>()
                    .map_err(|_| anyhow!("ServerAliveCountMax {v:?} is not a number"))?;
                set_once(&mut self.server_alive_count_max, n);
            }
            // Accepted so that a saved `Compression=no` keeps working, and
            // otherwise ignored: the screen stream is compressed already, and
            // zlib on top of it only adds latency.
            "compression" => {
                yes_no(keyword, value)?;
            }
            _ if explicit => bail!(
                "SSH option {keyword:?} is not supported by LynxRDP's built-in SSH client. \
                 Remove it from the connection; the options it understands are {}.",
                SUPPORTED.join(", ")
            ),
            _ => log::debug!("~/.ssh/config: skipping {keyword}, which LynxRDP does not use"),
        }
        Ok(())
    }

    /// Take on what a connection's explicit options say that also applies to
    /// its jump hosts (see the module notes). Called after the jump host's own
    /// configuration has been read, so that wins.
    pub(crate) fn inherit_for_jump(&mut self, from: &Options) {
        fn fill<T: Clone>(slot: &mut Option<T>, from: &Option<T>) {
            if slot.is_none() {
                slot.clone_from(from);
            }
        }
        fill(
            &mut self.strict_host_key_checking,
            &from.strict_host_key_checking,
        );
        fill(
            &mut self.user_known_hosts_files,
            &from.user_known_hosts_files,
        );
        fill(&mut self.connect_timeout, &from.connect_timeout);
        fill(&mut self.server_alive_interval, &from.server_alive_interval);
        fill(
            &mut self.server_alive_count_max,
            &from.server_alive_count_max,
        );
        fill(&mut self.identities_only, &from.identities_only);
        for f in &from.identity_files {
            if !self.identity_files.contains(f) {
                self.identity_files.push(f.clone());
            }
        }
    }

    /// The jump hosts, or none, whichever `ProxyJump` said.
    pub fn jump_hosts(&self) -> Vec<String> {
        match self.proxy_jump.as_deref() {
            None => Vec::new(),
            Some(v) if v.eq_ignore_ascii_case("none") => Vec::new(),
            Some(v) => v
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
        }
    }

    /// The proxy command, if there is one that is not `none`.
    pub fn proxy_command(&self) -> Option<&str> {
        self.proxy_command
            .as_deref()
            .filter(|c| !c.eq_ignore_ascii_case("none"))
    }
}

fn set_once<T>(slot: &mut Option<T>, value: T) {
    if slot.is_none() {
        *slot = Some(value);
    }
}

/// Exactly one argument.
fn one(keyword: &str, value: &str) -> Result<String> {
    let mut args = split_args(value)?;
    match args.len() {
        1 => Ok(args.remove(0)),
        0 => bail!("{keyword} has no value"),
        _ => bail!("{keyword} takes one value, not {value:?}"),
    }
}

fn yes_no(keyword: &str, value: &str) -> Result<bool> {
    match one(keyword, value)?.to_ascii_lowercase().as_str() {
        "yes" | "true" => Ok(true),
        "no" | "false" => Ok(false),
        v => bail!("{keyword} {v:?} is not yes or no"),
    }
}

/// A whole number of seconds.
fn seconds(keyword: &str, value: &str) -> Result<Duration> {
    let v = one(keyword, value)?;
    v.parse::<u64>()
        .map(Duration::from_secs)
        .map_err(|_| anyhow!("{keyword} {v:?} is not a number of seconds"))
}

/// Split `Keyword value`, `Keyword=value` or `Keyword = value` into the
/// keyword and the rest, as OpenSSH reads both `-o` and its files.
pub(crate) fn split_keyword(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    let end = line.find(|c: char| c.is_whitespace() || c == '=')?;
    let (keyword, rest) = line.split_at(end);
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest).trim();
    (!keyword.is_empty()).then_some((keyword, rest))
}

/// Whitespace-separated arguments, double quotes grouping, as OpenSSH splits
/// them.
pub(crate) fn split_args(s: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut quoted = false;
    for c in s.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                in_word = true;
            }
            c if c.is_whitespace() && !quoted => {
                if in_word {
                    out.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            c => {
                cur.push(c);
                in_word = true;
            }
        }
    }
    if quoted {
        bail!("unterminated quote in {s:?}");
    }
    if in_word {
        out.push(cur);
    }
    Ok(out)
}

/// What the `%` tokens and `~` stand for once a connection's destination is
/// settled.
#[derive(Clone, Debug, Default)]
pub struct Tokens {
    /// `~` and `%d`.
    pub home: Option<PathBuf>,
    /// `%h`: the host name being connected to.
    pub host: String,
    /// `%n`: the host as it was asked for, before `HostName`.
    pub original_host: String,
    /// `%p`.
    pub port: u16,
    /// `%r`: the remote user.
    pub remote_user: String,
    /// `%u`: the local user.
    pub local_user: String,
}

impl Tokens {
    /// Expand a leading `~/` (or a bare `~`) and every `%` token. An unknown
    /// token is an error rather than a literal, because a path with a `%x` in
    /// it was almost certainly meant to be something else.
    pub fn expand(&self, s: &str) -> Result<String> {
        let home = || {
            self.home
                .as_ref()
                .map(|h| h.display().to_string())
                .ok_or_else(|| anyhow!("{s:?} refers to a home directory this system has not got"))
        };
        let s = if s == "~" {
            home()?
        } else if let Some(rest) = s.strip_prefix("~/") {
            format!("{}/{rest}", home()?)
        } else {
            s.to_string()
        };
        let mut out = String::with_capacity(s.len());
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c != '%' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('%') => out.push('%'),
                Some('d') => out.push_str(&home()?),
                Some('h') => out.push_str(&self.host),
                Some('n') => out.push_str(&self.original_host),
                Some('p') => out.push_str(&self.port.to_string()),
                Some('r') => out.push_str(&self.remote_user),
                Some('u') => out.push_str(&self.local_user),
                Some(t) => bail!("{s:?} uses %{t}, which LynxRDP does not expand"),
                None => bail!("{s:?} ends in a lone %"),
            }
        }
        Ok(out)
    }

    /// [`Self::expand`] for a path.
    pub fn path(&self, s: &str) -> Result<PathBuf> {
        self.expand(s).map(PathBuf::from)
    }
}

/// This user's name on this machine: the default remote user, and `%u`.
pub fn local_user() -> Option<String> {
    ["USER", "USERNAME", "LOGNAME"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .find(|u| !u.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_spellings_of_an_option_are_read() {
        for o in ["Port=2222", "Port 2222", "port = 2222", "  PORT=2222  "] {
            let mut opts = Options::default();
            opts.add(o).unwrap();
            assert_eq!(opts.port, Some(2222), "{o}");
        }
    }

    #[test]
    fn the_first_value_wins_except_for_identity_files() {
        let mut opts = Options::default();
        opts.add("User=alice").unwrap();
        opts.add("User=bob").unwrap();
        opts.add("IdentityFile=~/.ssh/a").unwrap();
        opts.add("IdentityFile=~/.ssh/b").unwrap();
        assert_eq!(opts.user.as_deref(), Some("alice"));
        assert_eq!(opts.identity_files, ["~/.ssh/a", "~/.ssh/b"]);
    }

    #[test]
    fn an_unsupported_option_is_refused_by_name_when_explicit() {
        let err = Options::check("ForwardAgent=yes").unwrap_err().to_string();
        assert!(err.contains("\"ForwardAgent\""), "{err}");
        assert!(
            err.contains("ProxyJump"),
            "the message lists what works: {err}"
        );
        // From the configuration file the same keyword is simply skipped.
        let mut opts = Options::default();
        opts.apply("ForwardAgent", "yes", Source::ConfigFile)
            .unwrap();
        assert_eq!(opts, Options::default());
    }

    #[test]
    fn host_key_checking_cannot_be_turned_off() {
        let err = Options::check("StrictHostKeyChecking=no").unwrap_err();
        assert!(err.to_string().contains("accept-new"), "{err}");
        // A shared config file saying `no` leaves the default (ask) in place
        // rather than failing the connection.
        let mut opts = Options::default();
        opts.apply("StrictHostKeyChecking", "no", Source::ConfigFile)
            .unwrap();
        assert_eq!(opts.strict_host_key_checking, None);
        opts.add("StrictHostKeyChecking=accept-new").unwrap();
        assert_eq!(
            opts.strict_host_key_checking,
            Some(StrictHostKeyChecking::AcceptNew)
        );
    }

    #[test]
    fn values_are_validated() {
        for bad in [
            "Port=0",
            "Port=70000",
            "Port=ssh",
            "IdentitiesOnly=maybe",
            "ConnectTimeout=soon",
            "User",
            "User=a b",
            "=yes",
        ] {
            assert!(Options::check(bad).is_err(), "{bad} was accepted");
        }
        for good in [
            "Compression=no",
            "ProxyJump=bastion,admin@inner:2200",
            "ProxyCommand=nc -X 5 -x proxy:1080 %h %p",
            "UserKnownHostsFile=~/a ~/b",
            "IdentityFile=\"~/My Keys/id_ed25519\"",
        ] {
            Options::check(good).unwrap_or_else(|e| panic!("{good}: {e}"));
        }
    }

    #[test]
    fn none_means_none() {
        let mut opts = Options::default();
        opts.add("ProxyJump=none").unwrap();
        opts.add("ProxyJump=bastion").unwrap();
        assert!(opts.jump_hosts().is_empty());
        opts.add("ProxyCommand=none").unwrap();
        assert_eq!(opts.proxy_command(), None);
        opts.add("UserKnownHostsFile=none").unwrap();
        assert_eq!(opts.user_known_hosts_files, Some(Vec::new()));
    }

    #[test]
    fn jump_lists_split_on_commas() {
        let mut opts = Options::default();
        opts.add("ProxyJump=a, b@c:2200").unwrap();
        assert_eq!(opts.jump_hosts(), ["a", "b@c:2200"]);
    }

    #[test]
    fn arguments_split_on_whitespace_and_group_on_quotes() {
        assert_eq!(split_args(r#"a "b c"  d"#).unwrap(), ["a", "b c", "d"]);
        assert_eq!(split_args(r#""""#).unwrap(), [""]);
        assert!(split_args(r#""open"#).is_err());
    }

    #[test]
    fn tokens_expand() {
        let t = Tokens {
            home: Some(PathBuf::from("/home/me")),
            host: "real.example".into(),
            original_host: "alias".into(),
            port: 2222,
            remote_user: "admin".into(),
            local_user: "me".into(),
        };
        assert_eq!(
            t.expand("~/.ssh/id_%h").unwrap(),
            "/home/me/.ssh/id_real.example"
        );
        assert_eq!(
            t.expand("%n:%p as %r (%u) 100%%").unwrap(),
            "alias:2222 as admin (me) 100%"
        );
        assert_eq!(t.expand("~").unwrap(), "/home/me");
        assert!(t.expand("%z").is_err());
        assert!(t.expand("50%").is_err());
        // `~user` is not a home-directory reference we expand.
        assert_eq!(t.expand("~other/x").unwrap(), "~other/x");
    }
}
