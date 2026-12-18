//! Reading `~/.ssh/config`.
//!
//! Only the keywords in [`crate::options::SUPPORTED`] are taken from it;
//! everything else in the file belongs to other programs and is skipped. The
//! structure is OpenSSH's: lines before the first `Host` apply to every host,
//! a `Host` line's patterns decide whether the lines after it apply, and the
//! first value obtained for a keyword wins.
//!
//! `Include` is followed, because a growing number of tools (container
//! runtimes, VM managers, cloud CLIs) add their hosts by appending one line
//! that includes a file of their own. `Match` is not: its criteria include
//! running arbitrary commands, and a half-implementation would apply a block
//! to hosts it was never meant for. A `Match` block is skipped whole, with a
//! warning, so its settings are never applied by mistake.

use std::path::{Path, PathBuf};

use crate::options::{split_args, split_keyword, Options, Source};

/// How deep `Include` may nest before it is taken for a loop.
const MAX_INCLUDE_DEPTH: usize = 16;

/// Apply `~/.ssh/config` for `host` (the name as the user gave it, before any
/// `HostName`). A missing or unreadable file is not an error: plenty of
/// machines have none.
pub fn read_user_config(host: &str, home: Option<&Path>, opts: &mut Options) {
    let Some(home) = home else { return };
    let dir = home.join(".ssh");
    let path = dir.join("config");
    let mut reader = Reader {
        host: host.to_ascii_lowercase(),
        dir,
        home: home.to_path_buf(),
        warned_match: false,
    };
    reader.file(&path, true, 0, opts);
}

struct Reader {
    host: String,
    /// Where a relative `Include` is resolved: `~/.ssh`, as OpenSSH does for
    /// the user's own file.
    dir: PathBuf,
    home: PathBuf,
    warned_match: bool,
}

impl Reader {
    fn file(&mut self, path: &Path, active: bool, depth: usize, opts: &mut Options) {
        match std::fs::read_to_string(path) {
            Ok(text) => self.text(&text, path, active, depth, opts),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("not reading {}: {e}", path.display()),
        }
    }

    /// `active` is whether the lines before the first `Host` apply: true for
    /// the top-level file, and the including block's state for an included
    /// one.
    fn text(
        &mut self,
        text: &str,
        path: &Path,
        mut active: bool,
        depth: usize,
        opts: &mut Options,
    ) {
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((keyword, value)) = split_keyword(line) else {
                continue;
            };
            let where_ = || format!("{}:{}", path.display(), n + 1);
            match keyword.to_ascii_lowercase().as_str() {
                "host" => {
                    active = match split_args(value) {
                        Ok(patterns) => host_matches(&patterns, &self.host),
                        Err(e) => {
                            log::warn!("{}: {e}; skipping this Host block", where_());
                            false
                        }
                    };
                }
                "match" => {
                    if !self.warned_match {
                        log::warn!(
                            "{}: Match blocks are not supported and are skipped",
                            where_()
                        );
                        self.warned_match = true;
                    }
                    active = false;
                }
                "include" if active => self.include(value, active, depth, opts),
                _ if active => {
                    if let Err(e) = opts.apply(keyword, value, Source::ConfigFile) {
                        log::warn!("{}: {e}", where_());
                    }
                }
                _ => {}
            }
        }
    }

    fn include(&mut self, value: &str, active: bool, depth: usize, opts: &mut Options) {
        if depth >= MAX_INCLUDE_DEPTH {
            log::warn!("Include nested more than {MAX_INCLUDE_DEPTH} deep; stopping there");
            return;
        }
        let Ok(patterns) = split_args(value) else {
            return;
        };
        for pattern in patterns {
            let pattern = if pattern == "~" {
                self.home.clone()
            } else if let Some(rest) = pattern.strip_prefix("~/") {
                self.home.join(rest)
            } else {
                PathBuf::from(&pattern)
            };
            let pattern = if pattern.is_absolute() {
                pattern
            } else {
                self.dir.join(pattern)
            };
            for path in expand_glob(&pattern) {
                self.file(&path, active, depth + 1, opts);
            }
        }
    }
}

/// The files a pattern names: itself, or with wildcards in its last
/// component, the matching entries of its directory in sorted order (as
/// `glob(3)` returns them). Wildcards in directory components are not
/// expanded; nobody's include line seems to need them.
fn expand_glob(pattern: &Path) -> Vec<PathBuf> {
    let Some(name) = pattern.file_name().and_then(|n| n.to_str()) else {
        return vec![pattern.to_path_buf()];
    };
    if !name.contains(['*', '?']) {
        return vec![pattern.to_path_buf()];
    }
    let Some(dir) = pattern.parent() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| glob_match(name, n, false))
        })
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

/// Whether a `Host` line's patterns select `host`: any positive pattern
/// matching, and no negated one. A negated match excludes the host even if a
/// positive one also matches, which is the point of writing one.
pub(crate) fn host_matches(patterns: &[String], host: &str) -> bool {
    let mut matched = false;
    for p in patterns {
        if let Some(p) = p.strip_prefix('!') {
            if glob_match(p, host, true) {
                return false;
            }
        } else if glob_match(p, host, true) {
            matched = true;
        }
    }
    matched
}

