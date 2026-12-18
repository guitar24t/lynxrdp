//! Host key verification against `known_hosts`.
//!
//! This is the check that stands between the user and a man in the middle of
//! every session, so its rules are written down here rather than left to a
//! library default:
//!
//! * A key that matches an entry for the host is trusted.
//! * A key that is `@revoked` for the host is refused.
//! * A host that has entries, none of which match, is refused as **changed**.
//!   That includes a host known only by keys of *other types*: OpenSSH asks
//!   in that case, but an attacker who cannot forge the known key can still
//!   offer one of another type, and a question there invites the user to
//!   answer yes to exactly the wrong thing. [`Lookup::preferred_algorithms`]
//!   is what keeps the honest server from ever landing in this case -- it
//!   puts the known types first, so the server proves itself with the key we
//!   already have.
//! * It also includes a host with lines we cannot read (a key type this
//!   build does not know, a corrupt line): something is known about the host,
//!   and "unknown, would you like to trust it?" would be the wrong question.
//! * Only a host with no entries at all is **unknown**, and only an unknown
//!   host is ever added -- after the user has seen its fingerprint, or because
//!   they asked for `accept-new`.
//!
//! `@cert-authority` lines are not supported: host certificates are not
//! requested (russh advertises no certificate host key algorithms by
//! default), so such a line never vouches for anything and is skipped.
//!
//! Lookups use the name OpenSSH uses: the host for port 22, `[host]:port`
//! otherwise, or the `HostKeyAlias` instead of the host when one is set.
//! Hashed entries (`|1|salt|hash`) are matched by computing the hash.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use hmac::{Hmac, KeyInit, Mac};
use russh::keys::ssh_key::known_hosts::{Entry, HostPatterns, Marker};
use russh::keys::{Algorithm, HashAlg, PublicKey};
use sha1::Sha1;

use crate::config::glob_match;

/// Where host keys are looked up, and where a newly trusted one is recorded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnownHosts {
    /// The user's files. The first is the one new entries are appended to.
    pub user_files: Vec<PathBuf>,
    /// System-wide files, read but never written.
    pub global_files: Vec<PathBuf>,
}

impl KnownHosts {
    /// OpenSSH's defaults: `~/.ssh/known_hosts` and `~/.ssh/known_hosts2`,
    /// plus `/etc/ssh/ssh_known_hosts{,2}` where there is an `/etc`.
    pub fn defaults(home: Option<&Path>) -> Self {
        let user_files = home
            .map(|h| {
                vec![
                    h.join(".ssh").join("known_hosts"),
                    h.join(".ssh").join("known_hosts2"),
                ]
            })
            .unwrap_or_default();
        let global_files = if cfg!(unix) && !cfg!(target_os = "ios") {
            vec![
                PathBuf::from("/etc/ssh/ssh_known_hosts"),
                PathBuf::from("/etc/ssh/ssh_known_hosts2"),
            ]
        } else {
            Vec::new()
        };
        Self {
            user_files,
            global_files,
        }
    }

    /// Everything the files say about `host` on `port`.
    pub fn lookup(&self, host: &str, port: u16) -> Lookup {
        let name = lookup_name(host, port);
        let mut found = Lookup::default();
        for path in self.user_files.iter().chain(&self.global_files) {
            match std::fs::read_to_string(path) {
                Ok(text) => found.add_file(&text, path, &name),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                // An unreadable file might hold this host's key, so it is
                // not "nothing known". Count it as an entry we could not read,
                // which makes an otherwise unknown host a refusal.
                Err(e) => {
                    log::warn!("cannot read {}: {e}", path.display());
                    found.unreadable += 1;
                }
            }
        }
        found
    }

    /// Record `key` for `host` on `port` in the first user file, creating it
    /// (and its directory) private to this user if need be. Returns the file
    /// written.
    pub fn record(&self, host: &str, port: u16, key: &PublicKey) -> Result<PathBuf> {
        let path = self
            .user_files
            .first()
            .context("no known_hosts file to record the host in")?;
        append_entry(path, &lookup_name(host, port), key)?;
        Ok(path.clone())
    }
}

/// The name a host is filed under: bare for port 22, bracketed with the port
/// otherwise. Lowercased, as OpenSSH lowercases the host it looks up.
pub fn lookup_name(host: &str, port: u16) -> String {
    let host = host.to_ascii_lowercase();
    if port == 22 {
        host
    } else {
        format!("[{host}]:{port}")
    }
}

