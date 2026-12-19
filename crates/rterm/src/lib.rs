//! rterm-connect, for LynxRDP: the sessions of Rob Terminal (rterm,
//! github.com/guitar24t/rterm) on a host, listed over LynxRDP's own SSH
//! connection, and the command that attaches to one.
//!
//! Ported from rterm's `src/connect.rs` (MIT, the same author): the same
//! commands on the host (`rterm ls --json`, `rterm attach NAME`), the same
//! reading of the listing -- including rterm 0.1.0's table, which has no
//! JSON -- the same quoting, and the same way of finding rterm on a Windows
//! host that has it only where its installer puts it. Moving files (`rterm
//! get` and `put`) is not here yet.

use std::time::Duration;

/// How rterm is installed, for a host that lacks it.
pub const INSTALL_HINT: &str = "curl -fsSL https://guitar24t.github.io/rterm/install.sh | sudo sh";
const WINDOWS_INSTALL: &str = "https://github.com/guitar24t/rterm/releases/latest";
/// rterm where its Windows installer puts it, in PowerShell's syntax and in
/// cmd.exe's, for Windows hosts whose SSH logins do not get the user's own
/// PATH (see rterm's connect.rs for why the quoting is as it is).
const MSI_RTERM: [&str; 2] = [
    r"& (Join-Path $env:LOCALAPPDATA 'Programs\Rob Terminal\rterm.exe')",
    r#""%LOCALAPPDATA%\Programs\Rob Terminal\rterm.exe""#,
];
/// rterm where `cargo install`, Homebrew and pip-style installs put it, for
/// Unix hosts whose SSH commands do not get the user's own PATH: a Mac's
/// runs commands with `/usr/bin:/bin:/usr/sbin:/sbin`, which has none of
/// these, though an interactive login there finds rterm in any of them.
/// Written for the host's shell, which expands `$HOME`.
const UNIX_RTERM: [&str; 4] = [
    r#""$HOME/.cargo/bin/rterm""#,
    "/opt/homebrew/bin/rterm",
    "/usr/local/bin/rterm",
    r#""$HOME/.local/bin/rterm""#,
];
/// The name rterm attaches to by default.
pub const DEFAULT_NAME: &str = "main";

/// One session on the host, as `rterm ls` describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RtermSession {
    pub name: String,
    /// `attached`, `detached`, or `unknown` for one rterm cannot read.
    pub status: String,
    /// How long it has run, as rterm puts it: `3h05m`.
    pub age: String,
    /// Its terminal's size: `120x40`.
    pub size: String,
    /// Its window title, or what it runs, or why it cannot be read.
    pub title: String,
}

impl RtermSession {
    pub fn is_attached(&self) -> bool {
        self.status == "attached"
    }
}

/// Why the sessions could not be listed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListError {
    /// rterm is not on the host, or not where this looked.
    NotInstalled { windows: bool },
    /// Something else went wrong: the message.
    Failed(String),
}

impl std::fmt::Display for ListError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotInstalled { windows: false } => write!(
                f,
                "rterm is not installed on the host (or not on its PATH). Install it there \
                 with:\n  {INSTALL_HINT}"
            ),
            Self::NotInstalled { windows: true } => write!(
                f,
                "rterm is not installed on the host for the account you log in as. The host \
                 runs Windows: install Rob Terminal there from {WINDOWS_INSTALL}, signed in \
                 as that account."
            ),
            Self::Failed(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for ListError {}

/// How rterm is run on a host: the command, verbatim, as the host's shell
/// reads it. `rterm` unless told otherwise; becomes the path its Windows
/// installer uses if that is where it turns out to be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rterm {
    command: String,
}

impl Default for Rterm {
    fn default() -> Self {
        Self {
            command: String::from("rterm"),
        }
    }
}

impl Rterm {
    /// rterm at `path` on the host, quoted for its shell.
    pub fn at_path(path: &str) -> Self {
        Self {
            command: shell_join(&[path.to_string()]),
        }
    }

