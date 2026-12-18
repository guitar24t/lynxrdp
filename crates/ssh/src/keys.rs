//! Keys handed over in memory, for an app that keeps them itself.
//!
//! The desktop reads key files from `~/.ssh`. A mobile app has no such
//! directory: it generates a key, or imports one, and keeps the private half
//! in the platform's keystore (the iOS Keychain). These are the two things it
//! needs from this crate to do that -- making a key, and reading one back --
//! with the key's text passing through as the OpenSSH format every SSH tool
//! reads and writes.

use anyhow::{anyhow, Context, Result};
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, HashAlg, PrivateKey};
use zeroize::Zeroizing;

/// A newly generated key.
pub struct NewKey {
    /// The private key in OpenSSH format, unencrypted: the caller's keystore
    /// is its protection.
    pub private_openssh: Zeroizing<String>,
    /// The `authorized_keys` line for the public half.
    pub public_line: String,
    /// `SHA256:...`, to show beside it.
    pub fingerprint: String,
}

/// Make an Ed25519 key, the type every OpenSSH from 6.5 on accepts and the
/// smallest and fastest to sign with.
pub fn generate_ed25519(comment: &str) -> Result<NewKey> {
    let mut key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
        .map_err(|e| anyhow!("generating a key: {e}"))?;
    key.set_comment(comment);
    describe(&key)
}

/// Read a private key the user imported or the keystore returned, decrypting
/// it if it is protected and a passphrase is given.
pub fn decode_private_key(text: &str, passphrase: Option<&str>) -> Result<PrivateKey> {
    let text = text.trim();
    russh::keys::decode_secret_key(text, passphrase).map_err(|e| match e {
        russh::keys::Error::KeyIsEncrypted => anyhow!("this key needs its passphrase"),
        // A key that is encrypted and would not decrypt was given the wrong
        // passphrase: saying it is not a key would send the user looking for
        // another file.
        _ if passphrase.is_some() && inspect(text).is_ok_and(|f| f.encrypted) => {
            anyhow!("that passphrase does not open this key")
        }
        e => anyhow!("this is not a private key LynxRDP can read: {e}"),
    })
}

/// What can be told about a private key before its passphrase is known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyFacts {
    /// It needs a passphrase to be used.
    pub encrypted: bool,
    /// `ssh-ed25519` and the like, where the format says without decrypting.
    pub algorithm: Option<String>,
    /// The comment the key was made with (often `user@host`), if readable.
    pub comment: Option<String>,
    /// `SHA256:...` of the public half, where the format keeps it in the clear.
    pub fingerprint: Option<String>,
}

/// Look at a key someone is importing: is it a private key at all, does it
/// need a passphrase, and what is it. The OpenSSH format keeps the public
/// half and type in the clear even when encrypted; the older PEM and PuTTY
/// formats say only whether a passphrase is needed.
pub fn inspect(text: &str) -> Result<KeyFacts> {
    let text = text.trim();
    let public = PublicKeyLike::check(text);
    if let Some(kind) = public {
        anyhow::bail!(
            "this is a public key ({kind}). Import the private key: the file without \".pub\"."
        );
    }
    if let Ok(key) = PrivateKey::from_openssh(text) {
        let comment = key.comment().as_str_lossy().trim().to_string();
        return Ok(KeyFacts {
            encrypted: key.is_encrypted(),
            algorithm: Some(key.algorithm().to_string()),
            comment: (!comment.is_empty()).then_some(comment),
            fingerprint: Some(key.public_key().fingerprint(HashAlg::Sha256).to_string()),
        });
    }
    match russh::keys::decode_secret_key(text, None) {
        Ok(key) => {
            let comment = key.comment().as_str_lossy().trim().to_string();
            Ok(KeyFacts {
                encrypted: false,
                algorithm: Some(key.algorithm().to_string()),
                comment: (!comment.is_empty()).then_some(comment),
                fingerprint: Some(key.fingerprint(HashAlg::Sha256).to_string()),
            })
        }
        Err(russh::keys::Error::KeyIsEncrypted) => Ok(KeyFacts {
            encrypted: true,
            algorithm: None,
            comment: None,
            fingerprint: None,
        }),
        // Some older formats say "encrypted" only in their header.
        Err(_) if text.contains("ENCRYPTED") => Ok(KeyFacts {
            encrypted: true,
            algorithm: None,
            comment: None,
            fingerprint: None,
        }),
        Err(e) => Err(anyhow!("this is not a private key LynxRDP can read: {e}")),
    }
}