/// What the files say about one host.
#[derive(Clone, Debug, Default)]
pub struct Lookup {
    /// Keys the host is known by.
    pub keys: Vec<PublicKey>,
    /// Keys marked `@revoked` for it.
    pub revoked: Vec<PublicKey>,
    /// Lines for this host that could not be read, plus files that could not
    /// be opened at all.
    pub unreadable: usize,
}

/// The decision about a presented host key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// It matches an entry.
    Trusted,
    /// Nothing is known about the host. The only case in which asking is
    /// allowed.
    Unknown,
    /// The host is known and this is not its key.
    Changed,
    /// This key is revoked.
    Revoked,
}

impl Lookup {
    fn add_file(&mut self, text: &str, path: &Path, name: &str) {
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            match line.parse::<Entry>() {
                Ok(entry) => {
                    if !patterns_match(entry.host_patterns(), name) {
                        continue;
                    }
                    match entry.marker() {
                        None => self.keys.push(entry.public_key().clone()),
                        Some(Marker::Revoked) => self.revoked.push(entry.public_key().clone()),
                        Some(Marker::CertAuthority) => log::debug!(
                            "{}:{}: @cert-authority is not supported; skipped",
                            path.display(),
                            n + 1
                        ),
                    }
                }
                Err(_) => {
                    if raw_line_names(line, name) {
                        log::warn!(
                            "{}:{}: an entry for {name} that cannot be read; until it is \
                             fixed or removed, a key this host presents will be refused",
                            path.display(),
                            n + 1
                        );
                        self.unreadable += 1;
                    }
                }
            }
        }
    }

    /// Judge `presented` against what is known.
    pub fn verdict(&self, presented: &PublicKey) -> Verdict {
        let same = |k: &PublicKey| k.key_data() == presented.key_data();
        if self.revoked.iter().any(same) {
            Verdict::Revoked
        } else if self.keys.iter().any(same) {
            Verdict::Trusted
        } else if self.keys.is_empty() && self.unreadable == 0 {
            Verdict::Unknown
        } else {
            Verdict::Changed
        }
    }

    /// `defaults` reordered so the key types this host is already known by
    /// come first, which makes an honest server answer with the key we have.
    pub fn preferred_algorithms(&self, defaults: &[Algorithm]) -> Vec<Algorithm> {
        let known = |a: &Algorithm| {
            self.keys.iter().any(|k| {
                let k = k.algorithm();
                matches!((a, &k), (Algorithm::Rsa { .. }, Algorithm::Rsa { .. })) || *a == k
            })
        };
        let (mut first, rest): (Vec<_>, Vec<_>) = defaults.iter().cloned().partition(known);
        first.extend(rest);
        first
    }

    /// SHA256 fingerprints of the known keys, for an error message.
    pub fn fingerprints(&self) -> Vec<String> {
        self.keys
            .iter()
            .map(|k| format!("{} {}", k.algorithm(), k.fingerprint(HashAlg::Sha256)))
            .collect()
    }
}

/// Whether an entry's host patterns select `name`: a hashed name by its hash,
/// otherwise any positive pattern matching and no negated one.
fn patterns_match(patterns: &HostPatterns, name: &str) -> bool {
    match patterns {
        HostPatterns::HashedName { salt, hash } => hashed_name_matches(salt, hash, name),
        HostPatterns::Patterns(list) => {
            let mut matched = false;
            for p in list {
                if let Some(p) = p.strip_prefix('!') {
                    if glob_match(p, name, true) {
                        return false;
                    }
                } else if glob_match(p, name, true) {
                    matched = true;
                }
            }
            matched
        }
    }
}

fn hashed_name_matches(salt: &[u8], hash: &[u8; 20], name: &str) -> bool {
    let Ok(mut mac) = <Hmac<Sha1> as KeyInit>::new_from_slice(salt) else {
        return false;
    };
    mac.update(name.as_bytes());
    mac.verify_slice(hash).is_ok()
}

/// For a line the parser rejected: does its host field still name this host?
/// The marker, if any, is skipped to find it.
fn raw_line_names(line: &str, name: &str) -> bool {
    let mut fields = line.split_whitespace();
    let mut host_field = fields.next();
    if host_field.is_some_and(|f| f.starts_with('@')) {
        host_field = fields.next();
    }
    host_field
        .and_then(|f| f.parse::<HostPatterns>().ok())
        .is_some_and(|p| patterns_match(&p, name))
}