    /// rterm run by `command`, exactly as given: for an environment
    /// setting in front of it, say.
    pub fn with_command(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
        }
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    /// The host's sessions. On a Windows host where `rterm` is not found,
    /// where its installer puts it is tried too, and if that works this
    /// runs it from there from now on.
    pub fn list(
        &mut self,
        session: &lynxrdp_ssh::Session,
        timeout: Duration,
    ) -> Result<Vec<RtermSession>, ListError> {
        let ls = |rterm: &str, json: bool| -> Result<(i64, String, String), ListError> {
            let out = session
                .exec(
                    &format!("{rterm} ls{}", if json { " --json" } else { "" }),
                    timeout,
                )
                .map_err(|e| ListError::Failed(format!("{e:#}")))?;
            Ok((
                out.status.map_or(-1, i64::from),
                String::from_utf8_lossy(&out.stdout).into_owned(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            ))
        };
        let (mut code, mut out, mut err) = ls(&self.command, true)?;
        // The host's shell answered, and it is cmd.exe or PowerShell.
        let windows =
            ![0, 127, 255].contains(&code) && (windows_not_found(&err) || err.contains("\r\n"));
        if windows && self.command == "rterm" {
            let mut tries = MSI_RTERM;
            if err.contains("internal or external command") {
                tries.reverse(); // cmd.exe's message
            }
            for msi in tries {
                let (c, o, _) = ls(msi, true)?;
                if c == 0 {
                    (code, out) = (0, o);
                    self.command = msi.to_owned();
                    break;
                }
            }
        } else if self.command == "rterm" && (code == 127 || err.contains("command not found")) {
            // Not on the PATH SSH gives commands; maybe where it is usually
            // installed. The shell says 127 for a path that is not there.
            for path in UNIX_RTERM {
                let (c, o, e) = ls(path, true)?;
                if c != 127 {
                    (code, out, err) = (c, o, e);
                    self.command = path.to_owned();
                    break;
                }
            }
        }
        if ![0, 127, 255].contains(&code) && !windows {
            // rterm 0.1.0 does not know --json; read its table instead.
            (code, out, err) = ls(&self.command, false)?;
        }
        if code == 0 {
            return Ok(parse_listing(&out));
        }
        if code == 127 || (!windows && err.contains("command not found")) {
            return Err(ListError::NotInstalled { windows: false });
        }
        if windows_not_found(&err) {
            return Err(ListError::NotInstalled { windows: true });
        }
        Err(ListError::Failed(format!(
            "listing the host's rterm sessions failed (exit {code}): {}",
            err.trim()
        )))
    }

    /// The command that attaches to `name` -- starting it if there is no
    /// such session -- for a terminal channel to run. `detach_key` is
    /// rterm's `-e`, such as `^a`; `None` keeps the host's (Ctrl-\).
    pub fn attach_command(&self, name: &str, detach_key: Option<&str>) -> String {
        let mut words = vec!["attach".to_string(), name.to_string()];
        if let Some(key) = detach_key {
            words.extend(["-e".to_string(), key.to_string()]);
        }
        format!("{} {}", self.command, shell_join(&words))
    }
}

/// Whether `name` is a session name rterm accepts: letters, digits and
/// `-_.@+`, up to 64 characters, not starting with `.` or `-`.
pub fn validate_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@' | '+'));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "{name:?} is not a session name: use letters, digits and -_.@+, up to 64 characters"
        ))
    }
}

/// A name for a new session: `main` if it is free, else the first free
/// number.
pub fn suggest_name(sessions: &[RtermSession]) -> String {
    let taken = |n: &str| sessions.iter().any(|s| s.name == n);
    if !taken(DEFAULT_NAME) {
        return DEFAULT_NAME.into();
    }
    (1..)
        .map(|n: u32| n.to_string())
        .find(|n| !taken(n))
        .expect("a free number")
}

/// The session to offer first: the first one nobody is attached to.
pub fn suggested(sessions: &[RtermSession]) -> Option<&RtermSession> {
    sessions.iter().find(|s| s.status == "detached")
}

/// `rterm ls --json`, or rterm 0.1.0's table: NAME STATUS AGE SIZE TITLE,
/// the title perhaps with spaces.
pub fn parse_listing(text: &str) -> Vec<RtermSession> {
    let text = text.trim();
    if text.starts_with('[') {
        let items: Vec<serde_json::Value> = serde_json::from_str(text).unwrap_or_default();
        return items
            .iter()
            .filter_map(|item| {
                let get = |k: &str| {
                    item.get(k)
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned()
                };
                let name = get("name");
                if name.is_empty() {
                    return None;
                }
                let title = [get("title"), get("command"), get("error")]
                    .into_iter()
                    .find(|t| !t.is_empty())
                    .unwrap_or_default();
                let size = match (item.get("cols"), item.get("rows")) {
                    (Some(c), Some(r)) => format!("{c}x{r}"),
                    _ => String::new(),
                };
                let status = item
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown");
                Some(RtermSession {
                    name,
                    status: status.into(),
                    age: get("age_text"),
                    size,
                    title,
                })
            })
            .collect();
    }
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with("NAME ") && *l != "no sessions")
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let session = |status: &str, age: &str, size: &str, title: String| RtermSession {
                name: fields[0].into(),
                status: status.into(),
                age: age.into(),
                size: size.into(),
                title,
            };
            match fields.as_slice() {
                [_, "?", ..] => Some(session("unknown", "", "", after_fields(line, 2))),
                [_, status, age, size, ..] => {
                    Some(session(status, age, size, after_fields(line, 4)))
                }
                _ => None,
            }
        })
        .collect()
}

