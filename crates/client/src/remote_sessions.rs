//! Session administration over the user's normal SSH authentication.
//!
//! A command run on the server over SSH, not a desktop connection: listing
//! desktops or ending one never attaches to one, so it never displaces a
//! viewer that is attached.
use crate::tunnel::{Tunnel, TunnelConfig};
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::time::Duration;

/// How long the whole exchange may take, prompts included.
const TIMEOUT: Duration = Duration::from_secs(120);

/// The most of the server's output that is read: a session list is a few
/// hundred bytes, and an error a line or two.
const OUTPUT_LIMIT: usize = 1024 * 1024;
const ERROR_LIMIT: usize = 8192;

#[derive(Clone, Debug, Deserialize)]
pub struct SessionRecord {
    pub pid: u32,
    pub started: u64,
    pub session_id: u64,
    pub listen: Option<String>,
}

/// The command run on the server. No shell data comes from a profile: only
/// fixed words and decimal IDs.
pub fn remote_command(terminate: Option<(u32, u64)>) -> String {
    match terminate {
        Some((pid, started)) => format!("lynxrdp-session --terminate {pid} --started {started}"),
        None => "lynxrdp-session --list-sessions".into(),
    }
}

/// Run the listing, or a termination, over a connection of its own.
pub fn run(config: &TunnelConfig, terminate: Option<(u32, u64)>) -> Result<Vec<SessionRecord>> {
    let tunnel = Tunnel::open(config, TIMEOUT).context("connecting for session management")?;
    let output = tunnel.session().exec(&remote_command(terminate), TIMEOUT);
    tunnel.session().close();
    let output = output?;
    if output.status != Some(0) {
        let text = &output.stderr[..output.stderr.len().min(ERROR_LIMIT)];
        // Lossy on purpose: the words are the server's, in whatever encoding
        // its host speaks -- a localised message, or the cut above landing
        // inside a multibyte character -- and a strict read would replace
        // what it said with an error about UTF-8.
        let text = String::from_utf8_lossy(text);
        match output.status {
            Some(127) => bail!(
                "session management failed: lynxrdp-session is not installed on the server \
                 ({})",
                text.trim()
            ),
            _ => bail!("session management failed: {}", text.trim()),
        }
    }
    if terminate.is_some() {
        return Ok(Vec::new());
    }
    let text = &output.stdout[..output.stdout.len().min(OUTPUT_LIMIT)];
    serde_json::from_str(&String::from_utf8_lossy(text))
        .context("reading the session list (the server may need updating)")
}

/// A remote session list belonging to one saved SSH connection.
pub struct Window {
    profile: crate::profiles::Profile,
    records: Vec<SessionRecord>,
    pending: Option<std::sync::mpsc::Receiver<Result<Vec<SessionRecord>, String>>>,
    confirm: Option<SessionRecord>,
    error: Option<String>,
    pub open: bool,
}
impl Window {
    pub fn new(profile: crate::profiles::Profile) -> Self {
        let mut window = Self {
            profile,
            records: Vec::new(),
            pending: None,
            confirm: None,
            error: None,
            open: true,
        };
        window.refresh(None);
        window
    }
    fn refresh(&mut self, terminate: Option<(u32, u64)>) {
        let config = TunnelConfig {
            destination: self.profile.destination(),
            ssh_port: self.profile.ssh_port,
            identity: self.profile.identity.clone(),
            options: self.profile.ssh_options.clone(),
            prompter: crate::prompt::prompter(),
            ..Default::default()
        };
        let (tx, rx) = std::sync::mpsc::channel();
        self.pending = Some(rx);
        self.error = None;
        std::thread::spawn(move || {
            let result = (|| {
                if let Some(target) = terminate {
                    run(&config, Some(target))?;
                }
                run(&config, None)
            })();
            let _ = tx.send(result.map_err(|e: anyhow::Error| format!("{e:#}")));
        });
    }
    /// Draw and return a connection to launch when Reconnect is chosen.
    pub fn show(&mut self, ctx: &eframe::egui::Context) -> Option<crate::profiles::Profile> {
        use eframe::egui;
        if let Some(result) = self.pending.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.pending = None;
            match result {
                Ok(records) => self.records = records,
                Err(e) => self.error = Some(e),
            }
        }
        let mut open = self.open;
        let mut reconnect = None;
        egui::Window::new(format!("Running desktops - {}", self.profile.destination())).open(&mut open).show(ctx, |ui| {
            ui.label("These are your running desktops. Refreshing does not connect to them.");
            if ui.add_enabled(self.pending.is_none(), egui::Button::new("Refresh")).clicked() { self.refresh(None); }
            if self.pending.is_some() { ui.spinner(); ctx.request_repaint_after(Duration::from_millis(100)); }
            // The theme's error colour, not a fixed one: this window is white in the
            // light theme, where LIGHT_RED fails the contrast floor theme.rs holds
            // every other error colour to.
            if let Some(error) = &self.error { ui.colored_label(ui.visuals().error_fg_color, error); }
            if self.pending.is_none() && self.records.is_empty() { ui.label("No running desktops."); }
            for record in &self.records {
                ui.horizontal(|ui| {
                    ui.label(format!("Session {} - PID {}", record.session_id, record.pid));
                    if ui.add_enabled(self.pending.is_none(), egui::Button::new("Reconnect")).clicked() {
                        let mut profile = self.profile.clone();
                        if let Some(address) = &record.listen {
                            if let Ok(address) = address.parse::<std::net::SocketAddr>() { profile.remote_port = Some(address.port()); }
                        }
                        reconnect = Some(profile);
                    }
                    if ui.add_enabled(self.pending.is_none(), egui::Button::new("Terminate...")).clicked() { self.confirm = Some(record.clone()); }
                });
            }
            if let Some(record) = self.confirm.clone() {
                ui.separator();
                ui.label(format!("End desktop PID {}? Its applications will close and unsaved work may be lost.", record.pid));
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() { self.confirm = None; }
                    if ui.button("End desktop").clicked() { self.confirm = None; self.refresh(Some((record.pid,record.started))); }
                });
            }
        });
        self.open = open;
        reconnect
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_commands_are_fixed_words_and_numbers() {
        assert_eq!(remote_command(None), "lynxrdp-session --list-sessions");
        assert_eq!(
            remote_command(Some((123, 456))),
            "lynxrdp-session --terminate 123 --started 456"
        );
    }
}
