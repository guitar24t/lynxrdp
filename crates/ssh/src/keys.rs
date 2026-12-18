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
    russh::keys::decode_secret_key(text, passphrase).map_err(|e| match e {
        russh::keys::Error::KeyIsEncrypted => anyhow!("this key needs its passphrase"),
        e => anyhow!("this is not a private key LynxRDP can read: {e}"),
    })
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
    fn an_encrypted_key_needs_and_takes_its_passphrase() {
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
            .unwrap()
            .encrypt(&mut rand::rng(), "secret")
            .unwrap();
        let text = key.to_openssh(LineEnding::LF).unwrap();
        let err = decode_private_key(&text, None).unwrap_err().to_string();
        assert!(err.contains("passphrase"), "{err}");
        decode_private_key(&text, Some("secret")).unwrap();
        assert!(decode_private_key("not a key", None).is_err());
    }
}