/// Recognising the `.pub` half pasted by mistake, which is the commonest
/// wrong thing to import.
struct PublicKeyLike;

impl PublicKeyLike {
    fn check(text: &str) -> Option<String> {
        let first = text.lines().next()?.trim();
        if first.starts_with("-----") {
            return None;
        }
        russh::keys::PublicKey::from_openssh(first)
            .ok()
            .map(|k| k.algorithm().to_string())
    }
}

/// The text forms of `key`, for storing and showing.
pub fn describe(key: &PrivateKey) -> Result<NewKey> {
    Ok(NewKey {
        private_openssh: key
            .to_openssh(LineEnding::LF)
            .context("encoding the private key")?,
        public_line: key
            .public_key()
            .to_openssh()
            .context("encoding the public key")?,
        fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_generated_key_reads_back_as_itself() {
        let made = generate_ed25519("phone").unwrap();
        assert!(made.public_line.starts_with("ssh-ed25519 "));
        assert!(made.public_line.ends_with(" phone"));
        assert!(made.fingerprint.starts_with("SHA256:"));
        let back = decode_private_key(&made.private_openssh, None).unwrap();
        assert_eq!(
            back.fingerprint(HashAlg::Sha256).to_string(),
            made.fingerprint
        );
    }

    #[test]
    fn inspection_tells_an_encrypted_key_from_a_plain_one_and_a_public_one() {
        let mut key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        key.set_comment("rob@laptop");
        let plain = key.to_openssh(LineEnding::LF).unwrap();
        let facts = inspect(&plain).unwrap();
        assert!(!facts.encrypted);
        assert_eq!(facts.algorithm.as_deref(), Some("ssh-ed25519"));
        assert_eq!(facts.comment.as_deref(), Some("rob@laptop"));
        assert_eq!(
            facts.fingerprint.as_deref(),
            Some(key.fingerprint(HashAlg::Sha256).to_string().as_str())
        );

        let locked = key
            .encrypt(&mut rand::rng(), "secret")
            .unwrap()
            .to_openssh(LineEnding::LF)
            .unwrap();
        let facts = inspect(&locked).unwrap();
        assert!(facts.encrypted);
        assert_eq!(
            facts.fingerprint.as_deref(),
            Some(key.fingerprint(HashAlg::Sha256).to_string().as_str()),
            "the OpenSSH format keeps the public half readable"
        );

        let public = key.public_key().to_openssh().unwrap();
        let err = inspect(&public).unwrap_err().to_string();
        assert!(err.contains("public key"), "{err}");
        assert!(inspect("hello").is_err());
        // Pasted with surrounding blank lines, as copying from a terminal does.
        assert!(inspect(&format!("\n\n{}\n\n", plain.as_str())).is_ok());
    }

    #[test]
    fn an_encrypted_key_needs_and_takes_its_passphrase() {
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
            .unwrap()
            .encrypt(&mut rand::rng(), "secret")
            .unwrap();
        let text = key.to_openssh(LineEnding::LF).unwrap();
        let err = decode_private_key(&text, None).unwrap_err().to_string();
        assert!(err.contains("passphrase"), "{err}");
        decode_private_key(&text, Some("secret")).unwrap();
        let err = decode_private_key(&text, Some("wrong"))
            .unwrap_err()
            .to_string();
        assert_eq!(err, "that passphrase does not open this key");
        assert!(decode_private_key("not a key", None).is_err());
    }
}