/// `*` and `?` wildcards. Host names compare without regard to case, as
/// OpenSSH lowercases them; file names compare exactly.
pub(crate) fn glob_match(pattern: &str, text: &str, fold_case: bool) -> bool {
    let fold = |s: &str| {
        if fold_case {
            s.to_ascii_lowercase()
        } else {
            s.to_string()
        }
    };
    let p: Vec<char> = fold(pattern).chars().collect();
    let t: Vec<char> = fold(text).chars().collect();
    // Iterative wildcard match with single-star backtracking.
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::StrictHostKeyChecking;

    fn read(text: &str, host: &str) -> Options {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".ssh")).unwrap();
        std::fs::write(home.path().join(".ssh/config"), text).unwrap();
        let mut opts = Options::default();
        read_user_config(host, Some(home.path()), &mut opts);
        opts
    }

    #[test]
    fn globs() {
        assert!(glob_match("*.example.com", "a.example.com", true));
        assert!(glob_match("*.EXAMPLE.com", "a.example.COM", true));
        assert!(!glob_match("*.example.com", "example.com", true));
        assert!(glob_match("web-??", "web-01", true));
        assert!(!glob_match("web-??", "web-1", true));
        assert!(glob_match("*", "", true));
        assert!(glob_match("a*b*c", "aXXbYYc", true));
        assert!(!glob_match("a*b*c", "aXXbYY", true));
        assert!(!glob_match("Config", "config", false));
    }

    #[test]
    fn negation_excludes_even_when_a_positive_pattern_matches() {
        let p = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert!(host_matches(&p("*.corp !db.corp"), "web.corp"));
        assert!(!host_matches(&p("*.corp !db.corp"), "db.corp"));
        assert!(
            !host_matches(&p("!db.corp"), "web.corp"),
            "negation alone selects nothing"
        );
    }

    #[test]
    fn host_blocks_apply_in_order_and_the_first_value_wins() {
        let opts = read(
            "# global\n\
             ServerAliveInterval 30\n\
             \n\
             Host desk\n\
             \tHostName desk.example.com\n\
             \tUser alice\n\
             \tPort 2222\n\
             \tIdentityFile ~/.ssh/desk_key\n\
             \n\
             Host *\n\
             \tUser fallback\n\
             \tIdentityFile ~/.ssh/id_ed25519\n\
             \tForwardAgent yes\n",
            "desk",
        );
        assert_eq!(opts.host_name.as_deref(), Some("desk.example.com"));
        assert_eq!(opts.user.as_deref(), Some("alice"));
        assert_eq!(opts.port, Some(2222));
        assert_eq!(
            opts.identity_files,
            ["~/.ssh/desk_key", "~/.ssh/id_ed25519"]
        );
        assert_eq!(
            opts.server_alive_interval,
            Some(std::time::Duration::from_secs(30))
        );
    }

    #[test]
    fn a_block_for_another_host_is_not_applied() {
        let opts = read("Host other\n  User bob\n", "desk");
        assert_eq!(opts, Options::default());
    }

    #[test]
    fn match_blocks_are_skipped_whole() {
        let opts = read(
            "Match host desk exec \"true\"\n  User wrong\n\
             Host desk\n  User right\n",
            "desk",
        );
        assert_eq!(opts.user.as_deref(), Some("right"));
    }

    #[test]
    fn a_bad_line_does_not_stop_the_rest_of_the_file() {
        let opts = read(
            "Host desk\n  Port notaport\n  StrictHostKeyChecking accept-new\n",
            "desk",
        );
        assert_eq!(opts.port, None);
        assert_eq!(
            opts.strict_host_key_checking,
            Some(StrictHostKeyChecking::AcceptNew)
        );
    }

    #[test]
    fn includes_are_followed_relative_to_dot_ssh_and_with_wildcards() {
        let home = tempfile::tempdir().unwrap();
        let ssh = home.path().join(".ssh");
        std::fs::create_dir_all(ssh.join("conf.d")).unwrap();
        std::fs::write(
            ssh.join("config"),
            "Include conf.d/*.conf\nHost desk\n  User fromconfig\n",
        )
        .unwrap();
        std::fs::write(ssh.join("conf.d/10-desk.conf"), "Host desk\n  Port 2200\n").unwrap();
        std::fs::write(ssh.join("conf.d/20-desk.conf"), "Host desk\n  Port 9999\n").unwrap();
        std::fs::write(ssh.join("conf.d/ignored.txt"), "Host desk\n  User nope\n").unwrap();
        let mut opts = Options::default();
        read_user_config("desk", Some(home.path()), &mut opts);
        assert_eq!(opts.port, Some(2200), "sorted, first wins");
        assert_eq!(opts.user.as_deref(), Some("fromconfig"));
    }

    #[test]
    fn an_include_inside_a_block_for_another_host_is_not_followed() {
        let home = tempfile::tempdir().unwrap();
        let ssh = home.path().join(".ssh");
        std::fs::create_dir_all(&ssh).unwrap();
        std::fs::write(ssh.join("config"), "Host other\n  Include extra\n").unwrap();
        std::fs::write(ssh.join("extra"), "User leaked\n").unwrap();
        let mut opts = Options::default();
        read_user_config("desk", Some(home.path()), &mut opts);
        assert_eq!(opts.user, None);
    }

    #[test]
    fn an_include_loop_ends() {
        let home = tempfile::tempdir().unwrap();
        let ssh = home.path().join(".ssh");
        std::fs::create_dir_all(&ssh).unwrap();
        std::fs::write(ssh.join("config"), "Include config\nUser looped\n").unwrap();
        let mut opts = Options::default();
        read_user_config("desk", Some(home.path()), &mut opts);
        assert_eq!(opts.user.as_deref(), Some("looped"));
    }

    #[test]
    fn no_file_is_no_settings() {
        let home = tempfile::tempdir().unwrap();
        let mut opts = Options::default();
        read_user_config("desk", Some(home.path()), &mut opts);
        read_user_config("desk", None, &mut opts);
        assert_eq!(opts, Options::default());
    }
}
