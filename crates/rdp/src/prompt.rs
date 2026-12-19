//! What connecting has to ask the user.

use zeroize::Zeroizing;

/// A server certificate the user is asked to trust.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CertificateDetails {
    /// `host:port`.
    pub endpoint: String,
    /// The certificate's SHA-256, as `SHA256:` and base64: what is pinned.
    pub fingerprint: String,
    /// Its SHA-1 in upper-case hex, which is what Windows' certificate
    /// manager shows as the certificate's "Thumbprint", so the user can
    /// compare it on the computer (Certificates (Local Computer) > Remote
    /// Desktop).
    pub thumbprint: String,
    /// Who the certificate says it is, as its subject reads.
    pub subject: String,
    /// Who issued it; the subject again for the self-signed certificate
    /// Windows makes for Remote Desktop.
    pub issuer: String,
    /// When it expires, in UTC.
    pub not_after: String,
    /// Why it was not trusted outright: rustls's reason, such as an unknown
    /// issuer.
    pub problem: String,
}

/// The password, and whether the user asked for it to be remembered.
pub struct PasswordAnswer {
    pub password: Zeroizing<String>,
    /// Keep it in the system keychain. What to do with it is the caller's:
    /// this crate never stores it.
    pub remember: bool,
}

/// Questions connecting puts to the user, answered by the application.
///
/// Each call blocks until answered, on a thread of the connection's own;
/// the user interface answers it from its thread. Returning `None` or
/// `false` cancels the connection.
pub trait Questions: Send + Sync {
    /// The account's password. `user` is the account as it will be sent, or
    /// empty when none was given -- then `user_answer` is used for it.
    /// `retry` is set when the last password was refused.
    fn password(&self, endpoint: &str, user: &str, retry: bool) -> Option<PasswordQuestionAnswer>;

    /// Trust a certificate that is neither pinned nor vouched for by a
    /// certificate authority. Only a computer with no pinned certificate is
    /// asked about: a changed one is refused without asking.
    fn confirm_certificate(&self, details: &CertificateDetails) -> bool;
}

/// The answer to [`Questions::password`].
pub struct PasswordQuestionAnswer {
    /// The account, when the question had none, or the user changed it.
    pub user: Option<String>,
    pub answer: PasswordAnswer,
}