/// The rest of `line` after its first `n` whitespace-separated fields.
fn after_fields(line: &str, n: usize) -> String {
    let mut rest = line;
    for _ in 0..n {
        rest = rest.trim_start();
        rest = &rest[rest.find(char::is_whitespace).unwrap_or(rest.len())..];
    }
    rest.trim().to_owned()
}

/// Words joined for the host's shell, quoted only where needed, in a way
/// sh, cmd.exe and PowerShell all read back as the words.
pub fn shell_join(words: &[String]) -> String {
    words
        .iter()
        .map(|w| {
            let plain = !w.is_empty()
                && w.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./:=@+,".contains(c));
            if plain {
                w.clone()
            } else if !w.chars().any(|c| "\"\\$`%!".contains(c)) {
                format!("\"{w}\"")
            } else {
                format!("'{}'", w.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether cmd.exe or PowerShell said a command does not exist.
fn windows_not_found(stderr: &str) -> bool {
    stderr.contains("is not recognized as") || stderr.contains("CommandNotFoundException")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(name: &str, status: &str, age: &str, size: &str, title: &str) -> RtermSession {
        RtermSession {
            name: name.into(),
            status: status.into(),
            age: age.into(),
            size: size.into(),
            title: title.into(),
        }
    }

    #[test]
    fn parses_json() {
        let text = r#"[{"name":"main","status":"attached","created":1,"age":5,"age_text":"5s",
            "cols":80,"rows":24,"pid":9,"command":"-zsh","title":"vim  a b"},
            {"name":"bare","status":"detached","age_text":"5s","cols":80,"rows":24,"command":"-zsh","title":""},
            {"name":"old","status":"unknown","error":"started by a different rterm version"}]"#;
        assert_eq!(
            parse_listing(text),
            vec![
                s("main", "attached", "5s", "80x24", "vim  a b"),
                s("bare", "detached", "5s", "80x24", "-zsh"),
                s(
                    "old",
                    "unknown",
                    "",
                    "",
                    "started by a different rterm version"
                ),
            ]
        );
    }

    #[test]
    fn parses_table() {
        let text = "NAME     STATUS     AGE  SIZE    TITLE\n\
                    main     attached  3h05m  120x40  vim  README.md\n\
                    work     detached     9s  80x24   -zsh\n\
                    broken   ?                        Connection refused (os error 61)\n";
        assert_eq!(
            parse_listing(text),
            vec![
                s("main", "attached", "3h05m", "120x40", "vim  README.md"),
                s("work", "detached", "9s", "80x24", "-zsh"),
                s(
                    "broken",
                    "unknown",
                    "",
                    "",
                    "Connection refused (os error 61)"
                ),
            ]
        );
        assert!(parse_listing("no sessions\n").is_empty());
        assert!(parse_listing("[]").is_empty());
    }

    #[test]
    fn names_and_quoting() {
        assert_eq!(suggest_name(&[]), "main");
        assert_eq!(
            suggest_name(&[s("main", "", "", "", ""), s("1", "", "", "", "")]),
            "2"
        );
        assert_eq!(
            Rterm::default().attach_command("main", Some("^\\")),
            "rterm attach main -e '^\\'"
        );
        assert_eq!(shell_join(&["^a".into(), "^]".into()]), "\"^a\" \"^]\"");
        assert_eq!(shell_join(&["it's".into()]), "\"it's\"");
        assert_eq!(shell_join(&["$it's".into()]), "'$it'\\''s'");
        assert_eq!(
            Rterm::at_path("/opt/Rob Terminal/rterm").attach_command("w", None),
            "\"/opt/Rob Terminal/rterm\" attach w"
        );
    }

    #[test]
    fn session_names_follow_rterms_rules() {
        assert!(validate_name("main").is_ok());
        assert!(validate_name("build-2024_a.b@c+d").is_ok());
        for bad in ["", ".hidden", "-x", "a b", "a/b", &"x".repeat(65)] {
            assert!(validate_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_first_detached_session_is_suggested() {
        let list = [
            s("a", "attached", "", "", ""),
            s("b", "detached", "", "", ""),
        ];
        assert_eq!(suggested(&list).map(|s| s.name.as_str()), Some("b"));
        assert_eq!(suggested(&list[..1]), None);
    }

    #[test]
    fn recognizes_missing_commands_on_windows_hosts() {
        let cmd = "'rterm' is not recognized as an internal or external command,\r\n\
                   operable program or batch file.\r\n";
        let powershell = "rterm : The term 'rterm' is not recognized as the name of a cmdlet, \
                          ...\r\n    + CategoryInfo          : ObjectNotFound: (rterm:String) [], \
                          CommandNotFoundException\r\n";
        assert!(windows_not_found(cmd));
        assert!(windows_not_found(powershell));
        assert!(!windows_not_found(
            "bash: line 1: rterm: command not found\n"
        ));
        assert!(
            !MSI_RTERM[0].contains('"'),
            "PowerShell's form has no double quotes"
        );
    }
}
