//! Windows and VNC passwords the user chose to remember, in the system
//! keychain.
//!
//! The one exception to "no password is ever stored": a saved Remote Desktop
//! or VNC connection can be set to remember its password, off unless the
//! user turns it on. It is kept by the operating system's own store -- the
//! macOS Keychain, Windows Credential Manager, the Secret Service on Linux --
//! and never in a file of ours. Without a store (a Linux desktop with no
//! Secret Service), there is nothing to remember it in, and the password is
//! asked for each time, as for any other connection.

use anyhow::{anyhow, Result};
use lynxrdp_ssh::Zeroizing;

/// The keychain item's service name.
const SERVICE: &str = "LynxRDP Remote Desktop";

/// The item's account: the Windows account and the computer, so two
/// accounts on one computer, or one on two, are kept apart.
fn account(user: &str, endpoint: &str) -> String {
    format!("{user}@{endpoint}")
}

fn entry(user: &str, endpoint: &str) -> Result<keyring::Entry> {
    keyring::Entry::new(SERVICE, &account(user, endpoint))
        .map_err(|e| anyhow!("the system keychain: {e}"))
}

/// The remembered password, if there is one.
pub fn saved_password(user: &str, endpoint: &str) -> Option<Zeroizing<String>> {
    match entry(user, endpoint).and_then(|e| e.get_password().map_err(|e| anyhow!(e))) {
        Ok(password) => Some(Zeroizing::new(password)),
        Err(error) => {
            log::debug!(
                "no remembered password for {}: {error:#}",
                account(user, endpoint)
            );
            None
        }
    }
}

/// Remember a password that just signed in.
pub fn save_password(user: &str, endpoint: &str, password: &str) -> Result<()> {
    entry(user, endpoint)?
        .set_password(password)
        .map_err(|e| anyhow!("could not remember the password in the system keychain: {e}"))
}

/// Forget it. Forgetting nothing is not an error.
pub fn forget_password(user: &str, endpoint: &str) -> Result<()> {
    match entry(user, endpoint)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(anyhow!("could not forget the password: {e}")),
    }
}
