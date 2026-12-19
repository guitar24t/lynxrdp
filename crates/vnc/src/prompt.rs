//! What connecting has to ask the user.

use zeroize::Zeroizing;

/// The password, and whether the user asked for it to be remembered.
pub struct PasswordAnswer {
    pub password: Zeroizing<String>,
    /// Keep it in the system keychain. What to do with it is the caller's:
    /// this crate never stores it.
    pub remember: bool,
}

/// The answer to [`Questions::password`].
pub struct PasswordQuestionAnswer {
    /// The Mac account, when the question had one to ask for: as given, or
    /// as the user changed it.
    pub account: Option<String>,
    pub answer: PasswordAnswer,
}

/// Questions connecting puts to the user, answered by the application.
///
/// Each call blocks until answered, on a thread of the connection's own.
/// Returning `None` cancels the connection.
pub trait Questions: Send + Sync {
    /// The password. `account` is `Some` for a Mac, which signs in with the
    /// account's name and password: the account as known (empty if not),
    /// which the user can change, and then the answer's `account` is used.
    /// `None` is any other VNC server, which has one password. `retry` is
    /// set when the last password was refused.
    fn password(
        &self,
        endpoint: &str,
        account: Option<&str>,
        retry: bool,
    ) -> Option<PasswordQuestionAnswer>;
}
