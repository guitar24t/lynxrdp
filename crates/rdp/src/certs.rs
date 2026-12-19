//! Server certificates trusted on first use.
//!
//! Windows' Remote Desktop presents a certificate it made for itself, which
//! no certificate authority vouches for, so the first connection to a
//! computer asks the user to trust it -- with fingerprints they can check on
//! the computer -- and pins it. From then on that certificate is the only one
//! accepted for that `host:port`: a different one is refused without asking,
//! because "the certificate changed" and "someone is in the middle" look the
//! same from here, and a prompt is what an attacker would want. The user can
//! deliberately forget the pin ([`CertificatePins::forget`]) when they know
//! why it changed. A certificate a certificate authority vouches for, for the
//! name connected to, never gets here: TLS accepts it outright.
//!
//! The pins file is text, a line per computer: `host:port SHA256:<base64>`.
//! It holds nothing secret.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use sha2::{Digest as _, Sha256};

use crate::prompt::CertificateDetails;

/// The file certificates are pinned in.
#[derive(Clone, Debug)]
pub struct CertificatePins {
    path: PathBuf,
}

/// What the pins say about a certificate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinCheck {
    /// It is the pinned one.
    Pinned,
    /// Nothing is pinned for this computer.
    Unknown,
    /// A different certificate is pinned: this one is refused.
    Changed { pinned: String },
}

impl CertificatePins {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn check(&self, endpoint: &str, fingerprint: &str) -> io::Result<PinCheck> {
        let mut found = None;
        for (pinned_endpoint, pinned) in self.entries()? {
            if pinned_endpoint == endpoint {
                if pinned == fingerprint {
                    return Ok(PinCheck::Pinned);
                }
                found.get_or_insert(pinned);
            }
        }
        Ok(found.map_or(PinCheck::Unknown, |pinned| PinCheck::Changed { pinned }))
    }

    /// Pin `fingerprint` for `endpoint`. Only ever called for an endpoint
    /// with nothing pinned.
    pub fn pin(&self, endpoint: &str, fingerprint: &str) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        writeln!(file, "{endpoint} {fingerprint}")
    }

    /// Forget whatever is pinned for `endpoint`, so the next connection asks
    /// again. Returns whether anything was pinned.
    pub fn forget(&self, endpoint: &str) -> io::Result<bool> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        let mut kept = String::new();
        let mut removed = false;
        for line in text.lines() {
            if line.split_whitespace().next() == Some(endpoint) {
                removed = true;
            } else {
                kept.push_str(line);
                kept.push('\n');
            }
        }
        if removed {
            let temporary = self.path.with_extension("tmp");
            fs::write(&temporary, kept)?;
            fs::rename(&temporary, &self.path)?;
        }
        Ok(removed)
    }

    fn entries(&self) -> io::Result<Vec<(String, String)>> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        Ok(text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .filter_map(|line| {
                let mut words = line.split_whitespace();
                Some((words.next()?.to_string(), words.next()?.to_string()))
            })
            .collect())
    }
}

/// The SHA-256 of a certificate, as `SHA256:` and unpadded base64 -- the
/// form OpenSSH writes fingerprints in, which the rest of LynxRDP shows.
pub fn fingerprint(der: &[u8]) -> String {
    use base64::Engine as _;
    let digest = Sha256::digest(der);
    format!(
        "SHA256:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(digest)
    )
}

/// The SHA-1 of a certificate in upper-case hex: Windows' "Thumbprint".
pub fn thumbprint(der: &[u8]) -> String {
    use sha1::Digest as _;
    sha1::Sha1::digest(der)
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect()
}

/// What to show the user about a certificate.
pub fn details(endpoint: &str, der: &[u8], problem: &str) -> Result<CertificateDetails> {
    use x509_cert::der::Decode as _;
    let certificate = x509_cert::Certificate::from_der(der)
        .map_err(|e| anyhow!("the server's certificate is unreadable: {e}"))?;
    let tbs = certificate.tbs_certificate();
    let not_after = tbs.validity().not_after.to_unix_duration().as_secs();
    Ok(CertificateDetails {
        endpoint: endpoint.to_string(),
        fingerprint: fingerprint(der),
        thumbprint: thumbprint(der),
        subject: tbs.subject().to_string(),
        issuer: tbs.issuer().to_string(),
        not_after: utc(not_after),
        problem: problem.to_string(),
    })
}

/// `2026-12-18 14:05 UTC` from seconds since 1970.
fn utc(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    // Howard Hinnant's days-to-civil.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        rest / 3600,
        rest % 3600 / 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pinned_certificate_is_the_only_one_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let pins = CertificatePins::new(dir.path().join("sub/rdp_hosts"));
        assert_eq!(
            pins.check("pc:3389", "SHA256:a").unwrap(),
            PinCheck::Unknown
        );
        pins.pin("pc:3389", "SHA256:a").unwrap();
        pins.pin("other:3389", "SHA256:b").unwrap();
        assert_eq!(pins.check("pc:3389", "SHA256:a").unwrap(), PinCheck::Pinned);
        assert_eq!(
            pins.check("pc:3389", "SHA256:b").unwrap(),
            PinCheck::Changed {
                pinned: "SHA256:a".into()
            }
        );
        assert_eq!(
            pins.check("pc:3390", "SHA256:a").unwrap(),
            PinCheck::Unknown,
            "per port"
        );
        assert!(pins.forget("pc:3389").unwrap());
        assert!(!pins.forget("pc:3389").unwrap());
        assert_eq!(
            pins.check("pc:3389", "SHA256:b").unwrap(),
            PinCheck::Unknown
        );
        assert_eq!(
            pins.check("other:3389", "SHA256:b").unwrap(),
            PinCheck::Pinned,
            "others kept"
        );
    }

    #[test]
    fn comments_and_blank_lines_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rdp_hosts");
        fs::write(&path, "# pins\n\npc:3389 SHA256:a trailing words\n").unwrap();
        assert_eq!(
            CertificatePins::new(&path)
                .check("pc:3389", "SHA256:a")
                .unwrap(),
            PinCheck::Pinned
        );
    }

    #[test]
    fn dates_read_as_utc() {
        assert_eq!(utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(utc(1_766_066_700), "2025-12-18 14:05 UTC");
        assert_eq!(utc(951_782_400), "2000-02-29 00:00 UTC");
    }
}