/// Append one entry, creating the file 0600 (and a missing directory 0700)
/// and starting on a fresh line if the file does not end in one.
fn append_entry(path: &Path, name: &str, key: &PublicKey) -> Result<()> {
    if let Some(dir) = path.parent() {
        if !dir.exists() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
            }
        }
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true).append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let needs_newline = {
        let len = file.seek(SeekFrom::End(0))?;
        if len == 0 {
            false
        } else {
            let mut last = [0u8; 1];
            file.seek(SeekFrom::End(-1))?;
            file.read_exact(&mut last)?;
            last[0] != b'\n'
        }
    };
    // The comment is the user's own and means nothing here; OpenSSH writes
    // none either.
    let bare = PublicKey::new(key.key_data().clone(), "");
    let line = format!(
        "{}{name} {}\n",
        if needs_newline { "\n" } else { "" },
        bare.to_openssh().context("encoding the host key")?
    );
    file.write_all(line.as_bytes())
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::keys::PrivateKey;

    fn key(alg: Algorithm) -> PublicKey {
        PrivateKey::random(&mut rand::rng(), alg)
            .unwrap()
            .public_key()
            .clone()
    }

    fn ed25519() -> PublicKey {
        key(Algorithm::Ed25519)
    }

    fn line(host: &str, k: &PublicKey) -> String {
        format!(
            "{host} {}\n",
            PublicKey::new(k.key_data().clone(), "")
                .to_openssh()
                .unwrap()
        )
    }

    fn files(user: &str) -> (tempfile::TempDir, KnownHosts) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts");
        std::fs::write(&path, user).unwrap();
        let kh = KnownHosts {
            user_files: vec![path],
            global_files: vec![],
        };
        (dir, kh)
    }

    /// `|1|salt|hash` for `name`, as `ssh-keygen -H` writes it.
    fn hashed(name: &str) -> String {
        use russh::keys::ssh_encoding::base64::{Base64, Encoding};
        let salt = [7u8; 20];
        let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(&salt).unwrap();
        mac.update(name.as_bytes());
        let hash = mac.finalize().into_bytes();
        format!(
            "|1|{}|{}",
            Base64::encode_string(&salt),
            Base64::encode_string(&hash)
        )
    }

    #[test]
    fn a_matching_key_is_trusted_and_another_is_a_change() {
        let k = ed25519();
        let (_d, kh) = files(&line("desk.example.com", &k));
        let found = kh.lookup("desk.example.com", 22);
        assert_eq!(found.verdict(&k), Verdict::Trusted);
        assert_eq!(found.verdict(&ed25519()), Verdict::Changed);
        assert_eq!(
            kh.lookup("other.example.com", 22).verdict(&k),
            Verdict::Unknown
        );
    }

    #[test]
    fn names_compare_without_case_and_ports_are_bracketed() {
        let k = ed25519();
        let (_d, kh) =
            files(&(line("Desk.Example.com", &k) + &line("[desk.example.com]:2222", &k)));
        assert_eq!(
            kh.lookup("DESK.example.com", 22).verdict(&k),
            Verdict::Trusted
        );
        assert_eq!(
            kh.lookup("desk.example.com", 2222).verdict(&k),
            Verdict::Trusted
        );
        assert_eq!(
            kh.lookup("desk.example.com", 2200).verdict(&k),
            Verdict::Unknown,
            "the port is part of the name"
        );
    }

    #[test]
    fn hashed_entries_match_by_hash() {
        let k = ed25519();
        let (_d, kh) = files(
            &(line(&hashed("desk.example.com"), &k)
                + &line(&hashed("[desk.example.com]:2222"), &k)),
        );
        assert_eq!(
            kh.lookup("desk.example.com", 22).verdict(&k),
            Verdict::Trusted
        );
        assert_eq!(
            kh.lookup("desk.example.com", 2222).verdict(&k),
            Verdict::Trusted
        );
        assert_eq!(kh.lookup("other", 22).verdict(&k), Verdict::Unknown);
    }

    #[test]
    fn patterns_and_negations() {
        let k = ed25519();
        let (_d, kh) = files(&line("*.corp,!db.corp,10.0.0.?", &k));
        assert_eq!(kh.lookup("web.corp", 22).verdict(&k), Verdict::Trusted);
        assert_eq!(kh.lookup("10.0.0.5", 22).verdict(&k), Verdict::Trusted);
        assert_eq!(kh.lookup("db.corp", 22).verdict(&k), Verdict::Unknown);
    }

    #[test]
    fn a_revoked_key_is_refused_even_beside_a_matching_entry() {
        let k = ed25519();
        let (_d, kh) = files(&(line("desk", &k) + "@revoked " + &line("*", &k)));
        assert_eq!(kh.lookup("desk", 22).verdict(&k), Verdict::Revoked);
    }

    #[test]
    fn a_host_known_by_another_key_type_is_a_change_not_a_question() {
        let rsa = key(Algorithm::Rsa { hash: None });
        let (_d, kh) = files(&line("desk", &rsa));
        assert_eq!(kh.lookup("desk", 22).verdict(&ed25519()), Verdict::Changed);
    }

    #[test]
    fn an_unreadable_entry_for_the_host_makes_it_known() {
        let (_d, kh) = files("desk ssh-ed25519 not-base64!!\nother ssh-ed25519 junk\n");
        let found = kh.lookup("desk", 22);
        assert_eq!(found.unreadable, 1, "only the line naming desk counts");
        assert_eq!(found.verdict(&ed25519()), Verdict::Changed);
    }

    #[test]
    fn cert_authority_lines_vouch_for_nothing() {
        let k = ed25519();
        let (_d, kh) = files(&("@cert-authority ".to_string() + &line("*", &k)));
        assert_eq!(kh.lookup("desk", 22).verdict(&k), Verdict::Unknown);
    }

    #[test]
    fn comments_and_blank_lines_are_skipped() {
        let k = ed25519();
        let (_d, kh) = files(&format!("# a comment\n\n   \n{}", line("desk", &k)));
        assert_eq!(kh.lookup("desk", 22).verdict(&k), Verdict::Trusted);
    }

    #[test]
    fn global_files_are_read_too() {
        let k = ed25519();
        let (dir, mut kh) = files("");
        let global = dir.path().join("ssh_known_hosts");
        std::fs::write(&global, line("desk", &k)).unwrap();
        kh.global_files.push(global);
        assert_eq!(kh.lookup("desk", 22).verdict(&k), Verdict::Trusted);
    }

    #[test]
    fn known_types_are_offered_first() {
        let rsa = key(Algorithm::Rsa { hash: None });
        let (_d, kh) = files(&line("desk", &rsa));
        let defaults = [
            Algorithm::Ed25519,
            Algorithm::Rsa {
                hash: Some(HashAlg::Sha512),
            },
            Algorithm::Rsa {
                hash: Some(HashAlg::Sha256),
            },
        ];
        let order = kh.lookup("desk", 22).preferred_algorithms(&defaults);
        assert_eq!(&order[..2], &defaults[1..3]);
        assert_eq!(order[2], Algorithm::Ed25519);
        assert_eq!(
            kh.lookup("other", 22).preferred_algorithms(&defaults),
            defaults,
            "nothing known, nothing moved"
        );
    }

    #[test]
    fn recording_creates_a_private_file_and_reads_back() {
        let home = tempfile::tempdir().unwrap();
        let kh = KnownHosts::defaults(Some(home.path()));
        let k = ed25519();
        let written = kh.record("Desk", 2222, &k).unwrap();
        assert_eq!(written, home.path().join(".ssh/known_hosts"));
        assert_eq!(kh.lookup("desk", 2222).verdict(&k), Verdict::Trusted);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&written), 0o600);
            assert_eq!(mode(&home.path().join(".ssh")), 0o700);
        }
        let text = std::fs::read_to_string(&written).unwrap();
        assert!(text.starts_with("[desk]:2222 ssh-ed25519 "), "{text}");
    }

    #[test]
    fn recording_starts_a_new_line_after_a_file_without_one() {
        let k = ed25519();
        let other = ed25519();
        let (_d, kh) = files(line("other", &other).trim_end());
        kh.record("desk", 22, &k).unwrap();
        assert_eq!(kh.lookup("other", 22).verdict(&other), Verdict::Trusted);
        assert_eq!(kh.lookup("desk", 22).verdict(&k), Verdict::Trusted);
    }
}
