//! Starting a Remote Desktop or VNC session, from a saved connection or
//! the command line.

use std::sync::Arc;

use lynxrdp_core::remote::{Dialer, Remote};
use lynxrdp_rdp::RdpTarget;
use lynxrdp_vnc::VncTarget;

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

/// A VNC server to connect to: `host` and `port` directly, or with `ssh`,
/// through SSH to the host and on to `port` on its own `127.0.0.1`.
pub fn vnc_target(
    host: &str,
    port: u16,
    account: &str,
    ssh: Option<crate::tunnel::TunnelConfig>,
) -> anyhow::Result<VncTarget> {
    let mut target = match ssh {
        None => VncTarget::new(host.trim()),
        Some(config) => {
            let mut target = VncTarget::new("127.0.0.1");
            target.via = lynxrdp_vnc::Via::Ssh {
                target: Box::new(config.target()?),
                prompter: Arc::clone(&config.prompter),
            };
            // The SSH connection is made within it, host key and all.
            target.timeout = std::time::Duration::from_secs(60);
            target
        }
    };
    target.port = port;
    target.account = account.trim().to_string();
    Ok(target)
}

/// Where a VNC server's remembered password is kept: `vnc://host:port`, by
/// the host as the user named it, however it is reached.
pub fn vnc_key(host: &str, port: u16) -> String {
    format!("vnc://{}", lynxrdp_vnc::endpoint(host.trim(), port))
}

/// How to reach a VNC server: with the password remembered for its account
/// (a Mac's; none for any other server) if the user asked for that, and
/// otherwise asked for in a window or on the terminal.
pub fn vnc_dialer(mut target: VncTarget, remember: bool, key: &str) -> Dialer {
    if remember && target.password.is_none() {
        target.password = crate::credentials::saved_password(target.account.trim(), key);
    }
    let questions = Arc::new(crate::prompt::VncQuestions::new(
        crate::prompt::prompter(),
        remember,
    ));
    Dialer::Vnc {
        target: Box::new(target),
        questions,
    }
}

/// After a VNC session signs in: keep its password in the keychain if the
/// user asked, under `key` (`vnc://host:port`) and the account as the
/// connection names it, which is how [`vnc_dialer`] finds it.
pub fn remember_vnc_password(remote: &Remote, remember: bool, account: &str, key: &str) {
    if !remember {
        return;
    }
    if let Some(client) = remote.vnc_client() {
        let (_, password) = client.credentials();
        if let Err(e) = crate::credentials::save_password(account.trim(), key, password) {
            log::warn!("{e:#}");
        }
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

/// How to open a terminal on `cfg`'s host: its shell, or with `rterm` an
/// rterm session -- `session` if given, else asked when connecting.
pub fn terminal_dialer(
    cfg: &crate::tunnel::TunnelConfig,
    rterm: bool,
    session: Option<String>,
    font_points: Option<u8>,
    timeout: std::time::Duration,
) -> anyhow::Result<Dialer> {
    use crate::terminal::{Program, TerminalDialer, DEFAULT_FONT_POINTS};
    if let Some(name) = &session {
        lynxrdp_rterm::validate_name(name).map_err(anyhow::Error::msg)?;
    }
    let program = if rterm {
        Program::Rterm {
            rterm: lynxrdp_rterm::Rterm::default(),
            session,
        }
    } else {
        Program::Shell
    };
    Ok(Dialer::Terminal(Box::new(TerminalDialer {
        target: Box::new(cfg.target()?),
        prompter: cfg.prompter.clone(),
        program,
        font_points: font_points.map_or(DEFAULT_FONT_POINTS, f32::from),
        timeout,
    })))
}
