//! Starting a Remote Desktop session, from a saved connection or the
//! command line.

use std::sync::Arc;

use lynxrdp_core::remote::{Dialer, Remote};
use lynxrdp_rdp::RdpTarget;

/// The dialer for a Windows computer: with the remembered password, if the
/// user chose to keep one and the keychain has it, so connecting asks for
/// nothing; otherwise the password is asked for, in a window or on the
/// terminal as SSH's questions are.
pub fn rdp_dialer(mut target: RdpTarget, remember: bool) -> Dialer {
    if remember && target.password.is_none() && !target.user.is_empty() {
        target.password = crate::credentials::saved_password(&target.user, &target.endpoint());
    }
    let questions = Arc::new(crate::prompt::RdpQuestions::new(
        crate::prompt::prompter(),
        remember,
    ));
    Dialer::Rdp {
        target: Box::new(target),
        questions,
    }
}

/// After signing in: keep the password in the keychain if the user asked --
/// the one just typed, or a remembered one Windows still accepts, so a
/// password changed on the computer is remembered anew once typed. It is
/// kept under the account as the connection names it (`user`), which is how
/// [`rdp_dialer`] looks it up, whatever form of it signed in: an e-mail
/// address can sign in as `MicrosoftAccount\...`. A connection that names
/// no account has nothing to keep it under.
pub fn remember_password(remote: &Remote, remember: bool, user: &str) {
    let user = user.trim();
    if !remember || user.is_empty() {
        return;
    }
    if let Some(client) = remote.rdp_client() {
        let (_, password) = client.credentials();
        if let Err(e) = crate::credentials::save_password(user, client.endpoint(), password) {
            log::warn!("{e:#}");
        }
    }
}

/// Where the certificates of Windows computers trusted on first use are
/// pinned: beside the saved connections.
pub fn pins_path() -> anyhow::Result<std::path::PathBuf> {
    let connections = crate::profiles::Profiles::default_path()?;
    Ok(connections.with_file_name("rdp_hosts"))
}
